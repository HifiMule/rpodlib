//! Big-endian PhotoDB serialization, with reversed record tags.

use crate::artwork::{Artwork, IpodThumbItem, Thumb};
use crate::photodb::{PhotoAlbum, PhotoDb};

fn header(tag: &[u8; 4], length: usize) -> Vec<u8> {
    let mut out = vec![0; length];
    out[..4].copy_from_slice(&[tag[3], tag[2], tag[1], tag[0]]);
    put32(&mut out, 4, length as u32);
    out
}
fn put16(out: &mut [u8], offset: usize, value: u16) {
    out[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}
fn put32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}
fn put64(out: &mut [u8], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}
fn string_mhod(kind: u16, text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let padding = (4 - (36 + bytes.len()) % 4) % 4;
    let mut out = header(b"mhod", 36 + bytes.len() + padding);
    put32(&mut out, 4, 24);
    let len = out.len() as u32;
    put32(&mut out, 8, len);
    put16(&mut out, 12, kind);
    out[15] = padding as u8;
    put32(&mut out, 24, bytes.len() as u32);
    // libgpod assigns a byte-swapped 32-bit value to this one-byte field for
    // album names. On little-endian hosts that produces 0, also UTF-8.
    out[28] = if kind == 1 { 0 } else { 1 };
    out[36..36 + bytes.len()].copy_from_slice(bytes);
    out
}
fn thumbnail(item: &IpodThumbItem) -> Vec<u8> {
    let filename = string_mhod(3, &item.filename);
    let mut image = header(b"mhni", 0x4c);
    put32(&mut image, 8, (0x4c + filename.len()) as u32);
    put32(&mut image, 12, 1);
    put32(&mut image, 16, item.format_id as u32);
    put32(&mut image, 20, item.offset);
    put32(&mut image, 24, item.size);
    put16(&mut image, 28, item.vertical_padding as u16);
    put16(&mut image, 30, item.horizontal_padding as u16);
    put16(&mut image, 32, item.height as u16);
    put16(&mut image, 34, item.width as u16);
    image.extend(filename);
    let mut container = header(b"mhod", 24);
    put32(&mut container, 8, (24 + image.len()) as u32);
    put16(&mut container, 12, 2);
    container.extend(image);
    container
}
fn photo(photo: &Artwork) -> Vec<u8> {
    let items = photo
        .thumbnail
        .as_ref()
        .map(Thumb::ipod_items)
        .unwrap_or(&[]);
    let children: Vec<u8> = items.iter().flat_map(thumbnail).collect();
    let mut out = header(b"mhii", 0x98);
    put32(&mut out, 8, (0x98 + children.len()) as u32);
    put32(&mut out, 12, items.len() as u32);
    put32(&mut out, 16, photo.id);
    put64(&mut out, 20, u64::from(photo.id) + 2);
    put32(&mut out, 28, photo.unk028 as u32);
    put32(&mut out, 32, photo.rating);
    put32(&mut out, 36, photo.unk036 as u32);
    put32(&mut out, 40, photo.creation_date as u32);
    put32(&mut out, 44, photo.digitized_date as u32);
    put32(&mut out, 48, photo.artwork_size);
    out.extend(children);
    out
}
fn member(id: u32) -> Vec<u8> {
    let mut out = header(b"mhia", 40);
    put32(&mut out, 8, 40);
    put32(&mut out, 16, id);
    out
}
fn album(album: &PhotoAlbum) -> Vec<u8> {
    let name = string_mhod(1, &album.name);
    let members: Vec<u8> = album
        .members
        .iter()
        .flat_map(|photo| member(photo.id))
        .collect();
    let mut out = header(b"mhba", 0x94);
    put32(&mut out, 8, (0x94 + name.len() + members.len()) as u32);
    put32(&mut out, 12, 1);
    put32(&mut out, 16, album.members.len() as u32);
    put32(&mut out, 20, album.album_id as u32);
    put32(&mut out, 24, album.unk024 as u32);
    put16(&mut out, 28, album.unk028 as u16);
    out[30] = album.album_type;
    out[31] = album.playmusic as u8;
    out[32] = album.repeat as u8;
    out[33] = album.random as u8;
    out[34] = album.show_titles as u8;
    out[35] = album.transition_direction;
    put32(&mut out, 36, album.slide_duration as u32);
    put32(&mut out, 40, album.transition_duration as u32);
    put32(&mut out, 44, album.unk044 as u32);
    put32(&mut out, 48, album.unk048 as u32);
    put64(&mut out, 52, album.song_id as u64);
    put32(&mut out, 60, album.prev_album_id as u32);
    out.extend(name);
    out.extend(members);
    out
}
fn list(tag: &[u8; 4], count: usize, body: Vec<u8>) -> Vec<u8> {
    let mut out = header(tag, 0x5c);
    put32(&mut out, 8, count as u32);
    out.extend(body);
    out
}
fn section(index: u16, body: Vec<u8>) -> Vec<u8> {
    let mut out = header(b"mhsd", 0x60);
    put32(&mut out, 8, (0x60 + body.len()) as u32);
    put16(&mut out, 12, index);
    out.extend(body);
    out
}

pub(crate) fn serialize(db: &PhotoDb) -> Vec<u8> {
    let photos = list(
        b"mhli",
        db.photos.len(),
        db.photos.iter().flat_map(|item| photo(item)).collect(),
    );
    let albums = list(
        b"mhla",
        db.photo_albums.len(),
        db.photo_albums.iter().flat_map(album).collect(),
    );
    let formats = db
        .file_formats
        .iter()
        .flat_map(|&(id, size)| {
            let mut out = header(b"mhif", 0x7c);
            put32(&mut out, 8, 0x7c);
            put32(&mut out, 16, id as u32);
            put32(&mut out, 20, size);
            out
        })
        .collect();
    let formats = list(b"mhlf", db.file_formats.len(), formats);
    let sections = [section(1, photos), section(2, albums), section(3, formats)];
    let mut out = header(b"mhfd", 0x84);
    put32(
        &mut out,
        8,
        (0x84 + sections.iter().map(Vec::len).sum::<usize>()) as u32,
    );
    put32(&mut out, 16, 2);
    put32(&mut out, 20, 3);
    put32(&mut out, 28, (db.max_photo_id().max(0) + 1) as u32);
    out[48] = 2;
    for section in sections {
        out.extend(section);
    }
    out
}
