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

use std::collections::HashMap;
use std::sync::Arc;

use crate::artwork::{Artwork, IpodThumbItem, Thumb};
use crate::error::ErrorKind;
use crate::image::ByteOrder;
use crate::photodb::{PhotoAlbum, PhotoDb};
use crate::{Error, Result};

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

struct RawAlbum {
    album: PhotoAlbum,
    member_ids: Vec<u32>,
}

struct ParseState {
    photos: Vec<Arc<Artwork>>,
    raw_albums: Vec<RawAlbum>,
    file_formats: Vec<(i32, u32)>,
}

// ─── parser ──────────────────────────────────────────────────────────────────

/// Parse a string-type mhod record.
///
/// Returns `(mhod_type, string)` on success, or `None` when the record is too
/// short to contain string data.  Mirrors `parse_mhod_string()`.
fn parse_mhod_string(data: &[u8], order: ByteOrder) -> Result<Option<(u16, String)>> {
    check_magic_order(data, b"mhod", order)?;
    let total_len = read_u32(data, 8, order)? as usize;
    if total_len < 36 {
        return Ok(None);
    }
    let mhod_type = read_u16(data, 12, order)?;
    let string_len = read_u32(data, 24, order)? as usize;
    let encoding = u8_at(data, 28)?;

    if data.len() < 36 + string_len {
        return Err(adb_err("mhod string data truncated"));
    }
    let raw = &data[36..36 + string_len];
    let s = match encoding {
        2 => {
            // UTF-16 LE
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
    Ok(Some((mhod_type, s)))
}

/// Parse one mhni record and append the resulting `IpodThumbItem` to `thumb`.
///
/// Mirrors `parse_photo_mhni()`.
fn parse_photo_mhni(data: &[u8], thumb: &mut Thumb, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhni", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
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
    if num_children > 0 && total_len > header_len {
        let child = data.get(header_len..total_len).unwrap_or_default();
        if child.len() >= 12 && check_magic_order(child, b"mhod", order).is_ok() {
            if let Ok(Some((3, fname))) = parse_mhod_string(child, order) {
                filename = fname;
            }
        }
    }

    thumb.ipod_add_item(IpodThumbItem {
        filename,
        format_id,
        offset,
        size,
        width,
        height,
        horizontal_padding,
        vertical_padding,
    });
    Ok(())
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
        // MHOD_ARTWORK_TYPE_THUMBNAIL — contains one mhni child
        let child = data.get(header_len..total_len).unwrap_or_default();
        if !child.is_empty() {
            parse_photo_mhni(child, thumb, order)?;
        }
    }
    Ok(())
}

/// Parse one mhif record and record its format.  Mirrors `parse_mhif()`.
fn parse_mhif(data: &[u8], state: &mut ParseState, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhif", order)?;
    let format_id = read_i32(data, 16, order)?;
    let image_size = read_u32(data, 20, order)?;
    state.file_formats.push((format_id, image_size));
    Ok(())
}

/// Parse one mhia record and return its image_id.  Mirrors `parse_mhia()`.
fn parse_mhia(data: &[u8], order: ByteOrder) -> Result<u32> {
    check_magic_order(data, b"mhia", order)?;
    read_u32(data, 16, order)
}

/// Parse one mhii record (a photo entry).  Mirrors `parse_mhii()` for the
/// `DB_TYPE_PHOTO` path.
fn parse_mhii(data: &[u8], state: &mut ParseState, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhii", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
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
    artwork.unk028 = unk028;
    artwork.rating = rating;
    artwork.unk036 = unk036;
    artwork.creation_date = orig_date as i64;
    artwork.digitized_date = digitized_date as i64;
    artwork.artwork_size = artwork_size;
    artwork.thumbnail = Some(Thumb::ipod_new());

    let mut cur = header_len;
    let mut remaining = num_children;
    while remaining > 0 && cur < total_len {
        let child = match data.get(cur..total_len) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        if let Some(thumb) = artwork.thumbnail.as_mut() {
            parse_photo_mhod(&child[..child_total], thumb, order)?;
        }
        cur += child_total;
        remaining -= 1;
    }

    state.photos.push(Arc::new(artwork));
    Ok(())
}

/// Parse one mhba record (a photo album).  Mirrors `parse_mhba()`.
fn parse_mhba(data: &[u8], state: &mut ParseState, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhba", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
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
    let song_id = read_i64(data, 52, order)?;
    let prev_album_id = read_i32(data, 60, order)?;

    let mut name = String::new();

    // Parse mhod children to find the album name (type 1).
    let mut cur = header_len;
    let mut mhod_rem = num_mhods;
    while mhod_rem > 0 && cur < total_len {
        let child = match data.get(cur..total_len) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        if let Ok(Some((1, n))) = parse_mhod_string(&child[..child_total], order) {
            name = n;
        }
        cur += child_total;
        mhod_rem -= 1;
    }

    // Parse mhia children (member image IDs).
    let mut member_ids = Vec::new();
    let mut mhia_rem = num_mhias;
    while mhia_rem > 0 && cur < total_len {
        let child = match data.get(cur..total_len) {
            Some(s) if s.len() >= 20 => s,
            _ => break,
        };
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        if let Ok(id) = parse_mhia(&child[..child_total], order) {
            member_ids.push(id);
        }
        cur += child_total;
        mhia_rem -= 1;
    }

    let album = PhotoAlbum {
        name,
        members: Vec::new(),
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
    state.raw_albums.push(RawAlbum { album, member_ids });
    Ok(())
}

/// Parse a list header (mhli, mhla, or mhlf) and iterate its children.
///
/// `data` is the full slice of the list record; `total_extent` is how many
/// bytes of `data` are available (equals the parent mhsd's allocated child
/// region). These records have no `total_len` field of their own.
fn parse_mhl<F>(
    data: &[u8],
    total_extent: usize,
    order: ByteOrder,
    mut parse_child: F,
) -> Result<()>
where
    F: FnMut(&[u8]) -> Result<()>,
{
    let header_len = read_u32(data, 4, order)? as usize;
    let num_children = read_i32(data, 8, order)?;
    let mut cur = header_len;
    let mut remaining = num_children;
    while remaining > 0 && cur < total_extent {
        let child = match data.get(cur..total_extent) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || cur + child_total > total_extent {
            break;
        }
        parse_child(&child[..child_total])?;
        cur += child_total;
        remaining -= 1;
    }
    Ok(())
}

/// Parse one mhsd section.  Mirrors `parse_mhsd()`.
fn parse_mhsd(data: &[u8], state: &mut ParseState, order: ByteOrder) -> Result<()> {
    check_magic_order(data, b"mhsd", order)?;
    let header_len = read_u32(data, 4, order)? as usize;
    let total_len = read_u32(data, 8, order)? as usize;
    let index = read_i16(data, 12, order)?;

    if total_len > data.len() {
        return Err(adb_err("mhsd total_len exceeds buffer"));
    }
    let child = data.get(header_len..total_len).unwrap_or_default();
    if child.is_empty() {
        return Ok(());
    }

    match index {
        1 => {
            check_magic_order(child, b"mhli", order)?;
            parse_mhl(child, child.len(), order, |c| parse_mhii(c, state, order))?;
        }
        2 => {
            check_magic_order(child, b"mhla", order)?;
            parse_mhl(child, child.len(), order, |c| parse_mhba(c, state, order))?;
        }
        3 => {
            check_magic_order(child, b"mhlf", order)?;
            parse_mhl(child, child.len(), order, |c| parse_mhif(c, state, order))?;
        }
        _ => {} // unknown section index — skip
    }
    Ok(())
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

    if total_len > data.len() {
        return Err(adb_err("mhfd total_len exceeds buffer"));
    }

    let mut state = ParseState {
        photos: Vec::new(),
        raw_albums: Vec::new(),
        file_formats: Vec::new(),
    };

    let mut cur = header_len;
    let mut remaining = num_children;
    while remaining > 0 && cur < total_len {
        let child = match data.get(cur..total_len) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = read_u32(child, 8, order)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        parse_mhsd(&child[..child_total], &mut state, order)?;
        cur += child_total;
        remaining -= 1;
    }

    // Resolve album member IDs → Arc<Artwork>.
    let photo_map: HashMap<u32, Arc<Artwork>> =
        state.photos.iter().map(|p| (p.id, Arc::clone(p))).collect();

    let photo_albums = state
        .raw_albums
        .into_iter()
        .map(|raw| {
            let members = raw
                .member_ids
                .iter()
                .filter_map(|id| photo_map.get(id).map(Arc::clone))
                .collect();
            let mut album = raw.album;
            album.members = members;
            album
        })
        .collect();

    Ok(PhotoDb {
        mountpoint: None,
        byte_order: order,
        photos: state.photos,
        photo_albums,
        file_formats: state.file_formats,
    })
}

// ─── serializer ──────────────────────────────────────────────────────────────

/// Write a type-1 mhod (album name, UTF-8).
///
/// `header_len` is always 24 (sizeof `ArtworkDB_MhodHeader`), string data
/// starts at offset 36 (sizeof `ArtworkDB_MhodHeaderString`).
/// Mirrors `write_mhod_type_1()`.
fn write_mhod_type1(name: &str) -> Vec<u8> {
    let bytes = name.as_bytes();
    let string_len = bytes.len() as u32;
    let payload = 36u32 + string_len;
    let padding = (4 - payload % 4) % 4;
    let total_len = payload + padding;

    let mut out = vec![0u8; total_len as usize];
    out[0..4].copy_from_slice(b"mhod");
    put_u32_le(&mut out, 4, 24); // header_len = sizeof(ArtworkDB_MhodHeader)
    put_u32_le(&mut out, 8, total_len);
    put_u16_le(&mut out, 12, 1); // MHOD_ARTWORK_TYPE_ALBUM_NAME
    put_u8(&mut out, 15, padding as u8); // padding_len
    put_u32_le(&mut out, 24, string_len);
    put_u8(&mut out, 28, 1); // encoding = UTF-8
    out[36..36 + bytes.len()].copy_from_slice(bytes);
    out
}

/// Write a type-3 mhod (filename, UTF-16 LE).  Mirrors `write_mhod_type_3()`.
fn write_mhod_type3(filename: &str) -> Vec<u8> {
    let utf16: Vec<u16> = filename.encode_utf16().collect();
    let string_byte_len = (utf16.len() * 2) as u32;
    let payload = 36u32 + string_byte_len;
    let padding = (4 - payload % 4) % 4;
    let total_len = payload + padding;

    let mut out = vec![0u8; total_len as usize];
    out[0..4].copy_from_slice(b"mhod");
    put_u32_le(&mut out, 4, 24);
    put_u32_le(&mut out, 8, total_len);
    put_u16_le(&mut out, 12, 3); // MHOD_ARTWORK_TYPE_FILE_NAME
    put_u8(&mut out, 15, padding as u8);
    put_u32_le(&mut out, 24, string_byte_len);
    put_u8(&mut out, 28, 2); // encoding = UTF-16 LE
    let str_start = 36usize;
    for (i, unit) in utf16.iter().enumerate() {
        out[str_start + i * 2..str_start + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    out
}

/// Write one mhni record.  Mirrors `write_mhni()`.
fn write_mhni(item: &IpodThumbItem) -> Vec<u8> {
    let filename_mhod = write_mhod_type3(&item.filename);
    let total_len = 0x4cu32 + filename_mhod.len() as u32;

    let mut out = vec![0u8; 0x4c];
    out[0..4].copy_from_slice(b"mhni");
    put_u32_le(&mut out, 4, 0x4c);
    put_u32_le(&mut out, 8, total_len);
    put_i32_le(&mut out, 12, 1); // num_children
    put_i32_le(&mut out, 16, item.format_id);
    put_u32_le(&mut out, 20, item.offset);
    put_u32_le(&mut out, 24, item.size);
    put_i16_le(&mut out, 28, item.vertical_padding);
    put_i16_le(&mut out, 30, item.horizontal_padding);
    put_i16_le(&mut out, 32, item.height);
    put_i16_le(&mut out, 34, item.width);
    out.extend(filename_mhod);
    out
}

/// Write one type-2 mhod container (thumbnail wrapper around an mhni).
/// Mirrors `write_mhod()`.
fn write_mhod_container(item: &IpodThumbItem) -> Vec<u8> {
    let mhni = write_mhni(item);
    let total_len = 24u32 + mhni.len() as u32;

    let mut out = vec![0u8; 24];
    out[0..4].copy_from_slice(b"mhod");
    put_u32_le(&mut out, 4, 24); // header_len = sizeof(ArtworkDB_MhodHeader)
    put_u32_le(&mut out, 8, total_len);
    put_u16_le(&mut out, 12, 2); // MHOD_ARTWORK_TYPE_THUMBNAIL
    out.extend(mhni);
    out
}

/// Write one mhii record.  For PhotoDB `song_id = artwork.id + 2`, matching
/// the `DB_TYPE_PHOTO` branch of `write_mhii()`.
fn write_mhii(photo: &Artwork, song_id: u64) -> Vec<u8> {
    let items = photo
        .thumbnail
        .as_ref()
        .map(Thumb::ipod_items)
        .unwrap_or(&[]);
    let mhod_bytes: Vec<u8> = items.iter().flat_map(write_mhod_container).collect();
    let total_len = 0x98u32 + mhod_bytes.len() as u32;

    let mut out = vec![0u8; 0x98];
    out[0..4].copy_from_slice(b"mhii");
    put_u32_le(&mut out, 4, 0x98);
    put_u32_le(&mut out, 8, total_len);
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
    out.extend(mhod_bytes);
    out
}

/// Write the mhli (image-list) section.  Mirrors `write_mhli()`.
fn write_mhli(photos: &[Arc<Artwork>]) -> Vec<u8> {
    let body: Vec<u8> = photos
        .iter()
        .flat_map(|p| write_mhii(p, p.id as u64 + 2))
        .collect();
    let mut out = vec![0u8; 0x5c];
    out[0..4].copy_from_slice(b"mhli");
    put_u32_le(&mut out, 4, 0x5c);
    put_i32_le(&mut out, 8, photos.len() as i32);
    out.extend(body);
    out
}

/// Write one mhia record (album member reference).  Mirrors `write_mhia()`.
fn write_mhia(image_id: u32) -> Vec<u8> {
    let mut out = vec![0u8; 40];
    out[0..4].copy_from_slice(b"mhia");
    put_u32_le(&mut out, 4, 40); // header_len
    put_u32_le(&mut out, 8, 40); // total_len = header_len (leaf)
                                 // unknown1 at offset 12 = 0
    put_u32_le(&mut out, 16, image_id);
    out
}

/// Write one mhba record (album).  Mirrors `write_mhba()`.
fn write_mhba(album: &PhotoAlbum) -> Vec<u8> {
    let name_mhod = write_mhod_type1(&album.name);
    let mhia_bytes: Vec<u8> = album
        .members
        .iter()
        .flat_map(|p| write_mhia(p.id))
        .collect();
    let total_len = 0x94u32 + name_mhod.len() as u32 + mhia_bytes.len() as u32;

    let mut out = vec![0u8; 0x94];
    out[0..4].copy_from_slice(b"mhba");
    put_u32_le(&mut out, 4, 0x94);
    put_u32_le(&mut out, 8, total_len);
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
    put_i64_le(&mut out, 52, album.song_id);
    put_i32_le(&mut out, 60, album.prev_album_id);
    out.extend(name_mhod);
    out.extend(mhia_bytes);
    out
}

/// Write the mhla (album-list) section.  Mirrors `write_mhla()`.
fn write_mhla(albums: &[PhotoAlbum]) -> Vec<u8> {
    let body: Vec<u8> = albums.iter().flat_map(write_mhba).collect();
    let mut out = vec![0u8; 0x5c];
    out[0..4].copy_from_slice(b"mhla");
    put_u32_le(&mut out, 4, 0x5c);
    put_i32_le(&mut out, 8, albums.len() as i32);
    out.extend(body);
    out
}

/// Write one mhif record.  Mirrors `write_mhif()`.
fn write_mhif(format_id: i32, image_size: u32) -> Vec<u8> {
    let mut out = vec![0u8; 0x7c];
    out[0..4].copy_from_slice(b"mhif");
    put_u32_le(&mut out, 4, 0x7c);
    put_u32_le(&mut out, 8, 0x7c); // total_len = header_len (leaf)
                                   // unknown1 at offset 12 = 0
    put_i32_le(&mut out, 16, format_id);
    put_u32_le(&mut out, 20, image_size);
    out
}

/// Write the mhlf (file-format-list) section.  Mirrors `write_mhlf()`.
fn write_mhlf(formats: &[(i32, u32)]) -> Vec<u8> {
    let body: Vec<u8> = formats
        .iter()
        .flat_map(|&(fid, isz)| write_mhif(fid, isz))
        .collect();
    let mut out = vec![0u8; 0x5c];
    out[0..4].copy_from_slice(b"mhlf");
    put_u32_le(&mut out, 4, 0x5c);
    put_i32_le(&mut out, 8, formats.len() as i32);
    out.extend(body);
    out
}

/// Wrap a list body in an mhsd envelope.  Mirrors `write_mhsd()`.
fn write_mhsd(index: u16, body: Vec<u8>) -> Vec<u8> {
    let total_len = 0x60u32 + body.len() as u32;
    let mut out = vec![0u8; 0x60];
    out[0..4].copy_from_slice(b"mhsd");
    put_u32_le(&mut out, 4, 0x60);
    put_u32_le(&mut out, 8, total_len);
    put_u16_le(&mut out, 12, index);
    out.extend(body);
    out
}

/// Serialize a `PhotoDb` into the binary PhotoDB format.
///
/// IDs (`Artwork::id`, `PhotoAlbum::album_id`) must be set before calling;
/// this function writes them as-is. Thumbnail generation and installation
/// are handled by the mountpoint writer.
pub fn serialize_photo_db(db: &PhotoDb) -> Result<Vec<u8>> {
    if db.byte_order == ByteOrder::Big {
        return Ok(crate::photodb_be::serialize(db));
    }
    let mhsd1 = write_mhsd(1, write_mhli(&db.photos));
    let mhsd2 = write_mhsd(2, write_mhla(&db.photo_albums));
    let mhsd3 = write_mhsd(3, write_mhlf(&db.file_formats));

    let next_id = (db.max_photo_id().max(0) + 1) as u32;
    let total_len = 0x84u32 + (mhsd1.len() + mhsd2.len() + mhsd3.len()) as u32;

    let mut out = vec![0u8; 0x84];
    out[0..4].copy_from_slice(b"mhfd");
    put_u32_le(&mut out, 4, 0x84);
    put_u32_le(&mut out, 8, total_len);
    // unknown1 at offset 12 = 0
    put_i32_le(&mut out, 16, 2); // unknown2 = 2 (iTunes 4.9+ ArtworkDB format)
    put_i32_le(&mut out, 20, 3); // num_children = 3 (mhli, mhla, mhlf)
                                 // unknown3 at offset 24 = 0
    put_u32_le(&mut out, 28, next_id);
    // unknown5, unknown6 at offsets 32, 40 = 0
    out[48] = 2; // unknown_flag1
                 // unknown_flag2..4, unknown8..11 = 0
    out.extend(mhsd1);
    out.extend(mhsd2);
    out.extend(mhsd3);
    Ok(out)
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
        body.extend(write_mhii(image, image.dbid));
        count = count
            .checked_add(1)
            .ok_or_else(|| adb_err("too many ArtworkDB records"))?;
    }
    let mut mhli = vec![0u8; 0x5c];
    mhli[0..4].copy_from_slice(b"mhli");
    put_u32_le(&mut mhli, 4, 0x5c);
    put_i32_le(&mut mhli, 8, count);
    mhli.extend(body);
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
    let sections = [
        write_mhsd(1, mhli),
        write_mhsd(2, write_mhla(&[])),
        write_mhsd(3, write_mhlf(&sizes)),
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
        Some(processor),
        max_file_size,
        &[],
        &[],
        &[],
        &[],
        &std::collections::BTreeMap::new(),
    )
}

pub(crate) fn merge_existing_artwork_replacing(
    artwork_dir: &std::path::Path,
    additions: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: Option<&crate::image::GdkThumbnailProcessor>,
    max_file_size: usize,
    replacements: &[u64],
    reassigned_owners: &[(u32, u64)],
    removed_ids: &[u32],
    copied_records: &[Artwork],
    logical_uyvy_sizes: &std::collections::BTreeMap<i32, (u32, u32)>,
) -> Result<MergedArtwork> {
    use std::collections::HashSet;
    let path = crate::paths::get_path(artwork_dir, "ArtworkDB")
        .ok_or_else(|| adb_err("existing ArtworkDB not found"))?;
    if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
        return Err(adb_err("existing ArtworkDB must be a regular file"));
    }
    let original_database = std::fs::read(path)?;
    let parsed = parse_photo_db(&original_database)?;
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
    let mut reserved = HashSet::new();
    for entry in std::fs::read_dir(artwork_dir)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            reserved.insert(name.to_ascii_lowercase());
        }
    }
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
        if removed_ids.contains(&image.id) {
            return false;
        }
        if let Some((_, owner)) = reassigned_owners.iter().find(|(id, _)| *id == image.id) {
            image.dbid = *owner;
            true
        } else {
            !replacements.contains(&image.dbid)
        }
    });
    existing.extend_from_slice(copied_records);
    existing.append(&mut generated.records);
    generated.database = serialize_artwork_db(&existing, formats)?;
    generated.records = existing;
    Ok(MergedArtwork {
        generated,
        original_database,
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
            created.push(path);
            output.write_all(&self.database)?;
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
}

/// Generate ArtworkDB and RGB thumbnail files from pending file/memory images.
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
        processor,
        max_file_size,
        std::collections::HashSet::new(),
        &std::collections::BTreeMap::new(),
    )
}

pub(crate) fn generate_artwork_configured(
    artwork: &[Artwork],
    formats: &[crate::sysinfo::ArtworkFormat],
    processor: &crate::image::GdkThumbnailProcessor,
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
    processor: &crate::image::GdkThumbnailProcessor,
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
        if !matches!(
            image.thumbnail,
            Some(Thumb::File { .. } | Thumb::Memory { .. })
        ) {
            return Err(adb_err(
                "new artwork requires a pending file or memory thumbnail",
            ));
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
                builder.push_thumb_logical_uyvy(
                    processor,
                    image.thumbnail.as_ref().unwrap(),
                    width as usize,
                    height as usize,
                )?
            } else {
                builder.push_thumb(processor, image.thumbnail.as_ref().unwrap())?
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
    use crate::photodb::{PhotoAlbum, PhotoDb};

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
            horizontal_padding: 0,
            vertical_padding: 0,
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
        let mhod = write_mhod_type1("Hello");
        assert_eq!(&mhod[0..4], b"mhod");
        assert_eq!(u32::from_le_bytes(mhod[4..8].try_into().unwrap()), 24);
        assert_eq!(u16::from_le_bytes(mhod[12..14].try_into().unwrap()), 1);
        assert_eq!(mhod[28], 1); // encoding = UTF-8
        assert_eq!(u32::from_le_bytes(mhod[24..28].try_into().unwrap()), 5);
        assert_eq!(&mhod[36..41], b"Hello");
    }

    #[test]
    fn mhod_type3_utf16_encoding() {
        let mhod = write_mhod_type3(":F00001.ithmb");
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
