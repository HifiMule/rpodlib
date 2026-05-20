//! ArtworkDB / PhotoDB binary parse + serialize.
//!
//! Ports the file-format layer from `db-artwork-parser.c` and
//! `db-artwork-writer.c`.  The iTunesDB artwork-association path
//! (`mhfd_associate_itunesdb_artwork`, `ipod_write_artwork_db`) and all
//! pixel / `.ithmb` processing are out of scope.
//!
//! # Byte-order
//! The format is assumed to be little-endian throughout (all real iPod
//! Classic / Photo / Nano devices).  Big-endian mobile-phone support is
//! explicitly out of scope.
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

fn u16_le(data: &[u8], off: usize) -> Result<u16> {
    data.get(off..off + 2)
        .and_then(|b| b.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| adb_err("record truncated"))
}

fn i16_le(data: &[u8], off: usize) -> Result<i16> {
    u16_le(data, off).map(|v| v as i16)
}

fn u32_le(data: &[u8], off: usize) -> Result<u32> {
    data.get(off..off + 4)
        .and_then(|b| b.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| adb_err("record truncated"))
}

fn i32_le(data: &[u8], off: usize) -> Result<i32> {
    u32_le(data, off).map(|v| v as i32)
}

fn u64_le(data: &[u8], off: usize) -> Result<u64> {
    data.get(off..off + 8)
        .and_then(|b| b.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| adb_err("record truncated"))
}

fn i64_le(data: &[u8], off: usize) -> Result<i64> {
    u64_le(data, off).map(|v| v as i64)
}

fn check_magic(data: &[u8], magic: &[u8; 4]) -> Result<()> {
    if data.get(..4) == Some(magic.as_ref()) {
        Ok(())
    } else {
        Err(adb_err(format!(
            "expected magic {:?}, got {:?}",
            std::str::from_utf8(magic).unwrap_or("????"),
            std::str::from_utf8(data.get(..4).unwrap_or(b"????")).unwrap_or("????")
        )))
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
fn parse_mhod_string(data: &[u8]) -> Result<Option<(u16, String)>> {
    check_magic(data, b"mhod")?;
    let total_len = u32_le(data, 8)? as usize;
    if total_len < 36 {
        return Ok(None);
    }
    let mhod_type = u16_le(data, 12)?;
    let string_len = u32_le(data, 24)? as usize;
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
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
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
fn parse_photo_mhni(data: &[u8], thumb: &mut Thumb) -> Result<()> {
    check_magic(data, b"mhni")?;
    let header_len = u32_le(data, 4)? as usize;
    let total_len = u32_le(data, 8)? as usize;
    let num_children = i32_le(data, 12)?;
    let format_id = i32_le(data, 16)?;
    let offset = u32_le(data, 20)?;
    let size = u32_le(data, 24)?;
    let vertical_padding = i16_le(data, 28)?;
    let horizontal_padding = i16_le(data, 30)?;
    let height = i16_le(data, 32)?;
    let width = i16_le(data, 34)?;

    // Parse the type-3 mhod child (filename), if present.
    let mut filename = String::new();
    if num_children > 0 && total_len > header_len {
        let child = data.get(header_len..total_len).unwrap_or_default();
        if child.len() >= 12 && child.get(..4) == Some(b"mhod") {
            if let Ok(Some((3, fname))) = parse_mhod_string(child) {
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
fn parse_photo_mhod(data: &[u8], thumb: &mut Thumb) -> Result<()> {
    check_magic(data, b"mhod")?;
    let header_len = u32_le(data, 4)? as usize;
    let total_len = u32_le(data, 8)? as usize;
    let mhod_type = i16_le(data, 12)?;

    if mhod_type == 2 {
        // MHOD_ARTWORK_TYPE_THUMBNAIL — contains one mhni child
        let child = data.get(header_len..total_len).unwrap_or_default();
        if !child.is_empty() {
            parse_photo_mhni(child, thumb)?;
        }
    }
    Ok(())
}

/// Parse one mhif record and record its format.  Mirrors `parse_mhif()`.
fn parse_mhif(data: &[u8], state: &mut ParseState) -> Result<()> {
    check_magic(data, b"mhif")?;
    let format_id = i32_le(data, 16)?;
    let image_size = u32_le(data, 20)?;
    state.file_formats.push((format_id, image_size));
    Ok(())
}

/// Parse one mhia record and return its image_id.  Mirrors `parse_mhia()`.
fn parse_mhia(data: &[u8]) -> Result<u32> {
    check_magic(data, b"mhia")?;
    u32_le(data, 16)
}

/// Parse one mhii record (a photo entry).  Mirrors `parse_mhii()` for the
/// `DB_TYPE_PHOTO` path.
fn parse_mhii(data: &[u8], state: &mut ParseState) -> Result<()> {
    check_magic(data, b"mhii")?;
    let header_len = u32_le(data, 4)? as usize;
    let total_len = u32_le(data, 8)? as usize;
    let num_children = i32_le(data, 12)?;
    let image_id = u32_le(data, 16)?;
    // MhiiHeader is __packed__ in C; song_id at offset 20 may be unaligned.
    // u64_le reads byte-by-byte via slice indexing — no alignment assumption.
    let song_id = u64_le(data, 20)?;
    let unk028 = i32_le(data, 28)?;
    let rating = u32_le(data, 32)?;
    let unk036 = i32_le(data, 36)?;
    let orig_date = u32_le(data, 40)?;
    let digitized_date = u32_le(data, 44)?;
    let artwork_size = u32_le(data, 48)?;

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
        let child_total = u32_le(child, 8)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        if let Some(thumb) = artwork.thumbnail.as_mut() {
            parse_photo_mhod(&child[..child_total], thumb)?;
        }
        cur += child_total;
        remaining -= 1;
    }

    state.photos.push(Arc::new(artwork));
    Ok(())
}

/// Parse one mhba record (a photo album).  Mirrors `parse_mhba()`.
fn parse_mhba(data: &[u8], state: &mut ParseState) -> Result<()> {
    check_magic(data, b"mhba")?;
    let header_len = u32_le(data, 4)? as usize;
    let total_len = u32_le(data, 8)? as usize;
    let num_mhods = i32_le(data, 12)?;
    let num_mhias = i32_le(data, 16)?;
    let album_id = i32_le(data, 20)?;
    let unk024 = i32_le(data, 24)?;
    let unk028 = i16_le(data, 28)?;
    let album_type = u8_at(data, 30)?;
    let playmusic = u8_at(data, 31)? != 0;
    let repeat = u8_at(data, 32)? != 0;
    let random = u8_at(data, 33)? != 0;
    let show_titles = u8_at(data, 34)? != 0;
    let transition_direction = u8_at(data, 35)?;
    let slide_duration = i32_le(data, 36)?;
    let transition_duration = i32_le(data, 40)?;
    let unk044 = i32_le(data, 44)?;
    let unk048 = i32_le(data, 48)?;
    let song_id = i64_le(data, 52)?;
    let prev_album_id = i32_le(data, 60)?;

    let mut name = String::new();

    // Parse mhod children to find the album name (type 1).
    let mut cur = header_len;
    let mut mhod_rem = num_mhods;
    while mhod_rem > 0 && cur < total_len {
        let child = match data.get(cur..total_len) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = u32_le(child, 8)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        if let Ok(Some((1, n))) = parse_mhod_string(&child[..child_total]) {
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
        let child_total = u32_le(child, 8)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        if let Ok(id) = parse_mhia(&child[..child_total]) {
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
fn parse_mhl<F>(data: &[u8], total_extent: usize, mut parse_child: F) -> Result<()>
where
    F: FnMut(&[u8]) -> Result<()>,
{
    let header_len = u32_le(data, 4)? as usize;
    let num_children = i32_le(data, 8)?;
    let mut cur = header_len;
    let mut remaining = num_children;
    while remaining > 0 && cur < total_extent {
        let child = match data.get(cur..total_extent) {
            Some(s) if s.len() >= 12 => s,
            _ => break,
        };
        let child_total = u32_le(child, 8)? as usize;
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
fn parse_mhsd(data: &[u8], state: &mut ParseState) -> Result<()> {
    check_magic(data, b"mhsd")?;
    let header_len = u32_le(data, 4)? as usize;
    let total_len = u32_le(data, 8)? as usize;
    let index = i16_le(data, 12)?;

    if total_len > data.len() {
        return Err(adb_err("mhsd total_len exceeds buffer"));
    }
    let child = data.get(header_len..total_len).unwrap_or_default();
    if child.is_empty() {
        return Ok(());
    }

    match index {
        1 => {
            check_magic(child, b"mhli")?;
            parse_mhl(child, child.len(), |c| parse_mhii(c, state))?;
        }
        2 => {
            check_magic(child, b"mhla")?;
            parse_mhl(child, child.len(), |c| parse_mhba(c, state))?;
        }
        3 => {
            check_magic(child, b"mhlf")?;
            parse_mhl(child, child.len(), |c| parse_mhif(c, state))?;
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
    check_magic(data, b"mhfd")?;
    let header_len = u32_le(data, 4)? as usize;
    let total_len = u32_le(data, 8)? as usize;
    let num_children = i32_le(data, 20)?;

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
        let child_total = u32_le(child, 8)? as usize;
        if child_total == 0 || cur + child_total > total_len {
            break;
        }
        parse_mhsd(&child[..child_total], &mut state)?;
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
fn write_mhii(photo: &Artwork) -> Vec<u8> {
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
    out[20..28].copy_from_slice(&(photo.id as u64 + 2).to_le_bytes());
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
    let body: Vec<u8> = photos.iter().flat_map(|p| write_mhii(p)).collect();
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
/// this function writes them as-is.  Mirrors `ipod_write_photo_db()` without
/// the `.ithmb` writing step (pixel data is out of scope).
pub fn serialize_photo_db(db: &PhotoDb) -> Result<Vec<u8>> {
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

// ─── tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::artwork::{Artwork, IpodThumbItem, Thumb};
    use crate::photodb::{PhotoAlbum, PhotoDb};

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
