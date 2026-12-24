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

//! Big-endian PhotoDB serialization, with reversed record tags.

use crate::artwork::{Artwork, IpodThumbItem, Thumb};
use crate::artworkdb::{
    mhba_padding, mhii_padding, mhni_padding, write_mhia, write_mhod_container, write_mhod_string,
    write_photo_db_headers, MHII_FIELDS_LEN, MHNI_FIELDS_LEN,
};
use crate::image::ByteOrder;
use crate::photodb::{PhotoAlbum, PhotoAlbumHeaderLayout, PhotoDb};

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
fn thumbnail(item: &IpodThumbItem) -> Vec<u8> {
    let filename = write_mhod_string(
        3,
        item.big_endian_filename_tag,
        &item.filename,
        ByteOrder::Big,
        &item.filename_tail,
    );
    let padding = mhni_padding(item);
    let header_len = MHNI_FIELDS_LEN + padding.len();
    let mut image = header(b"mhni", header_len);
    put32(
        &mut image,
        8,
        (header_len + filename.len() + item.mhni_tail.len()) as u32,
    );
    put32(&mut image, 12, 1);
    put32(&mut image, 16, item.format_id as u32);
    put32(&mut image, 20, item.offset);
    put32(&mut image, 24, item.size);
    put16(&mut image, 28, item.vertical_padding as u16);
    put16(&mut image, 30, item.horizontal_padding as u16);
    put16(&mut image, 32, item.height as u16);
    put16(&mut image, 34, item.width as u16);
    image[MHNI_FIELDS_LEN..].copy_from_slice(padding);
    image.extend(filename);
    image.extend_from_slice(&item.mhni_tail);
    write_mhod_container(
        image,
        ByteOrder::Big,
        item.mhod_container_header_padding.as_deref(),
        &item.mhod_container_tail,
    )
}
fn photo(photo: &Artwork) -> Vec<u8> {
    let items = photo
        .thumbnail
        .as_ref()
        .map(Thumb::ipod_items)
        .unwrap_or(&[]);
    let children: Vec<u8> = items.iter().flat_map(thumbnail).collect();
    let padding = mhii_padding(photo);
    let header_len = MHII_FIELDS_LEN + padding.len();
    let mut out = header(b"mhii", header_len);
    put32(
        &mut out,
        8,
        (header_len + children.len() + photo.mhii_tail.len()) as u32,
    );
    put32(&mut out, 12, items.len() as u32);
    put32(&mut out, 16, photo.id);
    put64(&mut out, 20, u64::from(photo.id) + 2);
    put32(&mut out, 28, photo.unk028 as u32);
    put32(&mut out, 32, photo.rating);
    put32(&mut out, 36, photo.unk036 as u32);
    put32(&mut out, 40, photo.creation_date as u32);
    put32(&mut out, 44, photo.digitized_date as u32);
    put32(&mut out, 48, photo.artwork_size);
    out[MHII_FIELDS_LEN..].copy_from_slice(padding);
    out.extend(children);
    out.extend_from_slice(&photo.mhii_tail);
    out
}
fn album(album: &PhotoAlbum, layout: PhotoAlbumHeaderLayout) -> Vec<u8> {
    let name = write_mhod_string(
        1,
        album.big_endian_name_tag,
        &album.name,
        ByteOrder::Big,
        &album.name_tail,
    );
    let members: Vec<u8> = album
        .members_with_headers()
        .flat_map(|(photo, header)| write_mhia(photo.id, header, ByteOrder::Big))
        .collect();
    let (alignment, trailing) = mhba_padding(album, layout);
    let header_len = layout.fields_len() + trailing.len();
    let mut out = header(b"mhba", header_len);
    put32(
        &mut out,
        8,
        (header_len + name.len() + members.len() + album.mhba_tail.len()) as u32,
    );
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
    let (song_offset, previous_offset) = layout.offsets();
    out[52..song_offset].copy_from_slice(alignment);
    put64(&mut out, song_offset, album.song_id as u64);
    put32(&mut out, previous_offset, album.prev_album_id as u32);
    out[layout.fields_len()..].copy_from_slice(trailing);
    out.extend(name);
    out.extend(members);
    out.extend_from_slice(&album.mhba_tail);
    out
}
pub(crate) fn serialize(db: &PhotoDb) -> crate::Result<Vec<u8>> {
    let photos = db.photos.iter().flat_map(|item| photo(item)).collect();
    let albums = db
        .photo_albums
        .iter()
        .flat_map(|item| album(item, db.album_header_layout))
        .collect();
    write_photo_db_headers(db, [photos, albums])
}
