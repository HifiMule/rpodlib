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

//! ArtworkDB / PhotoDB binary parse + serialize.
//!
//! Ports the file-format layer from `db-artwork-parser.c` and
//! `db-artwork-writer.c`. Device installation and pixel processing are
//! provided by the PhotoDB and image modules.
//!
//! # Byte-order
//! PhotoDB records support both little-endian and reversed-tag big-endian
//! encodings. ArtworkDB serialization currently writes little-endian.
//!
//! # Timestamps
//! The raw 32-bit Mac-epoch values in `mhii` records are stored directly in
//! `Artwork::creation_date` / `Artwork::digitized_date` (as `i64`).  No
//! timezone conversion is applied because no device object is available.
//! Serialize writes them back unchanged, so round-trips are bit-exact.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::artwork::{Artwork, IpodThumbItem, PhotoDbStringTag, PhotoDbStringTail, Thumb};
use crate::error::ErrorKind;
use crate::image::ByteOrder;
use crate::photodb::{
    MhiaHeader, PhotoAlbum, PhotoAlbumHeaderLayout, PhotoAlbumHeaderPadding,
    PhotoAlbumMemberHeaders, PhotoDb, PhotoDbFormatHeader, PhotoDbHeaderMetadata,
    PhotoDbListMetadata, PhotoDbRootHeader, PhotoDbSection,
};
use crate::{Error, Result};

pub(crate) mod reclaim;
mod recovery;
pub use recovery::recover_artwork_backups;
#[cfg(test)]
pub(crate) use recovery::recover_artwork_backups_with_file_ops;

// ─── error helper ────────────────────────────────────────────────────────────

fn adb_err(msg: impl Into<String>) -> Error {
    Error::parse(ErrorKind::ArtworkDb, msg)
}

// ─── binary read helpers (little-endian) ─────────────────────────────────────

fn u8_at(data: &[u8], off: usize) -> Result<u8> {
    data.get(off)
        .copied()
        .ok_or_else(|| adb_err("record truncated"))
}

fn read_u16(data: &[u8], off: usize, order: ByteOrder) -> Result<u16> {
    let bytes: [u8; 2] = data
        .get(off..off + 2)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| adb_err("record truncated"))?;
    Ok(match order {
        ByteOrder::Little => u16::from_le_bytes(bytes),
        ByteOrder::Big => u16::from_be_bytes(bytes),
    })
}
fn read_i16(data: &[u8], off: usize, order: ByteOrder) -> Result<i16> {
    Ok(read_u16(data, off, order)? as i16)
}
fn read_u32(data: &[u8], off: usize, order: ByteOrder) -> Result<u32> {
    let bytes: [u8; 4] = data
        .get(off..off + 4)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| adb_err("record truncated"))?;
    Ok(match order {
        ByteOrder::Little => u32::from_le_bytes(bytes),
        ByteOrder::Big => u32::from_be_bytes(bytes),
    })
}
fn read_i32(data: &[u8], off: usize, order: ByteOrder) -> Result<i32> {
    Ok(read_u32(data, off, order)? as i32)
}
fn read_u64(data: &[u8], off: usize, order: ByteOrder) -> Result<u64> {
    let bytes: [u8; 8] = data
        .get(off..off + 8)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| adb_err("record truncated"))?;
    Ok(match order {
        ByteOrder::Little => u64::from_le_bytes(bytes),
        ByteOrder::Big => u64::from_be_bytes(bytes),
    })
}
fn read_i64(data: &[u8], off: usize, order: ByteOrder) -> Result<i64> {
    Ok(read_u64(data, off, order)? as i64)
}
fn check_magic_order(data: &[u8], magic: &[u8; 4], order: ByteOrder) -> Result<()> {
    let expected = match order {
        ByteOrder::Little => *magic,
        ByteOrder::Big => [magic[3], magic[2], magic[1], magic[0]],
    };
    if data.get(..4) == Some(expected.as_ref()) {
        Ok(())
    } else {
        Err(adb_err("unexpected PhotoDB record tag"))
    }
}

// ─── binary write helpers (little-endian) ────────────────────────────────────

fn put_u8(out: &mut [u8], off: usize, v: u8) {
    out[off] = v;
}

fn put_u16_le(out: &mut [u8], off: usize, v: u16) {
    out[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_i16_le(out: &mut [u8], off: usize, v: i16) {
    put_u16_le(out, off, v as u16);
}

fn put_u32_le(out: &mut [u8], off: usize, v: u32) {
    out[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_i32_le(out: &mut [u8], off: usize, v: i32) {
    put_u32_le(out, off, v as u32);
}

fn put_i64_le(out: &mut [u8], off: usize, v: i64) {
    out[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

// ─── parse state ─────────────────────────────────────────────────────────────

struct RawAlbum<'a> {
    header: &'a [u8],
    album: PhotoAlbum,
    members: Vec<(u32, Option<MhiaHeader>)>,
    aligned_fields: Option<(i64, i32)>,
}

struct ParseState<'a> {
    header_metadata: PhotoDbHeaderMetadata,
    photos: Vec<Arc<Artwork>>,
    raw_albums: Vec<RawAlbum<'a>>,
    file_formats: Vec<(i32, u32)>,
}

const MHFD_FIELDS_LEN: usize = 32;
const MHFD_HEADER_LEN: usize = 0x84;
const MHFD_VERSION: u32 = 2;
const MHFD_TAIL: [u8; MHFD_HEADER_LEN - MHFD_FIELDS_LEN] = {
    let mut tail = [0; MHFD_HEADER_LEN - MHFD_FIELDS_LEN];
    tail[48 - MHFD_FIELDS_LEN] = 2; // unknown_flag1
    tail
};
const MHSD_FIELDS_LEN: usize = 14;
const MHSD_HEADER_LEN: usize = 0x60;
const MHSD_PADDING: [u8; MHSD_HEADER_LEN - MHSD_FIELDS_LEN] =
    [0; MHSD_HEADER_LEN - MHSD_FIELDS_LEN];

const MHL_FIELDS_LEN: usize = 12;
const MHL_HEADER_LEN: usize = 0x5c;
const MHL_PADDING: [u8; MHL_HEADER_LEN - MHL_FIELDS_LEN] = [0; MHL_HEADER_LEN - MHL_FIELDS_LEN];

const MHIF_FIELDS_LEN: usize = 24;
const MHIF_HEADER_LEN: usize = 0x7c;
const MHIF_PADDING: [u8; MHIF_HEADER_LEN - MHIF_FIELDS_LEN] =
    [0; MHIF_HEADER_LEN - MHIF_FIELDS_LEN];

pub(crate) const MHII_FIELDS_LEN: usize = 52;
const MHII_HEADER_LEN: usize = 0x98;
const MHII_PADDING: [u8; MHII_HEADER_LEN - MHII_FIELDS_LEN] =
    [0; MHII_HEADER_LEN - MHII_FIELDS_LEN];
const MHIA_FIELDS_LEN: usize = 20;
const MHIA_HEADER_LEN: usize = 40;
const MHIA_PADDING: [u8; MHIA_HEADER_LEN - MHIA_FIELDS_LEN] =
    [0; MHIA_HEADER_LEN - MHIA_FIELDS_LEN];
const THUMBNAIL_MHOD_FIELDS_LEN: usize = 14;
const THUMBNAIL_MHOD_HEADER_LEN: usize = 24;
const THUMBNAIL_MHOD_PADDING: [u8; THUMBNAIL_MHOD_HEADER_LEN - THUMBNAIL_MHOD_FIELDS_LEN] =
    [0; THUMBNAIL_MHOD_HEADER_LEN - THUMBNAIL_MHOD_FIELDS_LEN];

pub(crate) const MHNI_FIELDS_LEN: usize = 36;
const MHNI_HEADER_LEN: usize = 0x4c;
const MHBA_HEADER_LEN: usize = 0x94;
const MHNI_PADDING: [u8; MHNI_HEADER_LEN - MHNI_FIELDS_LEN] =
    [0; MHNI_HEADER_LEN - MHNI_FIELDS_LEN];

fn retained_header_padding(
    header: &[u8],
    fields_len: usize,
    standard_len: usize,
) -> Option<Vec<u8>> {
    let padding = &header[fields_len..];
    (header.len() != standard_len || padding.iter().any(|&byte| byte != 0))
        .then(|| padding.to_vec())
}

// ─── parser ──────────────────────────────────────────────────────────────────

// Unknown fields of ArtworkDB_MhodHeaderString. Keep their wire bytes in place
// independently of the lengths, padding count, and encoding set by the writer.
const STRING_MHOD_RESERVED_OFFSETS: [usize; 16] = [
    14, 16, 17, 18, 19, 20, 21, 22, 23, 29, 30, 31, 32, 33, 34, 35,
];

struct MhodString {
    total_len: usize,
    kind: u16,
    encoding: u8,
    text: String,
    tail: PhotoDbStringTail,
}

/// Parse a string-type mhod record, retaining the encoding tag from the header.
/// Returns `None` if the record is too short to contain string data.
fn parse_mhod_string(data: &[u8], order: ByteOrder) -> Result<Option<MhodString>> {
    const STRING_DATA_OFFSET: usize = 36;
    check_magic_order(data, b"mhod", order)?;
    let total_len = read_u32(data, 8, order)? as usize;
    if total_len < STRING_DATA_OFFSET {
        return Ok(None);
    }
    let mhod_type = read_u16(data, 12, order)?;
    let string_len = read_u32(data, 24, order)? as usize;
    let encoding = u8_at(data, 28)?;

    let payload = data
        .get(STRING_DATA_OFFSET..total_len)
        .ok_or_else(|| adb_err("mhod string data truncated"))?;
    let (raw, suffix) = payload
        .split_at_checked(string_len)
        .ok_or_else(|| adb_err("mhod string data truncated"))?;
    let uncounted_len = suffix
        .len()
        .checked_sub(usize::from(u8_at(data, 15)?))
        .ok_or_else(|| adb_err("mhod padding exceeds record"))?;
    let (uncounted, padding) = suffix.split_at(uncounted_len);
    let unaligned = !total_len.is_multiple_of(4);
    // Keep explicit padding bytes and full groups of four trailing zeros.
    // The writer recomputes the remaining alignment fill after a rename.
    let fill = if unaligned {
        0
    } else {
        padding.iter().rev().take_while(|&&byte| byte == 0).count() % 4
    };
    let unit_size = if encoding == 2 { 2 } else { 1 };
    let terminators = raw
        .rchunks_exact(unit_size)
        .take_while(|unit| unit.iter().all(|&byte| byte == 0))
        .count();
    let raw = &raw[..raw.len() - terminators * unit_size];
    let s = match encoding {
        2 => {
            if !string_len.is_multiple_of(2) {
                return Err(adb_err("mhod UTF-16 string has odd byte count"));
            }
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|b| match order {
                    ByteOrder::Little => u16::from_le_bytes([b[0], b[1]]),
                    ByteOrder::Big => u16::from_be_bytes([b[0], b[1]]),
                })
                .collect();
            String::from_utf16_lossy(&units).to_owned()
        }
        _ => String::from_utf8_lossy(raw).into_owned(),
    };
    Ok(Some(MhodString {
        total_len,
        kind: mhod_type,
        encoding,
        text: s,
        tail: PhotoDbStringTail {
            reserved_header: STRING_MHOD_RESERVED_OFFSETS.map(|offset| data[offset]),
            terminators,
            uncounted: uncounted.to_vec(),
            padding: padding[..padding.len() - fill].to_vec(),
            unaligned,
        },
    }))
}

/// Parse the declared extent of an MHNI record into an on-device thumbnail.
fn parse_photo_mhni(data: &[u8], order: ByteOrder) -> Result<IpodThumbItem> {
    check_magic_order(data, b"mhni", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let header = data
        .get(..header_len)
        .filter(|header| header.len() >= MHNI_FIELDS_LEN)
        .ok_or_else(|| adb_err("invalid mhni header length"))?;
    let num_children = read_i32(data, 12, order)?;
    let format_id = read_i32(data, 16, order)?;
    let offset = read_u32(data, 20, order)?;
    let size = read_u32(data, 24, order)?;
    let vertical_padding = read_i16(data, 28, order)?;
    let horizontal_padding = read_i16(data, 30, order)?;
    let height = read_i16(data, 32, order)?;
    let width = read_i16(data, 34, order)?;

    // Parse the type-3 mhod child (filename), if present.
    let mut filename = String::new();
    let mut filename_tail = PhotoDbStringTail::default();
    let mut mhni_tail = Vec::new();
    let mut big_endian_filename_tag = PhotoDbStringTag::default();
    let mut little_endian_filename_tag = None;
    if num_children > 0 {
        let child = &data[header_len..];
        if child.len() >= 12 && check_magic_order(child, b"mhod", order).is_ok() {
            if let Ok(Some(MhodString {
                total_len,
                kind: 3,
                encoding,
                text,
                tail,
            })) = parse_mhod_string(child, order)
            {
                filename = text;
                filename_tail = tail;
                mhni_tail = child[total_len..].to_vec();
                let tag = PhotoDbStringTag::from_byte(encoding);
                match order {
                    ByteOrder::Big => big_endian_filename_tag = tag.unwrap_or_default(),
                    ByteOrder::Little => {
                        little_endian_filename_tag =
                            tag.filter(|tag| *tag != PhotoDbStringTag::Utf16);
                    }
                }
            }
        }
    }

    Ok(IpodThumbItem {
        filename,
        filename_tail,
        mhni_header_padding: retained_header_padding(header, MHNI_FIELDS_LEN, MHNI_HEADER_LEN),
        mhni_tail,
        big_endian_filename_tag,
        little_endian_filename_tag,
        format_id,
        offset,
        size,
        width,
        height,
        horizontal_padding,
        vertical_padding,
        ..IpodThumbItem::default()
    })
}

/// Parse one mhod attached to an mhii record.
///
/// Only type-2 (MHOD_ARTWORK_TYPE_THUMBNAIL) containers are handled; other
/// types are skipped.  Mirrors `parse_photo_mhod()`.
fn parse_photo_mhod(data: &[u8], thumb: &mut Thumb, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhod", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
    let mhod_type = read_i16(data, 12, order)?;

    if mhod_type == 2 {
        let record = data
            .get(..total_len)
            .ok_or_else(|| adb_err("invalid thumbnail mhod total length"))?;
        let header = record
            .get(..header_len)
            .filter(|header| header.len() >= THUMBNAIL_MHOD_FIELDS_LEN)
            .ok_or_else(|| adb_err("invalid thumbnail mhod header length"))?;
        let body = &record[header_len..];
        if !body.is_empty() {
            let image_len = read_u32(body, 8, order)? as usize;
            let (image, tail) = body
                .split_at_checked(image_len)
                .ok_or_else(|| adb_err("mhni total length exceeds thumbnail mhod"))?;
            let mut item = parse_photo_mhni(image, order)?;
            item.mhod_container_header_padding = retained_header_padding(
                header,
                THUMBNAIL_MHOD_FIELDS_LEN,
                THUMBNAIL_MHOD_HEADER_LEN,
            );
            item.mhod_container_tail = tail.to_vec();
            thumb.ipod_add_item(item);
        }
    }
    Ok(())
}

/// Parse one mhif record and record its format.  Mirrors `parse_mhif()`.
fn parse_mhif(data: &[u8], state: &mut ParseState<'_>, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhif", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let header = data
        .get(..header_len)
        .filter(|header| header.len() >= MHIF_FIELDS_LEN)
        .ok_or_else(|| adb_err("invalid mhif header length"))?;
    let format = (read_i32(header, 16, order)?, read_u32(header, 20, order)?);
    let unknown = header[12..16].try_into().unwrap();
    let padding = retained_header_padding(header, MHIF_FIELDS_LEN, MHIF_HEADER_LEN);
    let metadata = (unknown != [0; 4] || padding.is_some())
        .then_some(PhotoDbFormatHeader { unknown, padding });
    state
        .header_metadata
        .mhif
        .entry(format)
        .or_default()
        .push(metadata);
    state.file_formats.push(format);
    Ok(())
}

/// Parse an album member's image ID and opaque MHIA bytes.
fn parse_mhia(data: &[u8], order: ByteOrder) -> Result<(u32, Option<MhiaHeader>)> {
    check_magic_order(data, b"mhia", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let header = data
        .get(..header_len)
        .filter(|header| header.len() >= MHIA_FIELDS_LEN)
        .ok_or_else(|| adb_err("invalid mhia header length"))?;
    let image_id = read_u32(header, 16, order)?;
    let unknown = header[12..16].try_into().unwrap();
    let padding = retained_header_padding(header, MHIA_FIELDS_LEN, MHIA_HEADER_LEN);
    let extra = (unknown != [0; 4] || padding.is_some()).then(|| MhiaHeader {
        unknown,
        padding: padding.unwrap_or_else(|| MHIA_PADDING.to_vec()),
    });
    Ok((image_id, extra))
}

/// Parse one mhii record (a photo entry).  Mirrors `parse_mhii()` for the
/// `DB_TYPE_PHOTO` path.
fn parse_mhii(data: &[u8], state: &mut ParseState<'_>, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhii", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
    let record = data
        .get(..total_len)
        .ok_or_else(|| adb_err("invalid mhii total length"))?;
    let header = record
        .get(..header_len)
        .filter(|header| header.len() >= MHII_FIELDS_LEN)
        .ok_or_else(|| adb_err("invalid mhii header length"))?;
    let num_children = read_i32(data, 12, order)?;
    let image_id = read_u32(data, 16, order)?;
    // MhiiHeader is __packed__ in C; song_id at offset 20 may be unaligned.
    // u64_le reads byte-by-byte via slice indexing — no alignment assumption.
    let song_id = read_u64(data, 20, order)?;
    let unk028 = read_i32(data, 28, order)?;
    let rating = read_u32(data, 32, order)?;
    let unk036 = read_i32(data, 36, order)?;
    let orig_date = read_u32(data, 40, order)?;
    let digitized_date = read_u32(data, 44, order)?;
    let artwork_size = read_u32(data, 48, order)?;

    let mut artwork = Artwork::new();
    artwork.id = image_id;
    artwork.dbid = song_id;
    artwork.mhii_header_padding = retained_header_padding(header, MHII_FIELDS_LEN, MHII_HEADER_LEN);
    artwork.unk028 = unk028;
    artwork.rating = rating;
    artwork.unk036 = unk036;
    artwork.creation_date = orig_date as i64;
    artwork.digitized_date = digitized_date as i64;
    artwork.artwork_size = artwork_size;
    artwork.thumbnail = Some(Thumb::ipod_new());

    let mut cur = header_len;
    let mut remaining = num_children;
    while remaining > 0 && cur < record.len() {
        let child = &record[cur..];
        if child.len() < 12 {
            break;
        }
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || child_total > child.len() {
            break;
        }
        if let Some(thumb) = artwork.thumbnail.as_mut() {
            parse_photo_mhod(&child[..child_total], thumb, order)?;
        }
        cur += child_total;
        remaining -= 1;
    }
    if remaining == 0 {
        artwork.mhii_tail = record[cur..].to_vec();
    }

    state.photos.push(Arc::new(artwork));
    Ok(())
}

/// Parse one mhba record (a photo album).  Mirrors `parse_mhba()`.
fn parse_mhba<'a>(data: &'a [u8], state: &mut ParseState<'a>, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhba", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
    let record = data
        .get(..total_len)
        .ok_or_else(|| adb_err("invalid mhba total length"))?;
    let header = record
        .get(..header_len)
        .filter(|header| header.len() >= PhotoAlbumHeaderLayout::Packed.fields_len())
        .ok_or_else(|| adb_err("invalid mhba header length"))?;
    let num_mhods = read_i32(data, 12, order)?;
    let num_mhias = read_i32(data, 16, order)?;
    let album_id = read_i32(data, 20, order)?;
    let unk024 = read_i32(data, 24, order)?;
    let unk028 = read_i16(data, 28, order)?;
    let album_type = u8_at(data, 30)?;
    let playmusic = u8_at(data, 31)? != 0;
    let repeat = u8_at(data, 32)? != 0;
    let random = u8_at(data, 33)? != 0;
    let show_titles = u8_at(data, 34)? != 0;
    let transition_direction = u8_at(data, 35)?;
    let slide_duration = read_i32(data, 36, order)?;
    let transition_duration = read_i32(data, 40, order)?;
    let unk044 = read_i32(data, 44, order)?;
    let unk048 = read_i32(data, 48, order)?;
    let (song_offset, previous_offset) = PhotoAlbumHeaderLayout::Packed.offsets();
    let song_id = read_i64(data, song_offset, order)?;
    let prev_album_id = read_i32(data, previous_offset, order)?;
    let (aligned_song, aligned_previous) = PhotoAlbumHeaderLayout::Aligned.offsets();
    let aligned_fields = if header_len >= PhotoAlbumHeaderLayout::Aligned.fields_len() {
        Some((
            read_i64(data, aligned_song, order)?,
            read_i32(data, aligned_previous, order)?,
        ))
    } else {
        None
    };

    let mut name = String::new();
    let mut name_tail = PhotoDbStringTail::default();
    let mut big_endian_name_tag = PhotoDbStringTag::LegacyUtf8;
    let mut little_endian_name_tag = PhotoDbStringTag::Utf8;

    // Parse mhod children to find the album name (type 1).
    let mut cur = header_len;
    let mut mhod_rem = num_mhods;
    while mhod_rem > 0 && cur < record.len() {
        let child = &record[cur..];
        if child.len() < 12 {
            break;
        }
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || child_total > child.len() {
            break;
        }
        if let Ok(Some(MhodString {
            kind: 1,
            encoding,
            text,
            tail,
            ..
        })) = parse_mhod_string(&child[..child_total], order)
        {
            name = text;
            name_tail = tail;
            let tag = PhotoDbStringTag::from_byte(encoding);
            match order {
                ByteOrder::Big => {
                    big_endian_name_tag = tag.unwrap_or(PhotoDbStringTag::LegacyUtf8);
                }
                ByteOrder::Little => little_endian_name_tag = tag.unwrap_or_default(),
            }
        }
        cur += child_total;
        mhod_rem -= 1;
    }

    // Parse mhia children (member image IDs).
    let mut members = Vec::new();
    let mut mhia_rem = num_mhias;
    while mhia_rem > 0 && cur < record.len() {
        let child = &record[cur..];
        if child.len() < MHIA_FIELDS_LEN {
            break;
        }
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || child_total > child.len() {
            break;
        }
        if let Ok(member) = parse_mhia(&child[..child_total], order) {
            members.push(member);
        }
        cur += child_total;
        mhia_rem -= 1;
    }

    let album = PhotoAlbum {
        name,
        name_tail,
        mhba_header_padding: PhotoAlbumHeaderPadding::default(),
        mhba_tail: if mhod_rem == 0 && mhia_rem == 0 {
            record[cur..].to_vec()
        } else {
            Vec::new()
        },
        big_endian_name_tag,
        little_endian_name_tag,
        members: Vec::new(),
        mhia_headers: PhotoAlbumMemberHeaders::default(),
        album_type,
        playmusic,
        repeat,
        random,
        show_titles,
        transition_direction,
        slide_duration,
        transition_duration,
        song_id,
        unk024,
        unk028,
        unk044,
        unk048,
        album_id,
        prev_album_id,
    };
    state.raw_albums.push(RawAlbum {
        header,
        album,
        members,
        aligned_fields,
    });
    Ok(())
}

/// Parse a list header and its children inside the parent MHSD's extent.
fn parse_mhl<'a, F>(
    data: &'a [u8],
    tag: &[u8; 4],
    order: ByteOrder,
    mut parse_child: F,
) -> Result<PhotoDbListMetadata>
where
    F: FnMut(&'a [u8]) -> Result<()>,
{
    check_magic_order(data, tag, order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let num_children = read_i32(data, 8, order)?;
    let header = data
        .get(..header_len)
        .filter(|header| header.len() >= MHL_FIELDS_LEN)
        .ok_or_else(|| adb_err("invalid list header length"))?;
    let mut cur = header_len;
    let mut remaining = num_children;
    while remaining > 0 && cur < data.len() {
        let child = match data.get(cur..) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || child_total > child.len() {
            break;
        }
        parse_child(&child[..child_total])?;
        cur += child_total;
        remaining -= 1;
    }
    Ok(PhotoDbListMetadata {
        padding: retained_header_padding(header, MHL_FIELDS_LEN, MHL_HEADER_LEN),
        tail: if remaining == 0 {
            data[cur..].to_vec()
        } else {
            Vec::new()
        },
    })
}

/// Parse one mhsd section.  Mirrors `parse_mhsd()`.
fn parse_mhsd<'a>(
    data: &'a [u8],
    state: &mut ParseState<'a>,
    order: ByteOrder,
) -> Result<PhotoDbSection> {
    check_magic_order(data, b"mhsd", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
    let index = read_u16(data, 12, order)?;

    if total_len > data.len() {
        return Err(adb_err("mhsd total_len exceeds buffer"));
    }
    let header = data
        .get(..header_len)
        .filter(|_| (MHSD_FIELDS_LEN..=total_len).contains(&header_len))
        .ok_or_else(|| adb_err("invalid mhsd header length"))?;
    if !(1..=3).contains(&index) {
        return Ok(PhotoDbSection::Unknown(data[..total_len].to_vec()));
    }
    let slot = usize::from(index - 1);
    state.header_metadata.mhsd[slot] =
        retained_header_padding(header, MHSD_FIELDS_LEN, MHSD_HEADER_LEN);
    let child = &data[header_len..total_len];
    if !child.is_empty() {
        let list_metadata = match index {
            1 => parse_mhl(child, b"mhli", order, |c| parse_mhii(c, state, order))?,
            2 => parse_mhl(child, b"mhla", order, |c| parse_mhba(c, state, order))?,
            _ => parse_mhl(child, b"mhlf", order, |c| parse_mhif(c, state, order))?,
        };
        state.header_metadata.mhl[slot] = list_metadata;
    }
    Ok(PhotoDbSection::List {
        index,
        has_list: !child.is_empty(),
    })
}

fn detect_album_header_layout(albums: &[RawAlbum<'_>]) -> PhotoAlbumHeaderLayout {
    // mhba has no layout marker. Compare the full previous-ID sequence at both
    // offsets. Leave ties packed and allow nonzero bytes in the alignment gap.
    let mut previous = 100i64;
    let mut packed = true;
    let mut aligned = albums.first().is_some_and(|raw| raw.album.album_type == 1);
    for (index, raw) in albums.iter().enumerate() {
        packed &= i64::from(raw.album.prev_album_id) == previous;
        aligned &= raw
            .aligned_fields
            .is_some_and(|(_, id)| i64::from(id) == previous);
        previous += 1;
        if index != 0 {
            previous += raw.members.len() as i64;
        }
    }
    if aligned && !packed {
        PhotoAlbumHeaderLayout::Aligned
    } else {
        PhotoAlbumHeaderLayout::Packed
    }
}

fn read_mhfd_metadata(header: &[u8], order: ByteOrder) -> Result<Option<PhotoDbRootHeader>> {
    let unknown1 = header[12..16].try_into().unwrap();
    let version = read_u32(header, 16, order)?;
    let unknown3 = header[24..28].try_into().unwrap();
    let tail = &header[MHFD_FIELDS_LEN..];
    let standard =
        unknown1 == [0; 4] && version == MHFD_VERSION && unknown3 == [0; 4] && tail == MHFD_TAIL;
    Ok((!standard).then(|| PhotoDbRootHeader {
        unknown1,
        version,
        unknown3,
        tail: tail.to_vec(),
    }))
}

/// Parse a full PhotoDB binary blob.
///
/// Mirrors `ipod_parse_photo_db()`.  Returns a `PhotoDb` with all photos,
/// albums, and file-format entries populated.  Album member IDs are resolved
/// to shared `Arc<Artwork>` references after all records are read.
///
/// The returned `PhotoDb::mountpoint` is always `None`; callers that loaded
/// the data from a path should set it afterwards.
pub fn parse_photo_db(data: &[u8]) -> Result<PhotoDb> {
    let order = match data.get(..4) {
        Some(b"mhfd") => ByteOrder::Little,
        Some(b"dfhm") => ByteOrder::Big,
        _ => return Err(adb_err("missing PhotoDB magic")),
    };
    check_magic_order(data, b"mhfd", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
    let num_children = read_i32(data, 20, order)?;

    let record = data
        .get(..total_len)
        .ok_or_else(|| adb_err("mhfd total_len exceeds buffer"))?;
    let header = record
        .get(..header_len)
        .filter(|header| header.len() >= MHFD_FIELDS_LEN)
        .ok_or_else(|| adb_err("invalid mhfd header length"))?;
    let mut state = ParseState {
        header_metadata: PhotoDbHeaderMetadata {
            mhfd: read_mhfd_metadata(header, order)?,
            file_tail: data[total_len..].to_vec(),
            ..PhotoDbHeaderMetadata::default()
        },
        photos: Vec::new(),
        raw_albums: Vec::new(),
        file_formats: Vec::new(),
    };

    let mut cur = header_len;
    let mut remaining = num_children;
    let mut sections = Vec::new();
    while remaining > 0 && cur < record.len() {
        let child = &record[cur..];
        if child.len() < 12 {
            break;
        }
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || child_total > child.len() {
            break;
        }
        sections.push(parse_mhsd(&child[..child_total], &mut state, order)?);
        cur += child_total;
        remaining -= 1;
    }
    state.header_metadata.sections = Some(sections);
    if remaining == 0 {
        state.header_metadata.mhfd_tail = record[cur..].to_vec();
    }

    let album_header_layout = detect_album_header_layout(&state.raw_albums);

    // Resolve album member IDs → Arc<Artwork>.
    let photo_map: HashMap<u32, Arc<Artwork>> =
        state.photos.iter().map(|p| (p.id, Arc::clone(p))).collect();

    let photo_albums = state
        .raw_albums
        .into_iter()
        .map(|raw| {
            let mut album = raw.album;
            let preserve_headers = raw.members.iter().any(|(_, header)| header.is_some());
            let mut headers = Vec::new();
            for (id, header) in raw.members {
                if let Some(photo) = photo_map.get(&id) {
                    album.members.push(Arc::clone(photo));
                    if preserve_headers {
                        headers.push(header);
                    }
                }
            }
            album.set_member_headers(headers);
            if let Some((song_id, previous_id)) = raw
                .aligned_fields
                .filter(|_| album_header_layout == PhotoAlbumHeaderLayout::Aligned)
            {
                album.song_id = song_id;
                album.prev_album_id = previous_id;
                album
                    .mhba_header_padding
                    .alignment
                    .copy_from_slice(&raw.header[52..56]);
            }
            album.mhba_header_padding.trailing = retained_header_padding(
                raw.header,
                album_header_layout.fields_len(),
                MHBA_HEADER_LEN,
            );
            album
        })
        .collect();

    state
        .header_metadata
        .mhif
        .retain(|_, headers| headers.iter().any(Option::is_some));

    Ok(PhotoDb {
        mountpoint: None,
        byte_order: order,
        header_metadata: state.header_metadata,
        album_header_layout,
        photos: state.photos,
        photo_albums,
        file_formats: state.file_formats,
    })
}

// ─── serializer ──────────────────────────────────────────────────────────────

/// Write a string MHOD for an album name (type 1) or filename (type 3).
pub(crate) fn write_mhod_string(
    kind: u16,
    tag: PhotoDbStringTag,
    text: &str,
    order: ByteOrder,
    tail: &PhotoDbStringTail,
) -> Vec<u8> {
    let bytes = match tag {
        PhotoDbStringTag::Utf16 => Cow::Owned(
            text.encode_utf16()
                .flat_map(|unit| match order {
                    ByteOrder::Little => unit.to_le_bytes(),
                    ByteOrder::Big => unit.to_be_bytes(),
                })
                .collect(),
        ),
        PhotoDbStringTag::LegacyUtf8 | PhotoDbStringTag::Utf8 => Cow::Borrowed(text.as_bytes()),
    };
    let unit_size = if tag == PhotoDbStringTag::Utf16 { 2 } else { 1 };
    let string_len = bytes.len() + tail.terminators * unit_size;
    let padding_start = 36 + string_len + tail.uncounted.len();
    let payload = padding_start + tail.padding.len();
    let fill = payload.next_multiple_of(4) - payload;
    let fill = if tail.unaligned || tail.padding.len() + fill > usize::from(u8::MAX) {
        0
    } else {
        fill
    };
    let total_len = payload + fill;
    let mut out = vec![0; total_len];
    let (magic, kind) = match order {
        ByteOrder::Little => (b"mhod", kind.to_le_bytes()),
        ByteOrder::Big => (b"dohm", kind.to_be_bytes()),
    };
    let encode_u32 = |value: u32| match order {
        ByteOrder::Little => value.to_le_bytes(),
        ByteOrder::Big => value.to_be_bytes(),
    };
    out[..4].copy_from_slice(magic);
    out[4..8].copy_from_slice(&encode_u32(24));
    out[8..12].copy_from_slice(&encode_u32(total_len as u32));
    out[12..14].copy_from_slice(&kind);
    out[15] = (tail.padding.len() + fill) as u8;
    out[24..28].copy_from_slice(&encode_u32(string_len as u32));
    out[28] = tag as u8;
    for (offset, byte) in STRING_MHOD_RESERVED_OFFSETS
        .into_iter()
        .zip(tail.reserved_header)
    {
        out[offset] = byte;
    }
    out[36..36 + bytes.len()].copy_from_slice(&bytes);
    out[36 + string_len..padding_start].copy_from_slice(&tail.uncounted);
    out[padding_start..payload].copy_from_slice(&tail.padding);
    out
}

pub(crate) fn mhni_padding(item: &IpodThumbItem) -> &[u8] {
    item.mhni_header_padding.as_deref().unwrap_or(&MHNI_PADDING)
}

pub(crate) fn mhba_padding(album: &PhotoAlbum, layout: PhotoAlbumHeaderLayout) -> (&[u8], &[u8]) {
    const STANDARD_PADDING: [u8; MHBA_HEADER_LEN - 64] = [0; MHBA_HEADER_LEN - 64];
    let (song_offset, _) = layout.offsets();
    let alignment = &album.mhba_header_padding.alignment[..song_offset - 52];
    let trailing = album
        .mhba_header_padding
        .trailing
        .as_deref()
        .unwrap_or(&STANDARD_PADDING[..MHBA_HEADER_LEN - layout.fields_len()]);
    (alignment, trailing)
}

/// Write one mhni record.  Mirrors `write_mhni()`.
fn write_mhni(
    item: &IpodThumbItem,
    filename_mhod: Vec<u8>,
    padding: &[u8],
    tail: &[u8],
) -> Vec<u8> {
    let header_len = MHNI_FIELDS_LEN + padding.len();
    let total_len = header_len + filename_mhod.len() + tail.len();

    let mut out = vec![0u8; MHNI_FIELDS_LEN];
    out[0..4].copy_from_slice(b"mhni");
    put_u32_le(&mut out, 4, header_len as u32);
    put_u32_le(&mut out, 8, total_len as u32);
    put_i32_le(&mut out, 12, 1); // num_children
    put_i32_le(&mut out, 16, item.format_id);
    put_u32_le(&mut out, 20, item.offset);
    put_u32_le(&mut out, 24, item.size);
    put_i16_le(&mut out, 28, item.vertical_padding);
    put_i16_le(&mut out, 30, item.horizontal_padding);
    put_i16_le(&mut out, 32, item.height);
    put_i16_le(&mut out, 34, item.width);
    out.extend_from_slice(padding);
    out.extend(filename_mhod);
    out.extend_from_slice(tail);
    out
}

/// Wrap an MHNI record in a type-2 MHOD thumbnail container.
pub(crate) fn write_mhod_container(
    image: Vec<u8>,
    order: ByteOrder,
    padding: Option<&[u8]>,
    tail: &[u8],
) -> Vec<u8> {
    let padding = padding.unwrap_or(&THUMBNAIL_MHOD_PADDING);
    let header_len = THUMBNAIL_MHOD_FIELDS_LEN + padding.len();
    let total_len = header_len + image.len() + tail.len();
    let (tag, header, total, kind) = match order {
        ByteOrder::Little => (
            b"mhod",
            (header_len as u32).to_le_bytes(),
            (total_len as u32).to_le_bytes(),
            2u16.to_le_bytes(),
        ),
        ByteOrder::Big => (
            b"dohm",
            (header_len as u32).to_be_bytes(),
            (total_len as u32).to_be_bytes(),
            2u16.to_be_bytes(),
        ),
    };
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(tag);
    out.extend_from_slice(&header);
    out.extend_from_slice(&total);
    out.extend_from_slice(&kind);
    out.extend_from_slice(padding);
    out.extend(image);
    out.extend_from_slice(tail);
    out
}

pub(crate) fn mhii_padding(photo: &Artwork) -> &[u8] {
    photo
        .mhii_header_padding
        .as_deref()
        .unwrap_or(&MHII_PADDING)
}

/// Write one mhii record.  For PhotoDB `song_id = artwork.id + 2`, matching
/// the `DB_TYPE_PHOTO` branch of `write_mhii()`.
fn write_mhii(
    photo: &Artwork,
    song_id: u64,
    padding: &[u8],
    tail: &[u8],
    thumbnail_record: impl Fn(&IpodThumbItem) -> Vec<u8>,
) -> Vec<u8> {
    let items = photo
        .thumbnail
        .as_ref()
        .map(Thumb::ipod_items)
        .unwrap_or(&[]);
    let mhod_bytes: Vec<u8> = items.iter().flat_map(thumbnail_record).collect();
    let header_len = MHII_FIELDS_LEN + padding.len();
    let total_len = header_len + mhod_bytes.len() + tail.len();

    let mut out = vec![0u8; MHII_FIELDS_LEN];
    out[0..4].copy_from_slice(b"mhii");
    put_u32_le(&mut out, 4, header_len as u32);
    put_u32_le(&mut out, 8, total_len as u32);
    put_i32_le(&mut out, 12, items.len() as i32);
    put_u32_le(&mut out, 16, photo.id);
    // mhii is __packed__ in C; song_id at offset 20 may be unaligned.
    // Write bytes directly to avoid any alignment assumption.
    out[20..28].copy_from_slice(&song_id.to_le_bytes());
    put_i32_le(&mut out, 28, photo.unk028);
    put_u32_le(&mut out, 32, photo.rating);
    put_i32_le(&mut out, 36, photo.unk036);
    put_u32_le(&mut out, 40, photo.creation_date as u32);
    put_u32_le(&mut out, 44, photo.digitized_date as u32);
    put_u32_le(&mut out, 48, photo.artwork_size);
    out.extend_from_slice(padding);
    out.extend(mhod_bytes);
    out.extend_from_slice(tail);
    out
}

/// Serialize the image records contained in MHLI.
fn write_photo_records(photos: &[Arc<Artwork>]) -> Vec<u8> {
    photos
        .iter()
        .flat_map(|photo| {
            write_mhii(
                photo,
                u64::from(photo.id) + 2,
                mhii_padding(photo),
                &photo.mhii_tail,
                |item| {
                    let name = write_mhod_string(
                        3,
                        item.little_endian_filename_tag
                            .unwrap_or(PhotoDbStringTag::Utf16),
                        &item.filename,
                        ByteOrder::Little,
                        &item.filename_tail,
                    );
                    write_mhod_container(
                        write_mhni(item, name, mhni_padding(item), &item.mhni_tail),
                        ByteOrder::Little,
                        item.mhod_container_header_padding.as_deref(),
                        &item.mhod_container_tail,
                    )
                },
            )
        })
        .collect()
}

/// Write an album member reference and its opaque MHIA bytes.
pub(crate) fn write_mhia(image_id: u32, extra: Option<&MhiaHeader>, order: ByteOrder) -> Vec<u8> {
    let (unknown, padding) = extra.map_or((&[0; 4], MHIA_PADDING.as_slice()), |extra| {
        (&extra.unknown, extra.padding.as_slice())
    });
    let header_len = MHIA_FIELDS_LEN + padding.len();
    let (magic, length, id) = match order {
        ByteOrder::Little => (
            b"mhia",
            (header_len as u32).to_le_bytes(),
            image_id.to_le_bytes(),
        ),
        ByteOrder::Big => (
            b"aihm",
            (header_len as u32).to_be_bytes(),
            image_id.to_be_bytes(),
        ),
    };
    let mut out = Vec::with_capacity(header_len);
    out.extend_from_slice(magic);
    out.extend_from_slice(&length);
    out.extend_from_slice(&length);
    out.extend_from_slice(unknown);
    out.extend_from_slice(&id);
    out.extend_from_slice(padding);
    out
}

/// Write one mhba record (album).  Mirrors `write_mhba()`.
fn write_mhba(album: &PhotoAlbum, layout: PhotoAlbumHeaderLayout) -> Vec<u8> {
    let name_mhod = write_mhod_string(
        1,
        album.little_endian_name_tag,
        &album.name,
        ByteOrder::Little,
        &album.name_tail,
    );
    let mhia_bytes: Vec<u8> = album
        .members_with_headers()
        .flat_map(|(photo, header)| write_mhia(photo.id, header, ByteOrder::Little))
        .collect();
    let (alignment, trailing) = mhba_padding(album, layout);
    let header_len = layout.fields_len() + trailing.len();
    let total_len = header_len + name_mhod.len() + mhia_bytes.len() + album.mhba_tail.len();

    let mut out = vec![0u8; layout.fields_len()];
    out[0..4].copy_from_slice(b"mhba");
    put_u32_le(&mut out, 4, header_len as u32);
    put_u32_le(&mut out, 8, total_len as u32);
    put_i32_le(&mut out, 12, 1); // num_mhods = 1 (always the album name)
    put_i32_le(&mut out, 16, album.members.len() as i32);
    put_i32_le(&mut out, 20, album.album_id);
    put_i32_le(&mut out, 24, album.unk024);
    put_i16_le(&mut out, 28, album.unk028);
    put_u8(&mut out, 30, album.album_type);
    put_u8(&mut out, 31, album.playmusic as u8);
    put_u8(&mut out, 32, album.repeat as u8);
    put_u8(&mut out, 33, album.random as u8);
    put_u8(&mut out, 34, album.show_titles as u8);
    put_u8(&mut out, 35, album.transition_direction);
    put_i32_le(&mut out, 36, album.slide_duration);
    put_i32_le(&mut out, 40, album.transition_duration);
    put_i32_le(&mut out, 44, album.unk044);
    put_i32_le(&mut out, 48, album.unk048);
    let (song_offset, previous_offset) = layout.offsets();
    out[52..song_offset].copy_from_slice(alignment);
    put_i64_le(&mut out, song_offset, album.song_id);
    put_i32_le(&mut out, previous_offset, album.prev_album_id);
    out.extend_from_slice(trailing);
    out.extend(name_mhod);
    out.extend(mhia_bytes);
    out.extend_from_slice(&album.mhba_tail);
    out
}

/// Write a file-format record with its opaque word and padding.
fn write_mhif(
    out: &mut Vec<u8>,
    (format_id, image_size): (i32, u32),
    order: ByteOrder,
    metadata: Option<&PhotoDbFormatHeader>,
) {
    let (tag, encode): (_, fn(u32) -> [u8; 4]) = match order {
        ByteOrder::Little => (b"mhif", u32::to_le_bytes),
        ByteOrder::Big => (b"fihm", u32::to_be_bytes),
    };
    let padding = metadata
        .and_then(|header| header.padding.as_deref())
        .unwrap_or(&MHIF_PADDING);
    let length = encode((MHIF_FIELDS_LEN + padding.len()) as u32);
    out.extend_from_slice(tag);
    out.extend_from_slice(&length);
    out.extend_from_slice(&length);
    out.extend_from_slice(&metadata.map_or([0; 4], |header| header.unknown));
    out.extend_from_slice(&encode(format_id as u32));
    out.extend_from_slice(&encode(image_size));
    out.extend_from_slice(padding);
}

fn write_photo_formats(db: &PhotoDb) -> Vec<u8> {
    let mut records = Vec::new();
    let mut occurrences = HashMap::new();
    for &format in &db.file_formats {
        let header = db.header_metadata.mhif.get(&format).and_then(|headers| {
            let occurrence = occurrences.entry(format).or_insert(0);
            let header = headers.get(*occurrence).and_then(Option::as_ref);
            *occurrence += 1;
            header
        });
        write_mhif(&mut records, format, db.byte_order, header);
    }
    records
}

/// Wrap the child records of an MHLI, MHLA, or MHLF list.
fn write_mhl(
    tag: &[u8; 4],
    count: usize,
    body: Vec<u8>,
    order: ByteOrder,
    metadata: &PhotoDbListMetadata,
) -> Vec<u8> {
    let padding = metadata.padding.as_deref().unwrap_or(&MHL_PADDING);
    let header_len = (MHL_FIELDS_LEN + padding.len()) as u32;
    let count = count as u32;
    let (tag, length, count) = match order {
        ByteOrder::Little => (*tag, header_len.to_le_bytes(), count.to_le_bytes()),
        ByteOrder::Big => (
            [tag[3], tag[2], tag[1], tag[0]],
            header_len.to_be_bytes(),
            count.to_be_bytes(),
        ),
    };
    let mut out = Vec::with_capacity(header_len as usize + body.len() + metadata.tail.len());
    out.extend_from_slice(&tag);
    out.extend_from_slice(&length);
    out.extend_from_slice(&count);
    out.extend_from_slice(padding);
    out.extend(body);
    out.extend_from_slice(&metadata.tail);
    out
}

/// Wrap a list body in an MHSD envelope, retaining its original reserved bytes.
fn write_mhsd(index: u16, body: Vec<u8>, order: ByteOrder, padding: Option<&[u8]>) -> Vec<u8> {
    let padding = padding.unwrap_or(&MHSD_PADDING);
    let header_len = MHSD_FIELDS_LEN + padding.len();
    let total_len = (header_len + body.len()) as u32;
    let (magic, length, total, kind) = match order {
        ByteOrder::Little => (
            b"mhsd",
            (header_len as u32).to_le_bytes(),
            total_len.to_le_bytes(),
            index.to_le_bytes(),
        ),
        ByteOrder::Big => (
            b"dshm",
            (header_len as u32).to_be_bytes(),
            total_len.to_be_bytes(),
            index.to_be_bytes(),
        ),
    };

    let mut out = vec![0; MHSD_FIELDS_LEN];
    out[..4].copy_from_slice(magic);
    out[4..8].copy_from_slice(&length);
    out[8..12].copy_from_slice(&total);
    out[12..14].copy_from_slice(&kind);
    out.extend_from_slice(padding);
    out.extend(body);
    out
}

pub(crate) fn write_photo_db_headers(
    db: &PhotoDb,
    [photos, albums]: [Vec<u8>; 2],
) -> Result<Vec<u8>> {
    let order = db.byte_order;
    let mut bodies = [Some(photos), Some(albums), Some(write_photo_formats(db))];
    let lists = [
        (b"mhli", db.photos.len()),
        (b"mhla", db.photo_albums.len()),
        (b"mhlf", db.file_formats.len()),
    ];
    let write_section = |index: u16, body: Vec<u8>, has_list: bool| {
        let slot = usize::from(index - 1);
        let (tag, count) = lists[slot];
        let body = if has_list || !body.is_empty() {
            write_mhl(tag, count, body, order, &db.header_metadata.mhl[slot])
        } else {
            body
        };
        write_mhsd(index, body, order, db.header_metadata.mhsd[slot].as_deref())
    };
    let mut sections: Vec<Cow<'_, [u8]>> = Vec::new();
    if let Some(original) = &db.header_metadata.sections {
        for section in original {
            match section {
                PhotoDbSection::List { index, has_list } => {
                    let body = bodies[usize::from(*index - 1)]
                        .take()
                        .ok_or_else(|| adb_err("duplicate PhotoDB list section"))?;
                    sections.push(Cow::Owned(write_section(*index, body, *has_list)));
                }
                PhotoDbSection::Unknown(bytes) => {
                    check_magic_order(bytes, b"mhsd", order).map_err(|_| {
                        adb_err("cannot change PhotoDB byte order with unknown MHSD sections")
                    })?;
                    sections.push(Cow::Borrowed(bytes));
                }
            }
        }
    }
    // Append a previously absent list if the edit gives it records.
    for (slot, body) in bodies.into_iter().enumerate() {
        if let Some(body) =
            body.filter(|body| db.header_metadata.sections.is_none() || !body.is_empty())
        {
            sections.push(Cow::Owned(write_section(slot as u16 + 1, body, true)));
        }
    }
    let (unknown1, version, unknown3, header_tail) = db.header_metadata.mhfd.as_ref().map_or(
        (&[0; 4], MHFD_VERSION, &[0; 4], MHFD_TAIL.as_slice()),
        |header| {
            (
                &header.unknown1,
                header.version,
                &header.unknown3,
                header.tail.as_slice(),
            )
        },
    );
    let header_len = MHFD_FIELDS_LEN + header_tail.len();
    let record_tail = &db.header_metadata.mhfd_tail;
    let total_len = sections
        .iter()
        .try_fold(header_len, |length, section| {
            length.checked_add(section.len())
        })
        .and_then(|length| length.checked_add(record_tail.len()))
        .and_then(|length| u32::try_from(length).ok())
        .ok_or_else(|| adb_err("PhotoDB size overflow"))?;
    let (magic, encode): (_, fn(u32) -> [u8; 4]) = match order {
        ByteOrder::Little => (b"mhfd", u32::to_le_bytes),
        ByteOrder::Big => (b"dfhm", u32::to_be_bytes),
    };
    let next_id = db.max_photo_id().max(0) as u32 + 1;

    let mut out = vec![0; MHFD_FIELDS_LEN];
    out[..4].copy_from_slice(magic);
    out[4..8].copy_from_slice(&encode(header_len as u32));
    out[8..12].copy_from_slice(&encode(total_len));
    out[12..16].copy_from_slice(unknown1);
    out[16..20].copy_from_slice(&encode(version));
    out[20..24].copy_from_slice(&encode(sections.len() as u32));
    out[24..28].copy_from_slice(unknown3);
    out[28..32].copy_from_slice(&encode(next_id));
    out.extend_from_slice(header_tail);
    for section in sections {
        out.extend_from_slice(&section);
    }
    out.extend_from_slice(record_tail);
    out.extend_from_slice(&db.header_metadata.file_tail);
    Ok(out)
}

/// Serialize a `PhotoDb` into the binary PhotoDB format.
///
/// IDs (`Artwork::id`, `PhotoAlbum::album_id`) must be set before calling;
/// this function writes them as-is. Thumbnail generation and installation
/// are handled by the mountpoint writer.
pub fn serialize_photo_db(db: &PhotoDb) -> Result<Vec<u8>> {
    if db.byte_order == ByteOrder::Big {
        return crate::photodb_be::serialize(db);
    }
    write_photo_db_headers(
        db,
        [
            write_photo_records(&db.photos),
            db.photo_albums
                .iter()
                .flat_map(|album| write_mhba(album, db.album_header_layout))
                .collect(),
        ],
    )
}

/// Serialize on-device cover-art records as an ArtworkDB.
///
/// Each nonzero `dbid` identifies the associated track. Thumbnails must
/// already have been converted to `Thumb::Ipod` items and assigned nonzero
/// artwork IDs. Records with `dbid == 0` are shared sparse-artwork references
/// and are not emitted, matching libgpod's artwork writer. The caller must
/// stage and install the referenced `.ithmb` files separately. Dates are raw
/// on-disk Mac-epoch values, as in [`parse_photo_db`].
pub fn serialize_artwork_db(
    artwork: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut count = 0i32;
    let mut highest_id = 0u32;
    for image in artwork {
        highest_id = highest_id.max(image.id);
        if image.dbid == 0 {
            continue;
        }
        if image.id == 0 || !matches!(&image.thumbnail, Some(Thumb::Ipod { .. })) {
            return Err(adb_err(
                "ArtworkDB requires assigned IDs and on-iPod thumbnails",
            ));
        }
        body.extend(write_mhii(image, image.dbid, &MHII_PADDING, &[], |item| {
            let name = write_mhod_string(
                3,
                PhotoDbStringTag::Utf16,
                &item.filename,
                ByteOrder::Little,
                &PhotoDbStringTail::default(),
            );
            write_mhod_container(
                write_mhni(item, name, &MHNI_PADDING, &[]),
                ByteOrder::Little,
                None,
                &[],
            )
        }));
        count = count
            .checked_add(1)
            .ok_or_else(|| adb_err("too many ArtworkDB records"))?;
    }
    let sizes: Vec<(i32, u32)> = formats
        .iter()
        .map(|format| {
            let size = u32::try_from(format.width)
                .ok()
                .and_then(|w| {
                    u32::try_from(format.height)
                        .ok()
                        .and_then(|h| w.checked_mul(h))
                })
                .and_then(|n| n.checked_mul(2))
                .ok_or_else(|| adb_err("invalid artwork format dimensions"))?;
            Ok((format.format_id, size))
        })
        .collect::<Result<_>>()?;
    let order = ByteOrder::Little;
    let mut formats = Vec::new();
    for &format in &sizes {
        write_mhif(&mut formats, format, order, None);
    }
    let standard_list = PhotoDbListMetadata::default();
    let sections = [
        write_mhsd(
            1,
            write_mhl(b"mhli", count as usize, body, order, &standard_list),
            order,
            None,
        ),
        write_mhsd(
            2,
            write_mhl(b"mhla", 0, Vec::new(), order, &standard_list),
            order,
            None,
        ),
        write_mhsd(
            3,
            write_mhl(b"mhlf", sizes.len(), formats, order, &standard_list),
            order,
            None,
        ),
    ];
    let total = sections
        .iter()
        .try_fold(0x84usize, |n, section| n.checked_add(section.len()))
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| adb_err("ArtworkDB size overflow"))?;
    let mut output = vec![0u8; 0x84];
    output[..4].copy_from_slice(b"mhfd");
    put_u32_le(&mut output, 4, 0x84);
    put_u32_le(&mut output, 8, total);
    put_i32_le(&mut output, 16, 2);
    put_i32_le(&mut output, 20, 3);
    put_u32_le(&mut output, 28, highest_id);
    output[48] = 2;
    for section in sections {
        output.extend(section);
    }
    Ok(output)
}

/// A generated thumbnail file and its iPod-style filename.
pub struct GeneratedIthmb {
    pub filename: String,
    pub bytes: Vec<u8>,
}

/// In-memory ArtworkDB and `.ithmb` files ready for staging.
pub struct GeneratedArtwork {
    pub database: Vec<u8>,
    pub files: Vec<GeneratedIthmb>,
    pub records: Vec<Artwork>,
}

/// A proposed ArtworkDB update based on an existing snapshot.
pub struct MergedArtwork {
    pub generated: GeneratedArtwork,
    original_database: Vec<u8>,
}

fn validate_generated_filenames(files: &[GeneratedIthmb]) -> Result<()> {
    use std::collections::HashSet;
    let mut names = HashSet::new();
    for file in files {
        let name = file
            .filename
            .strip_prefix(":F")
            .and_then(|v| v.strip_suffix(".ithmb"))
            .ok_or_else(|| adb_err("invalid artwork thumbnail filename"))?;
        let (format, index) = name
            .split_once('_')
            .ok_or_else(|| adb_err("invalid artwork thumbnail filename"))?;
        if format.is_empty()
            || index.is_empty()
            || !format.bytes().all(|b| b.is_ascii_digit())
            || !index.bytes().all(|b| b.is_ascii_digit())
            || !names.insert(file.filename.to_ascii_lowercase())
        {
            return Err(adb_err("invalid or duplicate artwork thumbnail filename"));
        }
    }
    Ok(())
}

impl MergedArtwork {
    pub(crate) fn original_database(&self) -> &[u8] {
        &self.original_database
    }
    /// Install an append-only update if the ArtworkDB still matches the
    /// snapshot used to create it. Existing thumbnail files are never replaced.
    /// Callers must prevent concurrent device sync. Ordinary failures are
    /// rolled back; a crash may leave a backup directory for recovery.
    pub fn install(&self, artwork_dir: &std::path::Path) -> Result<()> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        validate_generated_filenames(&self.generated.files)?;
        let target = crate::paths::get_path(artwork_dir, "ArtworkDB")
            .ok_or_else(|| adb_err("existing ArtworkDB not found"))?;
        if !std::fs::symlink_metadata(&target)?.file_type().is_file()
            || std::fs::read(&target)? != self.original_database
        {
            return Err(adb_err("ArtworkDB changed since the merge was prepared"));
        }
        let stage = loop {
            let path = artwork_dir.join(format!(
                ".rpodlib-artwork-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        };
        let new_db = stage.join("ArtworkDB.new");
        let backup = stage.join("ArtworkDB.previous");
        let mut created = Vec::new();
        let mut backed_up = false;
        let result: Result<()> = (|| {
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&new_db)?;
            output.write_all(&self.generated.database)?;
            output.sync_all()?;
            drop(output);
            for file in &self.generated.files {
                let name = &file.filename[1..];
                if crate::paths::get_path(artwork_dir, name).is_some() {
                    return Err(adb_err(format!("thumbnail {name} already exists")));
                }
                let path = artwork_dir.join(name);
                let mut output = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                created.push(path);
                output.write_all(&file.bytes)?;
                output.sync_all()?;
            }
            if std::fs::read(&target)? != self.original_database {
                return Err(adb_err("ArtworkDB changed during installation"));
            }
            std::fs::rename(&target, &backup)?;
            backed_up = true;
            std::fs::rename(&new_db, &target)?;
            Ok(())
        })();
        if let Err(error) = result {
            if backed_up {
                let restore = match std::fs::symlink_metadata(&target) {
                    Ok(_) => Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "ArtworkDB path was replaced concurrently",
                    )),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        std::fs::rename(&backup, &target)
                    }
                    Err(error) => Err(error),
                };
                if let Err(restore) = restore {
                    return Err(adb_err(format!("installation failed: {error}; rollback failed: {restore}; backup retained in {}", stage.display())));
                }
            }
            for path in created {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_file(&new_db);
            let _ = std::fs::remove_dir(&stage);
            return Err(error);
        }
        std::fs::remove_file(&backup).map_err(|error| {
            adb_err(format!(
                "ArtworkDB installed but backup cleanup failed at {}: {error}",
                backup.display()
            ))
        })?;
        std::fs::remove_dir(&stage)?;
        Ok(())
    }

    /// Install an append-only update onto a [`crate::device_fs::DeviceFs`]
    /// (e.g. an iPhone over AFC), replacing the existing ArtworkDB.
    ///
    /// The new `.ithmb` files are written first (they must not already exist
    /// on the device), then the ArtworkDB is replaced atomically via a
    /// `.tmp` sibling rename. On failure, newly written thumbnail files are
    /// removed and the original ArtworkDB is left intact.
    pub fn install_fs(
        &self,
        fs: &dyn crate::device_fs::DeviceFs,
        artwork_dir: &str,
    ) -> Result<()> {
        validate_generated_filenames(&self.generated.files)?;

        let target = crate::paths::get_path_fs(fs, artwork_dir, "ArtworkDB")
            .ok_or_else(|| adb_err("existing ArtworkDB not found on device"))?;

        // Verify the on-device ArtworkDB still matches the snapshot.
        let current = fs.read(&target).map_err(crate::Error::from)?;
        if current != self.original_database {
            return Err(adb_err("ArtworkDB changed since the merge was prepared"));
        }

        let mut created = Vec::new();
        let result: Result<()> = (|| {
            for file in &self.generated.files {
                let name = &file.filename[1..]; // strip leading ':'
                if crate::paths::get_path_fs(fs, artwork_dir, name).is_some() {
                    return Err(adb_err(format!("thumbnail {name} already exists")));
                }
                let path = format!("{artwork_dir}/{name}");
                fs.write(&path, &file.bytes).map_err(crate::Error::from)?;
                created.push(path);
            }
            // Atomic replace: write to .tmp, then rename.
            let tmp_path = format!("{target}.tmp");
            fs.write(&tmp_path, &self.generated.database)
                .map_err(crate::Error::from)?;
            fs.rename(&tmp_path, &target).map_err(crate::Error::from)?;
            Ok(())
        })();

        if result.is_err() {
            for path in created {
                let _ = fs.remove_file(&path);
            }
            let _ = fs.remove_file(&format!("{target}.tmp"));
            return result;
        }
        Ok(())
    }
}

/// Prepare new artwork alongside an existing ArtworkDB without modifying its
/// thumbnail files. Existing records must be losslessly representable by the
/// current serializer; duplicate track or artwork IDs are rejected. New
/// files use names not already present in `artwork_dir`.
pub fn merge_existing_artwork(
    artwork_dir: &std::path::Path,
    additions: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: &crate::image::GdkThumbnailProcessor,
    max_file_size: usize,
) -> Result<MergedArtwork> {
    merge_existing_artwork_replacing(
        artwork_dir,
        additions,
        formats,
        Some(crate::image::ThumbnailScaler::Gdk(processor)),
        max_file_size,
        &[],
        &[],
        &[],
        &std::collections::BTreeMap::new(),
        &reclaim::ArtworkReclamation::default(),
    )
}

pub(crate) fn merge_existing_artwork_replacing(
    artwork_dir: &std::path::Path,
    additions: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: Option<crate::image::ThumbnailScaler<'_>>,
    max_file_size: usize,
    replacements: &[u64],
    reassigned_owners: &[(u32, u64)],
    copied_records: &[Artwork],
    logical_uyvy_sizes: &std::collections::BTreeMap<i32, (u32, u32)>,
    reclamation: &reclaim::ArtworkReclamation,
) -> Result<MergedArtwork> {
    use std::collections::HashSet;
    let path = crate::paths::get_path(artwork_dir, "ArtworkDB")
        .ok_or_else(|| adb_err("existing ArtworkDB not found"))?;
    if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(adb_err("existing ArtworkDB must be a regular file"));
    }
    let original_database = std::fs::read(path)?;
    let mut reserved = HashSet::new();
    for entry in std::fs::read_dir(artwork_dir)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            reserved.insert(name.to_ascii_lowercase());
        }
    }
    merge_existing_artwork_from_bytes(
        &original_database,
        reserved,
        additions,
        formats,
        processor,
        max_file_size,
        replacements,
        reassigned_owners,
        copied_records,
        logical_uyvy_sizes,
        reclamation,
    )
}

/// Merge new artwork into an existing ArtworkDB whose bytes and on-device
/// thumbnail filenames are supplied by the caller (e.g. read via a
/// [`crate::device_fs::DeviceFs`] on an iPhone).
///
/// `original_database` is the raw ArtworkDB bytes; `reserved_names` is the
/// set of existing filenames in the artwork directory (lowercased). This is
/// the `DeviceFs`-friendly variant of [`merge_existing_artwork`].
#[allow(clippy::too_many_arguments)]
pub fn merge_existing_artwork_fs(
    original_database: &[u8],
    reserved_names: std::collections::HashSet<String>,
    additions: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: &crate::image::GdkThumbnailProcessor,
    max_file_size: usize,
) -> Result<MergedArtwork> {
    merge_existing_artwork_from_bytes(
        original_database,
        reserved_names,
        additions,
        formats,
        Some(crate::image::ThumbnailScaler::Gdk(processor)),
        max_file_size,
        &[],
        &[],
        &[],
        &std::collections::BTreeMap::new(),
        &reclaim::ArtworkReclamation::default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_existing_artwork_from_bytes(
    original_database: &[u8],
    mut reserved: std::collections::HashSet<String>,
    additions: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: Option<crate::image::ThumbnailScaler<'_>>,
    max_file_size: usize,
    replacements: &[u64],
    reassigned_owners: &[(u32, u64)],
    copied_records: &[Artwork],
    logical_uyvy_sizes: &std::collections::BTreeMap<i32, (u32, u32)>,
    reclamation: &reclaim::ArtworkReclamation,
) -> Result<MergedArtwork> {
    use std::collections::HashSet;
    let parsed = parse_photo_db(original_database)?;
    let mut existing: Vec<Artwork> = parsed
        .photos
        .iter()
        .map(|image| image.as_ref().clone())
        .collect();
    if serialize_artwork_db(&existing, formats)? != original_database {
        return Err(adb_err(
            "existing ArtworkDB contains data that cannot be preserved losslessly",
        ));
    }
    let existing_ids: HashSet<_> = existing.iter().map(|image| image.id).collect();
    let existing_dbids: HashSet<_> = existing
        .iter()
        .filter(|image| image.dbid != 0)
        .map(|image| image.dbid)
        .collect();
    if additions.iter().any(|image| {
        image.dbid != 0
            && (existing_ids.contains(&image.id)
                || (existing_dbids.contains(&image.dbid) && !replacements.contains(&image.dbid)))
    }) {
        return Err(adb_err(
            "new artwork conflicts with an existing artwork or track ID",
        ));
    }
    reserved.extend(
        existing
            .iter()
            .filter_map(|image| image.thumbnail.as_ref())
            .flat_map(Thumb::ipod_items)
            .filter_map(|item| item.filename.strip_prefix(':'))
            .map(str::to_ascii_lowercase),
    );
    reserved.extend(
        reclamation
            .filenames()
            .map(|name| name[1..].to_ascii_lowercase()),
    );
    let mut generated = if additions.is_empty() {
        GeneratedArtwork {
            database: Vec::new(),
            files: Vec::new(),
            records: Vec::new(),
        }
    } else {
        generate_artwork_reserved(
            additions,
            formats,
            processor.ok_or_else(|| adb_err("thumbnail processor is required for new artwork"))?,
            max_file_size,
            reserved,
            logical_uyvy_sizes,
        )?
    };
    existing.retain_mut(|image| {
        if let Some((_, owner)) = reassigned_owners.iter().find(|(id, _)| *id == image.id) {
            image.dbid = *owner;
            true
        } else {
            !replacements.contains(&image.dbid)
        }
    });
    existing.extend_from_slice(copied_records);
    existing.append(&mut generated.records);
    reclamation.rebase(&mut existing)?;
    generated.database = serialize_artwork_db(&existing, formats)?;
    generated.records = existing;
    Ok(MergedArtwork {
        generated,
        original_database: original_database.to_vec(),
    })
}

impl GeneratedArtwork {
    /// Install into a new artwork database directory without replacing any
    /// existing files. The ArtworkDB is written last. On ordinary I/O errors,
    /// files created by this call are removed; a process interruption can leave
    /// unused `.ithmb` files. Updating an existing ArtworkDB requires a
    /// separate merge and is deliberately rejected by this operation.
    pub fn install_new(&self, artwork_dir: &std::path::Path) -> Result<()> {
        use std::io::Write;
        self.install_new_with_database_write(artwork_dir, |_, file, data| file.write_all(data))
    }

    pub(crate) fn install_new_with_database_write(
        &self,
        artwork_dir: &std::path::Path,
        write_database: impl FnOnce(&std::path::Path, &mut std::fs::File, &[u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        use std::io::Write;
        validate_generated_filenames(&self.files)?;
        if crate::paths::get_path(artwork_dir, "ArtworkDB").is_some() {
            return Err(adb_err("refusing to replace an existing ArtworkDB"));
        }
        let mut created = Vec::new();
        let result = (|| {
            for file in &self.files {
                let path = artwork_dir.join(&file.filename[1..]);
                let mut output = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                created.push(path);
                output.write_all(&file.bytes)?;
                output.flush()?;
            }
            let path = artwork_dir.join("ArtworkDB");
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            created.push(path.clone());
            write_database(&path, &mut output, &self.database)?;
            output.flush()?;
            Ok(())
        })();
        if result.is_err() {
            for path in created {
                let _ = std::fs::remove_file(path);
            }
        }
        result
    }

    /// Install into a new artwork database directory on a [`crate::device_fs::DeviceFs`]
    /// (e.g. an iPhone over AFC), without replacing any existing files.
    ///
    /// The `.ithmb` files are written first, then the `ArtworkDB`. On failure,
    /// files already written to the device are removed. Refuses to overwrite
    /// an existing `ArtworkDB` on the device.
    pub fn install_new_fs(
        &self,
        fs: &dyn crate::device_fs::DeviceFs,
        artwork_dir: &str,
    ) -> Result<()> {
        validate_generated_filenames(&self.files)?;
        if crate::paths::get_path_fs(fs, artwork_dir, "ArtworkDB").is_some() {
            return Err(adb_err("refusing to replace an existing ArtworkDB"));
        }
        let mut created = Vec::new();
        let result = (|| -> Result<()> {
            for file in &self.files {
                let name = &file.filename[1..]; // strip leading ':'
                let path = format!("{artwork_dir}/{name}");
                fs.write(&path, &file.bytes).map_err(crate::Error::from)?;
                created.push(path);
            }
            let db_path = format!("{artwork_dir}/ArtworkDB");
            fs.write(&db_path, &self.database).map_err(crate::Error::from)?;
            created.push(db_path);
            Ok(())
        })();
        if result.is_err() {
            for path in created {
                let _ = fs.remove_file(&path);
            }
        }
        result
    }
}

/// Generate ArtworkDB and thumbnail files from pending file, memory or pixbuf images.
///
/// Callers must assign nonzero artwork IDs and track DBIDs first. A record with
/// `dbid == 0` is a sparse shared reference and is not written again. Existing
/// on-device thumbnails cannot be mixed into this new-file generator. Each
/// format is split after a file reaches libgpod's 256,000,000-byte limit;
/// installation is separate.
pub fn generate_artwork(
    artwork: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: &crate::image::GdkThumbnailProcessor,
) -> Result<GeneratedArtwork> {
    generate_artwork_with_limit(artwork, formats, processor, 256_000_000)
}

/// Generate artwork with a configurable thumbnail file split threshold.
/// Splitting occurs before the next image when the current file has reached
/// the threshold, matching libgpod; the final image may exceed the threshold.
pub fn generate_artwork_with_limit(
    artwork: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: &crate::image::GdkThumbnailProcessor,
    max_file_size: usize,
) -> Result<GeneratedArtwork> {
    generate_artwork_reserved(
        artwork,
        formats,
        crate::image::ThumbnailScaler::Gdk(processor),
        max_file_size,
        std::collections::HashSet::new(),
        &std::collections::BTreeMap::new(),
    )
}

pub(crate) fn generate_artwork_configured(
    artwork: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: crate::image::ThumbnailScaler<'_>,
    logical_uyvy_sizes: &std::collections::BTreeMap<i32, (u32, u32)>,
) -> Result<GeneratedArtwork> {
    generate_artwork_reserved(
        artwork,
        formats,
        processor,
        256_000_000,
        std::collections::HashSet::new(),
        logical_uyvy_sizes,
    )
}

fn generate_artwork_reserved(
    artwork: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: crate::image::ThumbnailScaler<'_>,
    max_file_size: usize,
    mut reserved: std::collections::HashSet<String>,
    logical_uyvy_sizes: &std::collections::BTreeMap<i32, (u32, u32)>,
) -> Result<GeneratedArtwork> {
    use std::collections::HashSet;
    if max_file_size == 0 {
        return Err(adb_err("thumbnail split threshold must be nonzero"));
    }
    let mut ids = HashSet::new();
    let mut dbids = HashSet::new();
    for image in artwork.iter().filter(|image| image.dbid != 0) {
        if image.id == 0 || !ids.insert(image.id) || !dbids.insert(image.dbid) {
            return Err(adb_err(
                "new artwork needs unique nonzero artwork and track IDs",
            ));
        }
        if !image.thumbnail.as_ref().is_some_and(Thumb::is_pending) {
            return Err(adb_err("new artwork requires a pending thumbnail"));
        }
    }
    if formats.is_empty() && !ids.is_empty() {
        return Err(adb_err("no artwork formats were provided"));
    }
    let mut format_ids = HashSet::new();
    if formats
        .iter()
        .any(|format| !format_ids.insert(format.format_id))
    {
        return Err(adb_err("duplicate artwork format ID"));
    }
    let mut records = artwork.to_vec();
    let mut items: Vec<Vec<IpodThumbItem>> = vec![Vec::new(); artwork.len()];
    let mut files = Vec::new();
    for format in formats {
        let mut file_index = 1u32;
        let mut next_builder = |index: &mut u32| -> Result<crate::image::IthmbBuilder> {
            loop {
                let builder = crate::image::IthmbBuilder::new(
                    format.clone(),
                    *index,
                    crate::image::IthmbKind::Artwork,
                )?;
                if reserved.insert(builder.filename()[1..].to_ascii_lowercase()) {
                    return Ok(builder);
                }
                *index = index
                    .checked_add(1)
                    .ok_or_else(|| adb_err("thumbnail file index overflow"))?;
            }
        };
        let mut builder = next_builder(&mut file_index)?;
        for (index, image) in artwork
            .iter()
            .enumerate()
            .filter(|(_, image)| image.dbid != 0)
        {
            if builder.as_bytes().len() >= max_file_size {
                file_index = file_index
                    .checked_add(1)
                    .ok_or_else(|| adb_err("thumbnail file index overflow"))?;
                let next = next_builder(&mut file_index)?;
                let finished = std::mem::replace(&mut builder, next);
                let filename = finished.filename().to_owned();
                files.push(GeneratedIthmb {
                    filename,
                    bytes: finished.into_bytes(),
                });
            }
            let item = if let Some(&(width, height)) = logical_uyvy_sizes.get(&format.format_id) {
                builder.push_scaled_logical_uyvy(
                    processor,
                    image.thumbnail.as_ref().unwrap(),
                    width as usize,
                    height as usize,
                )?
            } else {
                builder.push_scaled(processor, image.thumbnail.as_ref().unwrap())?
            };
            items[index].push(item);
        }
        if !builder.as_bytes().is_empty() {
            let filename = builder.filename().to_owned();
            files.push(GeneratedIthmb {
                filename,
                bytes: builder.into_bytes(),
            });
        }
    }
    for (record, thumbnails) in records.iter_mut().zip(items) {
        if record.dbid != 0 {
            record.thumbnail = Some(Thumb::Ipod {
                items: thumbnails,
                rotation: 0,
            });
        }
    }
    let database = serialize_artwork_db(&records, formats)?;
    Ok(GeneratedArtwork {
        database,
        files,
        records,
    })
}

// ─── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artwork::{Artwork, IpodThumbItem, Thumb};
    use crate::photodb::{PhotoAlbum, PhotoAlbumHeaderLayout, PhotoDb};

    #[test]
    fn new_artwork_install_preserves_existing_files_and_cleans_failed_attempts() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rpod-art-install-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let generated = GeneratedArtwork {
            database: b"db".to_vec(),
            records: vec![],
            files: vec![
                GeneratedIthmb {
                    filename: ":F7_1.ithmb".into(),
                    bytes: b"new7".to_vec(),
                },
                GeneratedIthmb {
                    filename: ":F8_1.ithmb".into(),
                    bytes: b"new8".to_vec(),
                },
            ],
        };
        std::fs::write(dir.join("F8_1.ithmb"), b"existing").unwrap();
        assert!(generated.install_new(&dir).is_err());
        assert!(!dir.join("F7_1.ithmb").exists());
        assert_eq!(std::fs::read(dir.join("F8_1.ithmb")).unwrap(), b"existing");
        assert!(!dir.join("ArtworkDB").exists());
        std::fs::remove_file(dir.join("F8_1.ithmb")).unwrap();
        generated.install_new(&dir).unwrap();
        assert_eq!(std::fs::read(dir.join("ArtworkDB")).unwrap(), b"db");
        assert_eq!(std::fs::read(dir.join("F7_1.ithmb")).unwrap(), b"new7");
        assert!(generated.install_new(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn artworkdb_serializes_track_ids_and_skips_shared_references() {
        let thumb = Thumb::Ipod {
            items: vec![make_item(7, 12, 64, ":F7_1.ithmb")],
            rotation: 0,
        };
        let records = vec![
            Artwork {
                id: 64,
                dbid: 0x1234_5678,
                thumbnail: Some(thumb.clone()),
                ..Default::default()
            },
            Artwork {
                id: 64,
                dbid: 0,
                thumbnail: Some(thumb),
                ..Default::default()
            },
        ];
        let bytes = serialize_artwork_db(&records, &[]).unwrap();
        assert_eq!(u32::from_le_bytes(bytes[28..32].try_into().unwrap()), 64);
        let parsed = parse_photo_db(&bytes).unwrap();
        assert_eq!(parsed.photos.len(), 1);
        assert_eq!(
            (parsed.photos[0].id, parsed.photos[0].dbid),
            (64, 0x1234_5678)
        );
        assert_eq!(
            parsed.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0].offset,
            12
        );
        assert!(serialize_artwork_db(
            &[Artwork {
                id: 0,
                dbid: 2,
                ..Default::default()
            }],
            &[]
        )
        .is_err());
        assert!(serialize_artwork_db(
            &[Artwork {
                id: 65,
                dbid: 2,
                thumbnail: Some(Thumb::new_from_data(vec![1])),
                ..Default::default()
            }],
            &[]
        )
        .is_err());
    }

    fn make_item(format_id: i32, offset: u32, size: u32, filename: &str) -> IpodThumbItem {
        IpodThumbItem {
            filename: filename.to_owned(),
            format_id,
            offset,
            size,
            width: 56,
            height: 56,
            ..IpodThumbItem::default()
        }
    }

    fn make_photo(id: u32) -> Arc<Artwork> {
        Arc::new(Artwork {
            id,
            dbid: id as u64 + 2,
            rating: 80,
            creation_date: 1_234_567_890,
            digitized_date: 987_654_321,
            artwork_size: 4096,
            thumbnail: Some(Thumb::Ipod {
                items: vec![make_item(1017, 0, 4096, ":F00001.ithmb")],
                rotation: 0,
            }),
            ..Artwork::default()
        })
    }

    fn make_db() -> PhotoDb {
        let photo = make_photo(0x40);
        let mut album = PhotoAlbum::new("Photo Library");
        album.album_type = 1;
        album.album_id = 0x64;
        album.prev_album_id = 0;
        album.members = vec![Arc::clone(&photo)];
        PhotoDb {
            mountpoint: None,
            byte_order: ByteOrder::Little,
            album_header_layout: PhotoAlbumHeaderLayout::Packed,
            header_metadata: PhotoDbHeaderMetadata::default(),
            photos: vec![photo],
            photo_albums: vec![album],
            file_formats: vec![(1017, 4096)],
        }
    }

    // --- basic round-trip ---

    #[test]
    fn round_trip_photos() {
        let db = make_db();
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();

        assert_eq!(db2.photos.len(), 1);
        let p = &db2.photos[0];
        assert_eq!(p.id, 0x40);
        assert_eq!(p.dbid, 0x42); // song_id written as id+2
        assert_eq!(p.rating, 80);
        assert_eq!(p.creation_date, 1_234_567_890);
        assert_eq!(p.digitized_date, 987_654_321);
        assert_eq!(p.artwork_size, 4096);
    }

    #[test]
    fn round_trip_thumb_items() {
        let db = make_db();
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();

        let items = db2.photos[0].thumbnail.as_ref().unwrap().ipod_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].format_id, 1017);
        assert_eq!(items[0].filename, ":F00001.ithmb");
        assert_eq!(items[0].size, 4096);
        assert_eq!(items[0].width, 56);
        assert_eq!(items[0].height, 56);
    }

    #[test]
    fn round_trip_albums() {
        let db = make_db();
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();

        assert_eq!(db2.photo_albums.len(), 1);
        let alb = &db2.photo_albums[0];
        assert_eq!(alb.name, "Photo Library");
        assert_eq!(alb.album_type, 1);
        assert_eq!(alb.album_id, 0x64);
        assert_eq!(alb.members.len(), 1);
        assert_eq!(alb.members[0].id, 0x40);
    }

    #[test]
    fn round_trip_file_formats() {
        let db = make_db();
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();
        assert_eq!(db2.file_formats, vec![(1017, 4096)]);
    }

    #[test]
    fn mhod_filename_fits_its_declared_record_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let (tag, kind) = match order {
                ByteOrder::Little => (b"mhod", 3u16.to_le_bytes()),
                ByteOrder::Big => (b"dohm", 3u16.to_be_bytes()),
            };
            let encode = |value: u32| match order {
                ByteOrder::Little => value.to_le_bytes(),
                ByteOrder::Big => value.to_be_bytes(),
            };
            let mut record = [0; 44];
            record[..4].copy_from_slice(tag);
            record[8..12].copy_from_slice(&encode(40));
            record[12..14].copy_from_slice(&kind);
            record[24..28].copy_from_slice(&encode(4));
            record[28] = 1;
            record[36..40].copy_from_slice(b"name");
            let parsed = parse_mhod_string(&record, order).unwrap().unwrap();
            assert_eq!(
                (parsed.kind, parsed.encoding, parsed.text.as_str()),
                (3, 1, "name")
            );

            record[24..28].copy_from_slice(&encode(5));
            assert!(parse_mhod_string(&record, order).is_err());
            record[24..28].copy_from_slice(&encode(u32::MAX));
            assert!(parse_mhod_string(&record, order).is_err());
            record[24..28].copy_from_slice(&encode(4));
            record[8..12].copy_from_slice(&encode(48));
            assert!(parse_mhod_string(&record, order).is_err());
        }
    }

    #[test]
    fn mhod_round_trips_counted_terminators_and_explicit_padding() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for (kind, tag, unit_size) in [
                (1, PhotoDbStringTag::Utf8, 1),
                (3, PhotoDbStringTag::Utf16, 2),
            ] {
                let encode = |value: u32| match order {
                    ByteOrder::Little => value.to_le_bytes(),
                    ByteOrder::Big => value.to_be_bytes(),
                };
                let original = "é📷";
                // Both encodings use six bytes for this text.
                let mut record =
                    write_mhod_string(kind, tag, original, order, &PhotoDbStringTail::default());
                let text_len = 6;
                let string_len = text_len + 2 * unit_size;
                record.truncate(36 + text_len);
                record.resize(36 + string_len, 0);
                record.extend_from_slice(&[0, 0]); // Uncounted terminator bytes.
                let padding_start = record.len();
                record.extend_from_slice(&[0xa7, 0, 0, 0, 0]);
                let total_len = record.len().next_multiple_of(4);
                record.resize(total_len, 0);
                record[8..12].copy_from_slice(&encode(total_len as u32));
                record[24..28].copy_from_slice(&encode(string_len as u32));
                record[15] = (total_len - padding_start) as u8;

                let parsed = parse_mhod_string(&record, order).unwrap().unwrap();
                assert_eq!(parsed.text, original);
                assert_eq!(parsed.tail.terminators, 2);
                assert_eq!(parsed.tail.uncounted, [0, 0]);
                assert_eq!(parsed.tail.padding, [0xa7, 0, 0, 0, 0]);
                assert_eq!(
                    write_mhod_string(kind, tag, &parsed.text, order, &parsed.tail),
                    record
                );

                let renamed = write_mhod_string(kind, tag, "Å", order, &parsed.tail);
                let parsed = parse_mhod_string(&renamed, order).unwrap().unwrap();
                assert_eq!(parsed.text, "Å");
                assert_eq!(
                    write_mhod_string(kind, tag, original, order, &parsed.tail),
                    record
                );
            }
        }
    }

    #[test]
    fn mhod_round_trips_reserved_header_bytes_in_both_byte_orders() {
        let reserved = [
            (14, 0x81),
            (16, 0x12),
            (17, 0x34),
            (18, 0x56),
            (19, 0x78),
            (20, 0x9a),
            (21, 0xbc),
            (22, 0xde),
            (23, 0xf0),
            (29, 0x82),
            (30, 0x23),
            (31, 0x45),
            (32, 0x67),
            (33, 0x89),
            (34, 0xab),
            (35, 0xcd),
        ];
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for (kind, tag) in [(1, PhotoDbStringTag::Utf8), (3, PhotoDbStringTag::Utf16)] {
                let mut record =
                    write_mhod_string(kind, tag, "é📷", order, &PhotoDbStringTail::default());
                for (offset, byte) in reserved {
                    record[offset] = byte;
                }
                let parsed = parse_mhod_string(&record, order).unwrap().unwrap();
                assert_eq!(
                    write_mhod_string(kind, tag, &parsed.text, order, &parsed.tail),
                    record
                );
                let renamed = write_mhod_string(kind, tag, "Edited 🚀", order, &parsed.tail);
                let parsed = parse_mhod_string(&renamed, order).unwrap().unwrap();
                assert_eq!(parsed.text, "Edited 🚀");
                for (offset, byte) in reserved {
                    assert_eq!(renamed[offset], byte);
                }
            }
        }
    }

    #[test]
    fn album_header_layouts_round_trip_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for layout in [
                PhotoAlbumHeaderLayout::Packed,
                PhotoAlbumHeaderLayout::Aligned,
            ] {
                let mut db = make_db();
                db.byte_order = order;
                db.album_header_layout = layout;
                db.photo_albums[0].prev_album_id = 100;

                let mut album = PhotoAlbum::new("Selection");
                album.album_id = 102;
                album.prev_album_id = 101;
                album.song_id = 0x0102_0304_0506_0708;
                album.members = vec![Arc::clone(&db.photos[0]); 2];
                db.photo_albums.push(album);
                let mut album = PhotoAlbum::new("Empty");
                album.album_id = 103;
                album.prev_album_id = 104;
                album.song_id = -1;
                db.photo_albums.push(album);

                let bytes = serialize_photo_db(&db).unwrap();
                let parsed = parse_photo_db(&bytes).unwrap();
                assert_eq!(parsed.album_header_layout, layout);
                assert_eq!(parsed.byte_order, order);
                for (parsed_album, original) in parsed.photo_albums.iter().zip(&db.photo_albums) {
                    assert_eq!(parsed_album.prev_album_id, original.prev_album_id);
                    assert_eq!(parsed_album.song_id, original.song_id);
                }
                assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);

                let (album_tag, thumb_tag): (&[u8], &[u8]) = match order {
                    ByteOrder::Little => (b"mhba", b"mhni"),
                    ByteOrder::Big => (b"abhm", b"inhm"),
                };
                let album_offsets: Vec<_> = bytes
                    .windows(4)
                    .enumerate()
                    .filter_map(|(offset, tag)| (tag == album_tag).then_some(offset))
                    .collect();
                assert_eq!(album_offsets.len(), 3);
                let mut padded = bytes.clone();
                let thumb = bytes.windows(4).position(|tag| tag == thumb_tag).unwrap();
                padded[thumb + 36..thumb + 0x4c].fill(0xa6);
                for (offset, album) in album_offsets.into_iter().zip(&db.photo_albums) {
                    if layout == PhotoAlbumHeaderLayout::Packed {
                        // Both possible previous-ID sequences can appear to match.
                        // Preserve the packed fields and treat byte 64 as padding.
                        let marker = match order {
                            ByteOrder::Little => album.prev_album_id.to_le_bytes(),
                            ByteOrder::Big => album.prev_album_id.to_be_bytes(),
                        };
                        padded[offset + 64..offset + 68].copy_from_slice(&marker);
                    } else {
                        padded[offset + 52..offset + 56].copy_from_slice(&[0x01, 0x24, 0x8e, 0xff]);
                    }
                    padded[offset + 68..offset + 0x94].fill(0xc3);
                }
                let parsed = parse_photo_db(&padded).unwrap();
                assert_eq!(parsed.album_header_layout, layout);
                for (parsed_album, original) in parsed.photo_albums.iter().zip(&db.photo_albums) {
                    assert_eq!(parsed_album.prev_album_id, original.prev_album_id);
                    assert_eq!(parsed_album.song_id, original.song_id);
                }
                assert_eq!(serialize_photo_db(&parsed).unwrap(), padded);
            }
        }
    }

    #[test]
    fn thumbnail_records_preserve_nonstandard_headers_and_tails_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for (padding, tail) in [(vec![], [0; 3]), (vec![0x83; 18], [0xf8, 0x37, 0])] {
                let mut db = make_db();
                db.byte_order = order;
                let photo = Arc::make_mut(&mut db.photos[0]);
                let Some(Thumb::Ipod { items, .. }) = &mut photo.thumbnail else {
                    panic!("expected an on-device thumbnail");
                };
                items[0].mhod_container_header_padding = Some(padding.clone());
                items[0].mhod_container_tail = tail.to_vec();
                let mhni_tail = [0x73, 0x80, 0, 0];
                items[0].mhni_tail = mhni_tail.to_vec();
                db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);

                let bytes = serialize_photo_db(&db).unwrap();
                let (container_tag, image_tag) = match order {
                    ByteOrder::Little => (b"mhod", b"mhni"),
                    ByteOrder::Big => (b"dohm", b"inhm"),
                };
                let container = bytes
                    .windows(4)
                    .position(|tag| tag == container_tag)
                    .unwrap();
                let header_len = read_u32(&bytes, container + 4, order).unwrap() as usize;
                assert_eq!(header_len, 14 + padding.len());
                assert_eq!(&bytes[container + 14..container + header_len], &padding);
                let image = container + header_len;
                assert_eq!(&bytes[image..image + 4], image_tag);
                let image_end = image + read_u32(&bytes, image + 8, order).unwrap() as usize;
                let container_end =
                    container + read_u32(&bytes, container + 8, order).unwrap() as usize;
                let filename = image + read_u32(&bytes, image + 4, order).unwrap() as usize;
                let filename_end =
                    filename + read_u32(&bytes, filename + 8, order).unwrap() as usize;
                assert_eq!(&bytes[filename_end..image_end], &mhni_tail);
                assert_eq!(&bytes[image_end..container_end], &tail);

                let parsed = parse_photo_db(&bytes).unwrap();
                let items = parsed.photos[0].thumbnail.as_ref().unwrap().ipod_items();
                assert_eq!(items[0].filename, ":F00001.ithmb");
                assert_eq!(
                    items[0].mhod_container_header_padding.as_ref(),
                    Some(&padding)
                );
                assert_eq!(items[0].mhni_tail, mhni_tail);
                assert_eq!(items[0].mhod_container_tail, tail);
                assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);

                let mut invalid = bytes;
                invalid[image + 8..image + 12].fill(0xff);
                assert!(parse_photo_db(&invalid).is_err());
            }
        }
    }

    #[test]
    fn mhni_and_mhba_preserve_nonstandard_header_lengths() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for (thumbnail_len, album_len) in [(36, 68), (0x54, 0x9c)] {
                let mut db = make_db();
                db.byte_order = order;
                db.album_header_layout = PhotoAlbumHeaderLayout::Aligned;
                let album = &mut db.photo_albums[0];
                album.prev_album_id = 100;
                album.mhba_header_padding.trailing = Some(vec![0; album_len - 68]);
                let photo = Arc::make_mut(&mut db.photos[0]);
                let Some(Thumb::Ipod { items, .. }) = &mut photo.thumbnail else {
                    panic!("expected an on-device thumbnail");
                };
                items[0].mhni_header_padding = Some(vec![0; thumbnail_len - 36]);
                album.members[0] = Arc::clone(&db.photos[0]);

                let bytes = serialize_photo_db(&db).unwrap();
                let (album_tag, thumb_tag): (&[u8], &[u8]) = match order {
                    ByteOrder::Little => (b"mhba", b"mhni"),
                    ByteOrder::Big => (b"abhm", b"inhm"),
                };
                let album_offset = bytes.windows(4).position(|tag| tag == album_tag).unwrap();
                let thumbnail_offset = bytes.windows(4).position(|tag| tag == thumb_tag).unwrap();
                assert_eq!(
                    read_u32(&bytes, album_offset + 4, order).unwrap() as usize,
                    album_len
                );
                assert_eq!(
                    read_u32(&bytes, thumbnail_offset + 4, order).unwrap() as usize,
                    thumbnail_len
                );
                let parsed = parse_photo_db(&bytes).unwrap();
                assert_eq!(parsed.album_header_layout, PhotoAlbumHeaderLayout::Aligned);
                assert_eq!(parsed.photo_albums[0].name, db.photo_albums[0].name);
                assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn mhii_and_mhia_round_trip_reserved_bytes_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            let mut bytes = serialize_photo_db(&db).unwrap();
            let (photo_tag, member_tag): (&[u8], &[u8]) = match order {
                ByteOrder::Little => (b"mhii", b"mhia"),
                ByteOrder::Big => (b"iihm", b"aihm"),
            };
            let photo = bytes.windows(4).position(|tag| tag == photo_tag).unwrap();
            let member = bytes.windows(4).position(|tag| tag == member_tag).unwrap();
            bytes[photo + 52..photo + 0x98].fill(0xa6);
            bytes[member + 12..member + 16].copy_from_slice(&[0x01, 0x24, 0x8e, 0xff]);
            bytes[member + 20..member + 40].fill(0xc3);
            let parsed = parse_photo_db(&bytes).unwrap();
            assert!(Arc::ptr_eq(
                &parsed.photos[0],
                &parsed.photo_albums[0].members[0]
            ));
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
        }
    }

    #[test]
    fn mhii_preserves_trailing_bytes_with_or_without_thumbnail_children() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for thumbnail_count in [0, 2] {
                let mut db = make_db();
                db.byte_order = order;
                let photo = Arc::make_mut(&mut db.photos[0]);
                let Some(Thumb::Ipod { items, .. }) = &mut photo.thumbnail else {
                    panic!("expected an on-device thumbnail");
                };
                items.resize(thumbnail_count, items[0].clone());
                let tail = [0x9a, 0x71, 0, 0, 0];
                photo.mhii_tail = tail.to_vec();
                db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);

                let bytes = serialize_photo_db(&db).unwrap();
                let tag = match order {
                    ByteOrder::Little => b"mhii",
                    ByteOrder::Big => b"iihm",
                };
                let record = bytes.windows(4).position(|magic| magic == tag).unwrap();
                let end = record + read_u32(&bytes, record + 8, order).unwrap() as usize;
                assert_eq!(
                    read_u32(&bytes, record + 12, order).unwrap() as usize,
                    thumbnail_count
                );
                let mut child_end = record + MHII_HEADER_LEN;
                for _ in 0..thumbnail_count {
                    child_end += read_u32(&bytes, child_end + 8, order).unwrap() as usize;
                }
                assert_eq!(&bytes[child_end..end], &tail);

                let parsed = parse_photo_db(&bytes).unwrap();
                assert_eq!(parsed.photos[0].mhii_tail, tail);
                assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn mhba_preserves_trailing_bytes_after_name_and_members() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for (layout, member_count) in [
                (PhotoAlbumHeaderLayout::Packed, 0),
                (PhotoAlbumHeaderLayout::Aligned, 2),
            ] {
                let mut db = make_db();
                db.byte_order = order;
                db.album_header_layout = layout;
                let album = &mut db.photo_albums[0];
                album.prev_album_id = 100;
                album
                    .members
                    .resize(member_count, Arc::clone(&db.photos[0]));
                let tail = [0x62, 0x31, 0, 0, 0];
                album.mhba_tail = tail.to_vec();

                let bytes = serialize_photo_db(&db).unwrap();
                let tag = match order {
                    ByteOrder::Little => b"mhba",
                    ByteOrder::Big => b"abhm",
                };
                let record = bytes.windows(4).position(|magic| magic == tag).unwrap();
                let end = record + read_u32(&bytes, record + 8, order).unwrap() as usize;
                assert_eq!(read_u32(&bytes, record + 12, order).unwrap(), 1);
                assert_eq!(
                    read_u32(&bytes, record + 16, order).unwrap() as usize,
                    member_count
                );
                let mut child_end = record + MHBA_HEADER_LEN;
                for _ in 0..=member_count {
                    child_end += read_u32(&bytes, child_end + 8, order).unwrap() as usize;
                }
                assert_eq!(&bytes[child_end..end], &tail);

                let parsed = parse_photo_db(&bytes).unwrap();
                assert_eq!(parsed.album_header_layout, layout);
                assert_eq!(parsed.photo_albums[0].mhba_tail, tail);
                assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn mhii_and_mhia_preserve_extended_headers() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            Arc::make_mut(&mut db.photos[0]).mhii_header_padding = Some(vec![0x75; 104]);
            db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
            db.photo_albums[0].set_member_headers(vec![Some(MhiaHeader {
                unknown: [0x80, 2, 0x13, 0x47],
                padding: vec![0x93; 24],
            })]);

            let bytes = serialize_photo_db(&db).unwrap();
            let (photo_tag, member_tag): (&[u8], &[u8]) = match order {
                ByteOrder::Little => (b"mhii", b"mhia"),
                ByteOrder::Big => (b"iihm", b"aihm"),
            };
            let photo = bytes.windows(4).position(|tag| tag == photo_tag).unwrap();
            let member = bytes.windows(4).position(|tag| tag == member_tag).unwrap();
            assert_eq!(read_u32(&bytes, photo + 4, order).unwrap(), 156);
            assert_eq!(read_u32(&bytes, member + 4, order).unwrap(), 44);

            let parsed = parse_photo_db(&bytes).unwrap();
            assert_eq!(
                parsed.photos[0]
                    .thumbnail
                    .as_ref()
                    .unwrap()
                    .ipod_items()
                    .len(),
                1
            );
            assert!(Arc::ptr_eq(
                &parsed.photos[0],
                &parsed.photo_albums[0].members[0]
            ));
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
        }
    }

    // --- member resolution across albums ---

    #[test]
    fn album_member_resolution_shared_arc() {
        let p1 = make_photo(0x40);
        let p2 = make_photo(0x41);
        let mut lib = PhotoAlbum::new("Photo Library");
        lib.album_type = 1;
        lib.album_id = 0x64;
        lib.members = vec![Arc::clone(&p1), Arc::clone(&p2)];
        let mut extra = PhotoAlbum::new("Vacation");
        extra.album_type = 2;
        extra.album_id = 0x65;
        extra.members = vec![Arc::clone(&p2)];

        let db = PhotoDb {
            mountpoint: None,
            byte_order: ByteOrder::Little,
            album_header_layout: PhotoAlbumHeaderLayout::Packed,
            header_metadata: PhotoDbHeaderMetadata::default(),
            photos: vec![p1, p2],
            photo_albums: vec![lib, extra],
            file_formats: vec![],
        };
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();

        assert_eq!(db2.photo_albums.len(), 2);
        assert_eq!(db2.photo_albums[0].members.len(), 2);
        assert_eq!(db2.photo_albums[1].members.len(), 1);
        assert_eq!(db2.photo_albums[1].members[0].id, 0x41);
        // Both albums should share the same Arc for photo 0x41
        assert!(Arc::ptr_eq(
            &db2.photo_albums[0].members[1],
            &db2.photo_albums[1].members[0]
        ));
    }

    // --- empty database ---

    #[test]
    fn empty_db_round_trip() {
        let db = PhotoDb::default();
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();
        assert!(db2.photos.is_empty());
        assert!(db2.photo_albums.is_empty());
        assert!(db2.file_formats.is_empty());
    }

    // --- photo with no thumbs ---

    #[test]
    fn photo_without_thumbs_round_trips() {
        let photo = Arc::new(Artwork {
            id: 0x40,
            dbid: 0x42,
            ..Artwork::default()
        });
        let db = PhotoDb {
            mountpoint: None,
            byte_order: ByteOrder::Little,
            album_header_layout: PhotoAlbumHeaderLayout::Packed,
            header_metadata: PhotoDbHeaderMetadata::default(),
            photos: vec![photo],
            photo_albums: vec![],
            file_formats: vec![],
        };
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();
        assert_eq!(db2.photos.len(), 1);
        assert_eq!(db2.photos[0].id, 0x40);
        let items = db2.photos[0].thumbnail.as_ref().unwrap().ipod_items();
        assert!(items.is_empty());
    }

    // --- binary structure spot-checks ---

    #[test]
    fn mhfd_magic_and_structure() {
        let db = PhotoDb::default();
        let bytes = serialize_photo_db(&db).unwrap();
        assert_eq!(&bytes[0..4], b"mhfd");
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 0x84);
        // num_children = 3
        assert_eq!(i32::from_le_bytes(bytes[20..24].try_into().unwrap()), 3);
        // unknown_flag1 = 2
        assert_eq!(bytes[48], 2);
    }

    #[test]
    fn mhfd_and_mhsd_round_trip_reserved_bytes_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            let mut bytes = serialize_photo_db(&db).unwrap();
            bytes[12..16].copy_from_slice(&[0x01, 0x23, 0x87, 0xff]);
            bytes[24..28].copy_from_slice(&[0x10, 0x32, 0x78, 0xf0]);
            for (index, byte) in bytes[32..0x84].iter_mut().enumerate() {
                *byte = (index as u8).wrapping_add(0x71);
            }
            let mut section = 0x84;
            for index in 1..=3 {
                assert_eq!(read_u16(&bytes, section + 12, order).unwrap(), index);
                bytes[section + 14..section + 0x60].fill(index as u8 * 19);
                section += read_u32(&bytes, section + 8, order).unwrap() as usize;
            }
            assert_eq!(section, bytes.len());

            let parsed = parse_photo_db(&bytes).unwrap();
            assert_eq!(parsed.byte_order, order);
            assert_eq!(parsed.photos[0].id, db.photos[0].id);
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
        }
    }

    #[test]
    fn mhfd_and_mhsd_preserve_extended_headers() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            let mut tail = MHFD_TAIL.to_vec();
            tail.extend_from_slice(&[0x97; 4]);
            db.header_metadata.mhfd = Some(PhotoDbRootHeader {
                unknown1: [0x51, 0x26, 0x47, 0xa2],
                version: 1,
                unknown3: [0; 4],
                tail,
            });
            db.header_metadata.mhsd[1] = Some(vec![0xab; MHSD_PADDING.len() + 8]);

            let bytes = serialize_photo_db(&db).unwrap();
            let root_len = read_u32(&bytes, 4, order).unwrap() as usize;
            assert_eq!(root_len, MHFD_HEADER_LEN + 4);
            let album_section = root_len + read_u32(&bytes, root_len + 8, order).unwrap() as usize;
            assert_eq!(
                read_u32(&bytes, album_section + 4, order).unwrap() as usize,
                MHSD_HEADER_LEN + 8
            );
            let mut parsed = parse_photo_db(&bytes).unwrap();
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);

            parsed.byte_order = match order {
                ByteOrder::Little => ByteOrder::Big,
                ByteOrder::Big => ByteOrder::Little,
            };
            let converted = serialize_photo_db(&parsed).unwrap();
            assert_eq!(read_u32(&converted, 16, parsed.byte_order).unwrap(), 1);
            assert_eq!(&converted[12..16], &bytes[12..16]);
            assert_eq!(&converted[32..root_len], &bytes[32..root_len]);
        }
    }

    #[test]
    fn photo_lists_preserve_nonstandard_header_lengths_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            let padding = [vec![], vec![0x67; 84], vec![0x8e; 92]];
            db.header_metadata.mhl = padding.clone().map(|padding| PhotoDbListMetadata {
                padding: Some(padding),
                ..PhotoDbListMetadata::default()
            });

            let bytes = serialize_photo_db(&db).unwrap();
            let mut section = MHFD_HEADER_LEN;
            for expected in &padding {
                let list = section + MHSD_HEADER_LEN;
                let list_len = read_u32(&bytes, list + 4, order).unwrap() as usize;
                assert_eq!(list_len, MHL_FIELDS_LEN + expected.len());
                assert_eq!(&bytes[list + MHL_FIELDS_LEN..list + list_len], expected);
                assert_eq!(read_u32(&bytes, list + 8, order).unwrap(), 1);
                section += read_u32(&bytes, section + 8, order).unwrap() as usize;
            }
            assert_eq!(section, bytes.len());

            let parsed = parse_photo_db(&bytes).unwrap();
            assert_eq!(parsed.photos[0].id, db.photos[0].id);
            assert_eq!(parsed.photo_albums[0].name, db.photo_albums[0].name);
            assert_eq!(parsed.file_formats, db.file_formats);
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
        }
    }

    #[test]
    fn mhif_preserves_header_lengths_and_duplicate_occurrences() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            let format = db.file_formats[0];
            db.file_formats.extend([format, (10, 32)]);
            db.header_metadata.mhif.insert(
                format,
                vec![
                    None,
                    Some(PhotoDbFormatHeader {
                        unknown: [0x19, 0x37, 0x85, 0xd1],
                        padding: Some(vec![0xb7; 104]),
                    }),
                ],
            );
            db.header_metadata.mhif.insert(
                (10, 32),
                vec![Some(PhotoDbFormatHeader {
                    unknown: [0; 4],
                    padding: Some(Vec::new()),
                })],
            );
            let bytes = serialize_photo_db(&db).unwrap();
            let tag: &[u8] = match order {
                ByteOrder::Little => b"mhif",
                ByteOrder::Big => b"fihm",
            };
            let first = bytes.windows(4).position(|magic| magic == tag).unwrap();
            let mut offset = first;
            for expected in [MHIF_HEADER_LEN, 128, MHIF_FIELDS_LEN] {
                assert_eq!(
                    read_u32(&bytes, offset + 4, order).unwrap() as usize,
                    expected
                );
                assert_eq!(
                    read_u32(&bytes, offset + 8, order).unwrap() as usize,
                    expected
                );
                offset += expected;
            }
            assert_eq!(offset, bytes.len());

            let parsed = parse_photo_db(&bytes).unwrap();
            assert_eq!(parsed.file_formats, db.file_formats);
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);

            let mut invalid = bytes;
            invalid[first + 4..first + 8].fill(0);
            assert!(parse_photo_db(&invalid).is_err());
        }
    }

    #[test]
    fn empty_photo_lists_preserve_trailing_bytes_in_both_byte_orders() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = PhotoDb {
                byte_order: order,
                ..PhotoDb::default()
            };
            let tails = [vec![0xb2, 0x78, 0], vec![0; 8], vec![0x51, 0, 0x27, 0]];
            for (list, tail) in db.header_metadata.mhl.iter_mut().zip(&tails) {
                list.tail = tail.clone();
            }

            let bytes = serialize_photo_db(&db).unwrap();
            let mut section = MHFD_HEADER_LEN;
            for expected in &tails {
                let list = section + MHSD_HEADER_LEN;
                let list_len = read_u32(&bytes, list + 4, order).unwrap() as usize;
                assert_eq!(list_len, MHL_HEADER_LEN);
                assert_eq!(read_u32(&bytes, list + 8, order).unwrap(), 0);
                let end = section + read_u32(&bytes, section + 8, order).unwrap() as usize;
                assert_eq!(&bytes[list + list_len..end], expected);
                section = end;
            }
            assert_eq!(section, bytes.len());

            let parsed = parse_photo_db(&bytes).unwrap();
            assert!(parsed.photos.is_empty());
            assert!(parsed.photo_albums.is_empty());
            assert!(parsed.file_formats.is_empty());
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);
        }
    }

    #[test]
    fn photo_db_preserves_trailing_bytes_inside_and_after_mhfd() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut db = make_db();
            db.byte_order = order;
            let canonical = serialize_photo_db(&db).unwrap();
            let first_section = read_u32(&canonical, 4, order).unwrap() as usize;
            let section_len = read_u32(&canonical, first_section + 8, order).unwrap() as usize;
            // Even a full MHSD record is opaque when it follows the declared sections.
            let tail = &canonical[first_section..first_section + section_len];
            db.header_metadata.mhfd_tail = tail.to_vec();

            let bytes = serialize_photo_db(&db).unwrap();
            assert_eq!(read_u32(&bytes, 4, order).unwrap() as usize, first_section);
            assert_eq!(read_u32(&bytes, 20, order).unwrap(), 3);
            assert_eq!(read_u32(&bytes, 8, order).unwrap() as usize, bytes.len());
            assert_eq!(&bytes[canonical.len()..], tail);

            let mut with_external_suffix = bytes.clone();
            let file_tail = [0x41, 0x72, 0, 0];
            with_external_suffix.extend_from_slice(&file_tail);
            let parsed = parse_photo_db(&with_external_suffix).unwrap();
            assert_eq!(parsed.header_metadata.mhfd_tail, tail);
            assert_eq!(parsed.header_metadata.file_tail, file_tail);
            assert_eq!(parsed.photos.len(), 1);
            assert_eq!(serialize_photo_db(&parsed).unwrap(), with_external_suffix);
        }
    }

    #[test]
    fn photo_db_retains_sparse_section_layout_and_guards_opaque_byte_order() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let unknown = write_mhsd(8, vec![0x51, 0x92, 0, 0], order, None);
            let mut db = PhotoDb {
                byte_order: order,
                ..PhotoDb::default()
            };
            db.header_metadata.sections = Some(vec![
                PhotoDbSection::Unknown(unknown.clone()),
                PhotoDbSection::List {
                    index: 3,
                    has_list: false,
                },
            ]);

            let bytes = serialize_photo_db(&db).unwrap();
            assert_eq!(read_u32(&bytes, 20, order).unwrap(), 2);
            let format_section = MHFD_HEADER_LEN + unknown.len();
            assert_eq!(read_u16(&bytes, format_section + 12, order).unwrap(), 3);
            assert_eq!(bytes.len(), format_section + MHSD_HEADER_LEN);
            let mut parsed = parse_photo_db(&bytes).unwrap();
            assert_eq!(serialize_photo_db(&parsed).unwrap(), bytes);

            parsed.file_formats.push((10, 128));
            parsed.photo_albums.push(PhotoAlbum::new("New album"));
            let edited = serialize_photo_db(&parsed).unwrap();
            assert_eq!(read_u32(&edited, 20, order).unwrap(), 3);
            assert_eq!(&edited[MHFD_HEADER_LEN..format_section], &unknown);
            let album_section =
                format_section + read_u32(&edited, format_section + 8, order).unwrap() as usize;
            assert_eq!(read_u16(&edited, album_section + 12, order).unwrap(), 2);
            let round_trip = parse_photo_db(&edited).unwrap();
            assert_eq!(round_trip.file_formats, [(10, 128)]);
            assert_eq!(round_trip.photo_albums[0].name, "New album");
            assert_eq!(serialize_photo_db(&round_trip).unwrap(), edited);

            parsed.byte_order = match order {
                ByteOrder::Little => ByteOrder::Big,
                ByteOrder::Big => ByteOrder::Little,
            };
            assert!(serialize_photo_db(&parsed).is_err());
        }
    }

    #[test]
    fn mhsd_indices_written_correctly() {
        let db = PhotoDb::default();
        let bytes = serialize_photo_db(&db).unwrap();
        // First mhsd starts at 0x84
        let off1 = 0x84usize;
        assert_eq!(&bytes[off1..off1 + 4], b"mhsd");
        assert_eq!(
            u16::from_le_bytes(bytes[off1 + 12..off1 + 14].try_into().unwrap()),
            1
        );
    }

    #[test]
    fn mhod_type1_encoding() {
        let mhod = write_mhod_string(
            1,
            PhotoDbStringTag::Utf8,
            "Hello",
            ByteOrder::Little,
            &PhotoDbStringTail::default(),
        );
        assert_eq!(&mhod[0..4], b"mhod");
        assert_eq!(u32::from_le_bytes(mhod[4..8].try_into().unwrap()), 24);
        assert_eq!(u16::from_le_bytes(mhod[12..14].try_into().unwrap()), 1);
        assert_eq!(mhod[28], 1); // encoding = UTF-8
        assert_eq!(u32::from_le_bytes(mhod[24..28].try_into().unwrap()), 5);
        assert_eq!(&mhod[36..41], b"Hello");
    }

    #[test]
    fn mhod_type3_utf16_encoding() {
        let mhod = write_mhod_string(
            3,
            PhotoDbStringTag::Utf16,
            ":F00001.ithmb",
            ByteOrder::Little,
            &PhotoDbStringTail::default(),
        );
        assert_eq!(&mhod[0..4], b"mhod");
        assert_eq!(u16::from_le_bytes(mhod[12..14].try_into().unwrap()), 3);
        assert_eq!(mhod[28], 2); // encoding = UTF-16
        let byte_len = u32::from_le_bytes(mhod[24..28].try_into().unwrap());
        assert_eq!(byte_len, 13 * 2);
        // First code unit of ":F00001.ithmb" = ':' = 0x003A LE = [0x3A, 0x00]
        assert_eq!(mhod[36], 0x3A);
        assert_eq!(mhod[37], 0x00);
    }

    #[test]
    fn reject_wrong_magic() {
        let err = parse_photo_db(b"badmagic").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ArtworkDb);
    }

    #[test]
    fn reject_truncated_header() {
        let err = parse_photo_db(b"mhfd").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::ArtworkDb);
    }

    // --- multi-format round-trip ---

    #[test]
    fn multiple_file_formats_round_trip() {
        let db = PhotoDb {
            file_formats: vec![(1017, 4096), (1016, 8192), (1020, 2048)],
            ..PhotoDb::default()
        };
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();
        assert_eq!(
            db2.file_formats,
            vec![(1017, 4096), (1016, 8192), (1020, 2048)]
        );
    }

    // --- album flags round-trip ---

    #[test]
    fn album_flags_round_trip() {
        let mut album = PhotoAlbum::new("Slideshow");
        album.album_type = 2;
        album.album_id = 0x65;
        album.playmusic = true;
        album.repeat = true;
        album.random = false;
        album.show_titles = true;
        album.transition_direction = 3;
        album.slide_duration = 5;
        album.transition_duration = 1000;
        album.song_id = 0x1234_5678_9ABC_DEF0;
        album.prev_album_id = 0x64;

        let db = PhotoDb {
            photo_albums: vec![album],
            ..PhotoDb::default()
        };
        let bytes = serialize_photo_db(&db).unwrap();
        let db2 = parse_photo_db(&bytes).unwrap();
        let alb = &db2.photo_albums[0];
        assert_eq!(alb.name, "Slideshow");
        assert!(alb.playmusic);
        assert!(alb.repeat);
        assert!(!alb.random);
        assert!(alb.show_titles);
        assert_eq!(alb.transition_direction, 3);
        assert_eq!(alb.slide_duration, 5);
        assert_eq!(alb.transition_duration, 1000);
        assert_eq!(alb.song_id, 0x1234_5678_9ABC_DEF0u64 as i64);
        assert_eq!(alb.prev_album_id, 0x64);
    }
}
