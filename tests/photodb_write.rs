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

use std::sync::Arc;

use rpodlib::{Artwork, IpodThumbItem, PhotoDb, Thumb};

/// True when the filesystem under `root` treats names that differ only in
/// case as identical (e.g. APFS default on macOS). Case-collision fixtures
/// cannot be created there, so tests relying on them must not run.
fn filesystem_is_case_insensitive(root: &std::path::Path) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static PROBE: AtomicU64 = AtomicU64::new(0);
    // Unique per call: tests run in threads sharing one process id.
    let probe = root.join(format!(
        "rpodlib-case-probe-{}-{}",
        std::process::id(),
        PROBE.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&probe).unwrap();
    std::fs::write(probe.join("RpOdLiB"), b"").unwrap();
    let insensitive = probe.join("rpodlib").exists();
    let _ = std::fs::remove_dir_all(&probe);
    insensitive
}

#[test]
fn invalid_photo_identity_fails_before_thumbnail_preparation_and_retries() {
    let root = std::env::temp_dir().join(format!(
        "rpod-photo-identity-preflight-{}",
        std::process::id()
    ));
    let device = root.join("iPod_Control/Device");
    let photos = root.join("Photos");
    std::fs::create_dir_all(&device).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    // The bytes are intentionally not an image: identity errors must be
    // reported before the decoder or thumbnail directory is used.
    db.add_pending_photo(Thumb::new_from_data([1u8]), -1)
        .unwrap();
    let original = db.clone();
    let mut detached = rpodlib::PhotoAlbum::new("detached");
    detached.members.push(Arc::clone(&db.photos[0]));
    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
    queue.set(Some(&info));
    db.photos.push(Arc::clone(&db.photos[0]));
    let error = queue
        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
        .unwrap_err();
    assert!(error.to_string().contains("duplicate photo reference"));
    db.photos.pop();
    db.photo_albums[0]
        .members
        .push(Arc::new(Artwork::default()));
    let error = queue
        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("album references a photo outside the PhotoDB"));
    assert!(queue.is_pending());
    assert!(db.photos[0].pending_photo_timestamp.is_some());
    assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
    assert!(!photos.join("Thumbs").exists());
    assert!(!photos.join("Photo Database").exists());
    assert!(!device.join("SysInfo").exists());
    db.photo_albums[0].members.pop();
    Arc::make_mut(&mut db.photos[0]).thumbnail = Some(Thumb::Ipod {
        items: Vec::new(),
        rotation: 0,
    });
    db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
    detached.members[0] = Arc::clone(&db.photos[0]);
    let status = queue
        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
        .unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(status.sysinfo_error.is_none() && !queue.is_pending());
    assert!(db.photos[0].pending_photo_timestamp.is_none());
    assert!(original.photos[0].pending_photo_timestamp.is_some());
    assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
    db.try_add_album(detached, -1).unwrap();
    db.write_to_mountpoint().unwrap();
    let parsed = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert!(Arc::ptr_eq(
        &parsed.photo_albums[1].members[0],
        &parsed.photos[0]
    ));
    std::fs::remove_file(photos.join("Photo Database")).unwrap();
    std::fs::remove_dir(photos).unwrap();
    std::fs::remove_file(device.join("SysInfo")).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn padded_touch_photo_slots_are_preserved_and_compacted() {
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-padded-manual-{}-{suffix}",
            std::process::id()
        ));
        let thumbs = root.join("Photos/Thumbs");
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfo"), b"ModelNumStr: MA623\n").unwrap();
        let old = thumbs.join("F3004_1.ithmb");
        let mut original = Vec::new();
        for index in 0..3u8 {
            original.extend(vec![b'A' + index; 6160]);
            original.extend(vec![0xf0 + index; 8192 - 6160]);
        }
        std::fs::write(&old, &original).unwrap();
        let mut db = PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.file_formats.push((3004, 6160));
        for offset in [0, 8192, 16384, 16384] {
            let photo = Arc::new(Artwork {
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: ":Thumbs:F3004_1.ithmb".into(),
                        format_id: 3004,
                        offset,
                        size: 6160,
                        width: 56,
                        height: 55,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        db.write_to_mountpoint().unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), original);
        let mut detached = rpodlib::PhotoAlbum::new("padded slots");
        detached
            .members
            .extend([Arc::clone(&db.photos[2]), Arc::clone(&db.photos[3])]);
        let removed = Arc::clone(&db.photos[1]);
        db.remove_photo(None, &removed);
        let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\nTestKey: compacted\n");
        let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
        queue.set(Some(&info));
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_committed && status.sysinfo_error.is_none());
        assert!(!queue.is_pending());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[1]));
        assert!(Arc::ptr_eq(&detached.members[1], &db.photos[2]));
        db.try_add_album(detached, -1).unwrap();
        db.write_to_mountpoint().unwrap();
        assert_eq!(
            rpodlib::FlatSysInfo::read(&root).unwrap().get("TestKey"),
            Some("compacted")
        );
        let loaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        let items: Vec<_> = loaded
            .photos
            .iter()
            .map(|photo| &photo.thumbnail.as_ref().unwrap().ipod_items()[0])
            .collect();
        assert_eq!(
            items.iter().map(|item| item.offset).collect::<Vec<_>>(),
            [0, 8192, 8192]
        );
        let path = thumbs.join(items[0].filename.strip_prefix(":Thumbs:").unwrap());
        let expected = [&original[..8192], &original[16384..24576]].concat();
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        assert!(!old.exists());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn orphan_scan_uses_generation_fallback_formats() {
    let root =
        std::env::temp_dir().join(format!("rpod-photo-fallback-scan-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&thumbs).unwrap();
    std::fs::create_dir_all(&device).unwrap();
    std::fs::write(device.join("SysInfo"), b"ModelNumStr: MA146\n").unwrap();
    let format =
        rpodlib::device::fallback_photo_formats(rpodlib::IpodGeneration::Video1)[0].format_id;
    let orphan = thumbs.join(format!("F{format}_1.ithmb"));
    let unrelated = thumbs.join("unrelated.ithmb");
    std::fs::write(&orphan, b"orphan").unwrap();
    std::fs::write(&unrelated, b"keep").unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    db.write_to_mountpoint().unwrap();
    assert!(!orphan.exists());
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"keep");
    std::fs::remove_file(unrelated).unwrap();
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_file(device.join("SysInfo")).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(thumbs).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn compacts_large_thumbnail_slots_without_changing_live_data() {
    use std::io::{Read, Seek, SeekFrom, Write};
    let root = std::env::temp_dir().join(format!("rpod-photo-large-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    let old = thumbs.join("F10_1.ithmb");
    let slot = 8 * 1024 * 1024u32;
    let mut source = std::fs::File::create(&old).unwrap();
    source.set_len(u64::from(slot) * 3).unwrap();
    source.write_all(b"first").unwrap();
    source.seek(SeekFrom::Start(u64::from(slot) * 2)).unwrap();
    source.write_all(b"third").unwrap();
    drop(source);
    let mut db = PhotoDb::create(Some(root.clone()));
    db.file_formats.push((10, slot));
    for offset in [0, slot * 2] {
        let photo = Arc::new(Artwork {
            thumbnail: Some(Thumb::Ipod {
                items: vec![IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset,
                    size: slot,
                    width: 1,
                    height: 1,
                    ..Default::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(photo);
    }
    db.write_to_mountpoint().unwrap();
    assert!(!old.exists());
    let filename = db.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0]
        .filename
        .strip_prefix(":Thumbs:")
        .unwrap();
    let new = thumbs.join(filename);
    let mut output = std::fs::File::open(&new).unwrap();
    assert_eq!(output.metadata().unwrap().len(), u64::from(slot) * 2);
    let mut marker = [0; 5];
    output.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"first");
    output.seek(SeekFrom::Start(u64::from(slot))).unwrap();
    output.read_exact(&mut marker).unwrap();
    assert_eq!(&marker, b"third");
    drop(output);
    std::fs::remove_file(new).unwrap();
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(thumbs).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn mountpoint_photo_write_assigns_ids_and_preserves_existing_thumbnails() {
    let root = std::env::temp_dir().join(format!("rpod-photo-write-{}", std::process::id()));
    let photos = root.join("Photos");
    let thumbs = photos.join("Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    let thumb_path = thumbs.join("F10_1.ithmb");
    std::fs::write(&thumb_path, [7u8; 32]).unwrap();
    let make = |offset| {
        Arc::new(Artwork {
            id: 7,
            thumbnail: Some(Thumb::Ipod {
                items: vec![IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset,
                    size: 16,
                    width: 4,
                    height: 2,
                    ..IpodThumbItem::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        })
    };
    let mut db = PhotoDb::create(Some(root.clone()));
    db.file_formats.push((10, 16));
    let first = make(0);
    let second = make(16);
    db.photos = vec![Arc::clone(&first), Arc::clone(&second)];
    db.photo_albums[0].members = vec![Arc::clone(&first), Arc::clone(&second)];
    db.create_album("Trips", -1);
    db.photo_albums[1].members = vec![Arc::clone(&second), Arc::clone(&first)];
    db.create_album("Favorites", -1);
    db.photo_albums[2].members.push(Arc::clone(&first));
    db.write_to_mountpoint().unwrap();
    assert_eq!(
        db.photos.iter().map(|photo| photo.id).collect::<Vec<_>>(),
        [64, 65]
    );
    assert_eq!(
        db.photo_albums
            .iter()
            .map(|album| (album.album_id, album.prev_album_id))
            .collect::<Vec<_>>(),
        [(102, 100), (103, 101), (104, 104)]
    );
    assert!(Arc::ptr_eq(&db.photos[1], &db.photo_albums[1].members[0]));
    let loaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        loaded
            .photos
            .iter()
            .map(|photo| photo.id)
            .collect::<Vec<_>>(),
        [64, 65]
    );
    assert!(Arc::ptr_eq(
        &loaded.photos[1],
        &loaded.photo_albums[1].members[0]
    ));
    assert_eq!(std::fs::read(&thumb_path).unwrap(), [7u8; 32]);
    let db_path = photos.join("Photo Database");
    let original = std::fs::read(&db_path).unwrap();
    let mut invalid = db.photos[0].as_ref().clone();
    invalid.thumbnail = Some(Thumb::new_from_data(b"pending"));
    db.photos[0] = Arc::new(invalid);
    assert!(db.write_to_mountpoint().is_err());
    assert_eq!(std::fs::read(&db_path).unwrap(), original);

    let mut invalid_range = loaded.clone();
    let old = Arc::clone(&invalid_range.photos[0]);
    let mut invalid = old.as_ref().clone();
    if let Some(Thumb::Ipod { items, .. }) = &mut invalid.thumbnail {
        items[0].size = 65;
    }
    let invalid = Arc::new(invalid);
    invalid_range.photos[0] = Arc::clone(&invalid);
    for album in &mut invalid_range.photo_albums {
        for member in &mut album.members {
            if Arc::ptr_eq(member, &old) {
                *member = Arc::clone(&invalid);
            }
        }
    }
    assert!(invalid_range.write_to_mountpoint().is_err());
    assert_eq!(std::fs::read(&db_path).unwrap(), original);
    let mut invalid_album = loaded.clone();
    invalid_album.photo_albums[1]
        .members
        .push(Arc::new(Artwork::default()));
    assert!(invalid_album.write_to_mountpoint().is_err());
    assert_eq!(std::fs::read(&db_path).unwrap(), original);
    let mut unknown = original.clone();
    // An MHFD next ID inconsistent with its records fails the lossless preflight.
    unknown[28..32].copy_from_slice(&0u32.to_le_bytes());
    std::fs::write(&db_path, &unknown).unwrap();
    assert!(loaded.clone().write_to_mountpoint().is_err());
    assert_eq!(std::fs::read(&db_path).unwrap(), unknown);
    std::fs::write(&db_path, &original).unwrap();

    let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
    // SAFETY: the C string remains live; the returned handle is unique and freed.
    unsafe {
        let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
        assert!(!handle.is_null());
        assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
        rpodlib::ffi::rpodlib_photodb_free(handle);
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(std::ptr::null_mut()),
            0
        );
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_set_byte_order(std::ptr::null_mut(), 1),
            0
        );
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_add_photo_from_data(
                std::ptr::null_mut(),
                std::ptr::null(),
                0,
                -1,
                0
            ),
            usize::MAX
        );
    }
    assert_eq!(std::fs::read(&thumb_path).unwrap(), [7u8; 32]);
    std::fs::remove_file(db_path).unwrap();
    std::fs::remove_file(thumb_path).unwrap();
    std::fs::remove_dir(thumbs).unwrap();
    std::fs::remove_dir(photos).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn mountpoint_database_discovery_rejects_nonfiles_and_repairs_case() {
    if filesystem_is_case_insensitive(&std::env::temp_dir()) {
        eprintln!("skipping: case-repair fixtures need a case-sensitive filesystem");
        return;
    }
    let root = std::env::temp_dir().join(format!("rpod-photo-discovery-{}", std::process::id()));
    let photos = root.join("Photos");
    std::fs::create_dir_all(&photos).unwrap();
    let name = photos.join("pHoTo dAtAbAsE");
    std::fs::create_dir(&name).unwrap();
    assert!(PhotoDb::parse_from_mountpoint(&root).is_err());
    let mut initial = PhotoDb::create(Some(root.clone()));
    assert!(initial.write_to_mountpoint().is_err());
    assert!(name.is_dir());
    std::fs::remove_dir(&name).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(photos.join("missing-target"), &name).unwrap();
        assert!(PhotoDb::parse_from_mountpoint(&root).is_err());
        assert!(initial.write_to_mountpoint().is_err());
        assert!(!photos.join("Photo Database").exists());
        assert!(std::fs::symlink_metadata(&name)
            .unwrap()
            .file_type()
            .is_symlink());
        std::fs::remove_file(&name).unwrap();
    }
    let db = PhotoDb::create(None::<&str>);
    std::fs::write(&name, rpodlib::artworkdb::serialize_photo_db(&db).unwrap()).unwrap();
    let mut loaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(loaded.photo_albums[0].name, "Photo Library");
    loaded.photo_albums[0].name = "Renamed".into();
    loaded.write_to_mountpoint().unwrap();
    assert_eq!(
        PhotoDb::parse_from_mountpoint(&root).unwrap().photo_albums[0].name,
        "Renamed"
    );
    assert_eq!(std::fs::read_dir(&photos).unwrap().count(), 1);
    #[cfg(unix)]
    {
        let conflict = photos.join("Photo Database");
        let original = std::fs::read(&name).unwrap();
        std::fs::write(&conflict, &original).unwrap();
        let error = loaded
            .write_to_mountpoint_with_status()
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous Photo Database names"));
        assert!(PhotoDb::parse_from_mountpoint(&root).is_err());
        assert_eq!(std::fs::read(&name).unwrap(), original);
        assert_eq!(std::fs::read(&conflict).unwrap(), original);
        std::fs::remove_file(conflict).unwrap();
        assert!(matches!(
            loaded.write_to_mountpoint_with_status().unwrap(),
            rpodlib::PhotoDbWriteStatus::Complete
        ));
    }
    std::fs::remove_file(name).unwrap();
    std::fs::remove_dir(photos).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn empty_photo_database_can_create_photos_directory() {
    let root = std::env::temp_dir().join(format!("rpod-empty-photo-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    assert!(matches!(
        db.write_to_mountpoint_with_status().unwrap(),
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    let loaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert!(loaded.photos.is_empty());
    assert_eq!(loaded.photo_albums[0].name, "Photo Library");
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn big_endian_photo_database_round_trips_records_and_utf8_paths() {
    let root = std::env::temp_dir().join(format!("rpod-be-photo-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    std::fs::write(thumbs.join("Fété📷.ithmb"), [4u8; 16]).unwrap();
    std::fs::write(thumbs.join("F📷.ithmb"), [5u8; 8]).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    db.byte_order = rpodlib::ByteOrder::Big;
    db.file_formats.extend([(10, 16), (11, 8)]);
    let photo = Arc::new(Artwork {
        thumbnail: Some(Thumb::Ipod {
            items: vec![
                IpodThumbItem {
                    filename: ":Thumbs:Fété📷.ithmb".into(),
                    big_endian_filename_tag: rpodlib::BigEndianStringTag::Utf16,
                    format_id: 10,
                    size: 16,
                    width: 4,
                    height: 2,
                    ..Default::default()
                },
                IpodThumbItem {
                    filename: ":Thumbs:F📷.ithmb".into(),
                    format_id: 11,
                    size: 8,
                    width: 2,
                    height: 2,
                    ..Default::default()
                },
            ],
            rotation: 0,
        }),
        ..Default::default()
    });
    db.photos.push(Arc::clone(&photo));
    db.photo_albums[0].members.push(photo);
    db.photo_albums[0].name = "Été".into();
    let mut selection = rpodlib::PhotoAlbum::new("Sélection 📷");
    selection.big_endian_name_tag = rpodlib::BigEndianStringTag::Utf16;
    selection.members.push(Arc::clone(&db.photos[0]));
    let selection = db.try_add_album(selection, -1).unwrap();
    db.write_to_mountpoint().unwrap();
    let path = root.join("Photos/Photo Database");
    let mut bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"dfhm");
    assert_eq!(u32::from_be_bytes(bytes[4..8].try_into().unwrap()), 0x84);
    let filename_records = |bytes: &[u8]| {
        bytes
            .windows(4)
            .enumerate()
            .filter_map(|(i, tag)| {
                (tag == b"dohm" && bytes.get(i + 12..i + 14) == Some(&[0, 3])).then_some(i)
            })
            .collect::<Vec<_>>()
    };
    let records = filename_records(&bytes);
    assert_eq!(records.len(), 2);
    assert_eq!(bytes[records[0] + 28], 2);
    assert_eq!(bytes[records[1] + 28], 1);
    let offset = records[0];
    let length = u32::from_be_bytes(bytes[offset + 24..offset + 28].try_into().unwrap()) as usize;
    let filename: Vec<_> = ":Thumbs:Fété📷.ithmb"
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    assert_eq!(&bytes[offset + 36..offset + 36 + length], filename);
    let album_name = bytes
        .windows(4)
        .enumerate()
        .find(|(i, tag)| *tag == b"dohm" && bytes.get(i + 12..i + 14) == Some(&[0, 1]))
        .unwrap()
        .0;
    assert_eq!(bytes[album_name + 28], 0);
    bytes[album_name + 28] = 1;
    bytes[records[1] + 28] = 0;
    std::fs::write(&path, &bytes).unwrap();
    let mut loaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(loaded.byte_order, rpodlib::ByteOrder::Big);
    assert_eq!(loaded.photo_albums[0].name, "Été");
    assert_eq!(loaded.photo_albums[selection].name, "Sélection 📷");
    assert!(Arc::ptr_eq(
        &loaded.photos[0],
        &loaded.photo_albums[0].members[0]
    ));
    loaded.write_to_mountpoint().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // An orphaned slot forces the tagged item's path to change during compaction.
    std::fs::write(thumbs.join("Fété📷.ithmb"), [4u8; 32]).unwrap();
    loaded.photo_albums[0].name = "Été 2".into();
    loaded.photo_albums[selection].name = "Sélection 📷 2".into();
    loaded.write_to_mountpoint().unwrap();
    let compacted = std::fs::read(&path).unwrap();
    let tags: Vec<_> = filename_records(&compacted)
        .into_iter()
        .map(|offset| compacted[offset + 28])
        .collect();
    assert_eq!(tags, [2, 0]);
    let reloaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(reloaded.photo_albums[0].name, "Été 2");
    assert_eq!(
        reloaded.photo_albums[0].big_endian_name_tag,
        rpodlib::BigEndianStringTag::Utf8
    );
    let album = &reloaded.photo_albums[selection];
    assert_eq!(album.name, "Sélection 📷 2");
    assert_eq!(
        album.big_endian_name_tag,
        rpodlib::BigEndianStringTag::Utf16
    );
    assert!(Arc::ptr_eq(&album.members[0], &reloaded.photos[0]));
    let items = reloaded.photos[0].thumbnail.as_ref().unwrap().ipod_items();
    assert_eq!(items[0].filename, ":Thumbs:F10_1.ithmb");
    assert_eq!(items[1].filename, ":Thumbs:F📷.ithmb");
    assert!(!thumbs.join("Fété📷.ithmb").exists());
    assert_eq!(
        std::fs::read(thumbs.join("F10_1.ithmb")).unwrap(),
        [4u8; 16]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn little_endian_mountpoint_preserves_mixed_name_encodings() {
    use rpodlib::PhotoDbStringTag;
    use std::fs;

    let root = std::env::temp_dir().join(format!("rpod-le-encodings-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    fs::create_dir_all(&thumbs).unwrap();
    let source = thumbs.join("Fété.ithmb");
    fs::write(&source, [4; 16]).unwrap();
    fs::write(thumbs.join("F📷.ithmb"), [5; 16]).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    db.file_formats.extend([(10, 16), (11, 16)]);
    let photo = Arc::new(Artwork {
        thumbnail: Some(Thumb::Ipod {
            items: vec![
                IpodThumbItem {
                    filename: ":Thumbs:Fété.ithmb".into(),
                    format_id: 10,
                    size: 16,
                    width: 4,
                    height: 2,
                    little_endian_filename_tag: Some(PhotoDbStringTag::LegacyUtf8),
                    ..Default::default()
                },
                IpodThumbItem {
                    filename: ":Thumbs:F📷.ithmb".into(),
                    format_id: 11,
                    size: 16,
                    width: 4,
                    height: 2,
                    ..Default::default()
                },
            ],
            rotation: 0,
        }),
        ..Default::default()
    });
    db.photos.push(Arc::clone(&photo));
    db.photo_albums[0].members.push(Arc::clone(&photo));
    let mut album = rpodlib::PhotoAlbum::new("Sélection 📷");
    album.little_endian_name_tag = PhotoDbStringTag::Utf16;
    album.members.push(photo);
    db.try_add_album(album, -1).unwrap();
    db.write_to_mountpoint().unwrap();

    let records = |data: &[u8], kind: u8| {
        data.windows(4)
            .enumerate()
            .filter_map(|(i, tag)| {
                (tag == b"mhod" && data.get(i + 12..i + 14) == Some(&[kind, 0])).then_some(i)
            })
            .collect::<Vec<_>>()
    };
    let path = root.join("Photos/Photo Database");
    let mut bytes = fs::read(&path).unwrap();
    let names = records(&bytes, 1);
    assert_eq!(
        names
            .iter()
            .map(|offset| bytes[offset + 28])
            .collect::<Vec<_>>(),
        [1, 2]
    );
    // Load the other UTF-8 tag from disk instead of setting it on the Rust model.
    bytes[names[0] + 28] = 0;
    fs::write(&path, &bytes).unwrap();

    let mut loaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    loaded.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);

    // Compaction changes one filename while an album rename changes a UTF-16LE payload.
    fs::write(&source, [4; 32]).unwrap();
    loaded.photo_albums[1].name = "Sélection 📷 2".into();
    loaded.write_to_mountpoint().unwrap();
    let edited = fs::read(&path).unwrap();
    for kind in [1, 3] {
        let tags: Vec<_> = records(&edited, kind)
            .into_iter()
            .map(|offset| edited[offset + 28])
            .collect();
        assert_eq!(tags, [0, 2]);
    }
    let reloaded = PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(reloaded.photo_albums[1].name, "Sélection 📷 2");
    let items = reloaded.photos[0].thumbnail.as_ref().unwrap().ipod_items();
    assert_eq!(items[0].filename, ":Thumbs:F10_1.ithmb");
    assert_eq!(items[1].filename, ":Thumbs:F📷.ithmb");
    assert!(!source.exists());

    // The shared ArtworkDB writer keeps its UTF-16LE filename format.
    let artwork = rpodlib::artworkdb::serialize_artwork_db(
        std::slice::from_ref(reloaded.photos[0].as_ref()),
        &[],
    )
    .unwrap();
    let artwork_tags: Vec<_> = records(&artwork, 3)
        .into_iter()
        .map(|offset| artwork[offset + 28])
        .collect();
    assert_eq!(artwork_tags, [2, 2]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn new_photo_database_detects_device_byte_order() {
    let root = std::env::temp_dir().join(format!("rpod-photo-order-{}", std::process::id()));
    let itunes = root.join("iPod_Control/iTunes");
    std::fs::create_dir_all(&itunes).unwrap();
    std::fs::write(itunes.join("iTunesDB"), b"dbhm").unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    assert_eq!(db.byte_order, rpodlib::ByteOrder::Big);
    db.write_to_mountpoint().unwrap();
    assert_eq!(
        &std::fs::read(root.join("Photos/Photo Database")).unwrap()[..4],
        b"dfhm"
    );
    std::fs::write(itunes.join("iTunesDB"), b"mhbd").unwrap();
    assert_eq!(
        PhotoDb::create(Some(root.clone())).byte_order,
        rpodlib::ByteOrder::Little
    );
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_file(itunes.join("iTunesDB")).unwrap();
    std::fs::remove_dir(&itunes).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn pending_photo_uses_device_preferences_timezone() {
    use std::time::{SystemTime, UNIX_EPOCH};
    if filesystem_is_case_insensitive(&std::env::temp_dir()) {
        eprintln!("skipping: case-repair fixtures need a case-sensitive filesystem");
        return;
    }
    let root = std::env::temp_dir().join(format!("rpod-photo-timezone-{}", std::process::id()));
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&device).unwrap();
    let mut preferences = vec![0u8; 2924];
    preferences[0xb22..0xb24].copy_from_slice(&540i16.to_le_bytes());
    std::fs::write(device.join("Preferences"), preferences).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    #[cfg(unix)]
    {
        let conflict = device.join("preferences");
        let mut other = vec![0u8; 2924];
        other[0xb22..0xb24].copy_from_slice(&600i16.to_le_bytes());
        std::fs::write(&conflict, other).unwrap();
        let error = db
            .add_pending_photo(Thumb::new_from_data([1u8]), -1)
            .unwrap_err();
        assert!(error.to_string().contains("ambiguous Preferences names"));
        assert!(db.photos.is_empty() && db.photo_albums[0].members.is_empty());
        std::fs::remove_file(conflict).unwrap();
    }
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    db.add_pending_photo(Thumb::new_from_data([1u8]), -1)
        .unwrap();
    let after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mac_time = db.photos[0].creation_date;
    assert!((before + 2_082_844_800 + 3600..=after + 2_082_844_800 + 3600).contains(&mac_time));
    std::fs::remove_file(device.join("Preferences")).unwrap();
    std::fs::remove_dir(&device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn case_repaired_thumbnail_write_preserves_the_referenced_file() {
    if filesystem_is_case_insensitive(&std::env::temp_dir()) {
        eprintln!("skipping: case-repair fixtures need a case-sensitive filesystem");
        return;
    }
    let root = std::env::temp_dir().join(format!("rpod-photo-case-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    let path = thumbs.join("f10_1.ithmb");
    std::fs::write(&path, b"slot").unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    db.file_formats.push((10, 4));
    let photo = Arc::new(Artwork {
        thumbnail: Some(Thumb::Ipod {
            items: vec![IpodThumbItem {
                filename: ":Thumbs:F10_1.ithmb".into(),
                format_id: 10,
                offset: 0,
                size: 4,
                width: 2,
                height: 1,
                ..Default::default()
            }],
            rotation: 0,
        }),
        ..Default::default()
    });
    db.photos.push(Arc::clone(&photo));
    db.photo_albums[0].members.push(photo);
    db.write_to_mountpoint().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"slot");
    let database = root.join("Photos/Photo Database");
    #[cfg(unix)]
    {
        let original = std::fs::read(&database).unwrap();
        let conflicting = thumbs.join("F10_1.ithmb");
        std::fs::write(&conflicting, b"other").unwrap();
        assert!(db
            .write_to_mountpoint_with_status()
            .unwrap_err()
            .to_string()
            .contains("ambiguous photo thumbnail name"));
        assert_eq!(std::fs::read(&database).unwrap(), original);
        assert_eq!(std::fs::read(&path).unwrap(), b"slot");
        assert_eq!(std::fs::read(&conflicting).unwrap(), b"other");
        std::fs::remove_file(conflicting).unwrap();
        assert!(matches!(
            db.write_to_mountpoint_with_status().unwrap(),
            rpodlib::PhotoDbWriteStatus::Complete
        ));
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(database).unwrap();
    std::fs::remove_dir(thumbs).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn changed_sysinfo_drives_photo_formats_and_is_written_after_commit() {
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-sysinfo-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        let sysinfo_path = device.join("sYsInFo");
        std::fs::write(&sysinfo_path, b"ModelNumStr: MA146\nCustom: retained\n").unwrap();
        let mut info = rpodlib::FlatSysInfo::read(&root).unwrap();
        info.set("ModelNumStr", Some("MA623"));
        let mut db = PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        let photo = Arc::new(Artwork {
            thumbnail: Some(Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(Arc::clone(&photo));
        let mut detached = rpodlib::PhotoAlbum::new("detached");
        detached.members.push(photo);
        let status = db
            .write_to_mountpoint_with_sysinfo_and_detached_albums_and_status(
                &info,
                std::slice::from_mut(&mut detached),
            )
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        let installed = rpodlib::FlatSysInfo::read(&root).unwrap();
        assert_eq!(installed.get("ModelNumStr"), Some("MA623"));
        assert_eq!(installed.get("Custom"), Some("retained"));
        let expected = rpodlib::device::fallback_photo_formats(rpodlib::IpodGeneration::Touch1);
        assert_eq!(
            db.file_formats
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            expected
                .iter()
                .map(|format| format.format_id)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            PhotoDb::parse_from_mountpoint(&root).unwrap().byte_order,
            order
        );
        assert_eq!(std::fs::read_dir(&device).unwrap().count(), 1);
        std::fs::remove_file(sysinfo_path).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn sysinfo_failure_is_reported_after_database_commit() {
    let root =
        std::env::temp_dir().join(format!("rpod-photo-sysinfo-missing-{}", std::process::id()));
    std::fs::create_dir_all(root.join("Photos")).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    db.photo_albums[0].name = "Committed".into();
    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    let status = db
        .write_to_mountpoint_with_sysinfo_and_status(&info)
        .unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(status
        .sysinfo_error
        .unwrap()
        .to_string()
        .contains("device directory"));
    assert_eq!(
        PhotoDb::parse_from_mountpoint(&root).unwrap().photo_albums[0].name,
        "Committed"
    );
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn failed_database_write_does_not_change_sysinfo() {
    let root = std::env::temp_dir().join(format!(
        "rpod-photo-sysinfo-precommit-{}",
        std::process::id()
    ));
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&device).unwrap();
    std::fs::create_dir_all(root.join("Photos")).unwrap();
    let sysinfo = device.join("SysInfo");
    std::fs::write(&sysinfo, b"ModelNumStr: MA146\n").unwrap();
    std::fs::write(root.join("Photos/Photo Database"), b"corrupt").unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    assert!(db
        .write_to_mountpoint_with_sysinfo_and_status(&info)
        .is_err());
    assert_eq!(std::fs::read(&sysinfo).unwrap(), b"ModelNumStr: MA146\n");
    std::fs::remove_file(sysinfo).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn changed_sysinfo_rejects_nonfiles_and_preserves_retry() {
    if filesystem_is_case_insensitive(&std::env::temp_dir()) {
        eprintln!("skipping: case-repair fixtures need a case-sensitive filesystem");
        return;
    }
    let root =
        std::env::temp_dir().join(format!("rpod-photo-sysinfo-nonfile-{}", std::process::id()));
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&device).unwrap();
    let path = device.join("SysInfo");
    std::fs::create_dir(&path).unwrap();
    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    let mut db = PhotoDb::create(Some(root.clone()));
    let status = db
        .write_to_mountpoint_with_sysinfo_and_status(&info)
        .unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(status
        .sysinfo_error
        .unwrap()
        .to_string()
        .contains("regular file"));
    assert!(path.is_dir());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, b"ModelNumStr: MA146\n").unwrap();
    #[cfg(unix)]
    {
        let conflict = device.join("sYsInFo");
        std::fs::write(&conflict, b"other").unwrap();
        let status = db
            .write_to_mountpoint_with_sysinfo_and_status(&info)
            .unwrap();
        assert!(status
            .sysinfo_error
            .unwrap()
            .to_string()
            .contains("ambiguous SysInfo names"));
        assert_eq!(std::fs::read(&path).unwrap(), b"ModelNumStr: MA146\n");
        assert_eq!(std::fs::read(&conflict).unwrap(), b"other");
        std::fs::remove_file(conflict).unwrap();
    }
    let status = db
        .write_to_mountpoint_with_sysinfo_and_status(&info)
        .unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(status.sysinfo_error.is_none());
    assert_eq!(
        rpodlib::FlatSysInfo::read(&root)
            .unwrap()
            .get("ModelNumStr"),
        Some("MA623")
    );
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn retained_photodb_stage_blocks_retry_but_allows_reading_existing_database() {
    if filesystem_is_case_insensitive(&std::env::temp_dir()) {
        eprintln!("skipping: case-repair fixtures need a case-sensitive filesystem");
        return;
    }
    let root =
        std::env::temp_dir().join(format!("rpod-photo-pending-stage-{}", std::process::id()));
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&device).unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    db.write_to_mountpoint().unwrap();
    let database = root.join("Photos/Photo Database");
    let before = std::fs::read(&database).unwrap();
    let stage = root.join("Photos/.RPODLIB-PHOTO-interrupted");
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("recovery.txt"), b"inspect first").unwrap();
    let extra_stage = root.join("Photos/.rpodlib-photo-extra");
    std::fs::write(&extra_stage, b"other retained entry").unwrap();
    let sysinfo_stage = device.join(".rpodlib-sysinfo-interrupted");
    std::fs::create_dir(&sysinfo_stage).unwrap();
    std::fs::write(sysinfo_stage.join("recovery.txt"), b"device recovery").unwrap();
    let entries = db.pending_recovery_entries().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].kind, rpodlib::PhotoDbRecoveryKind::PhotoDatabase);
    assert_eq!(entries[1].kind, rpodlib::PhotoDbRecoveryKind::PhotoDatabase);
    assert!(entries[0].path <= entries[1].path);
    assert!(entries[..2]
        .iter()
        .any(|entry| entry.path.file_name() == stage.file_name()));
    assert!(entries[..2]
        .iter()
        .any(|entry| entry.path.file_name() == extra_stage.file_name()));
    assert_eq!(entries[2].kind, rpodlib::PhotoDbRecoveryKind::SysInfo);
    assert_eq!(entries[2].path.file_name(), sysinfo_stage.file_name());
    assert_eq!(
        entries[2].file_type,
        rpodlib::PhotoDbRecoveryFileType::Directory
    );
    assert_eq!(
        entries[..2]
            .iter()
            .find(|entry| entry.path.file_name() == stage.file_name())
            .unwrap()
            .file_type,
        rpodlib::PhotoDbRecoveryFileType::Directory
    );
    assert_eq!(
        entries[..2]
            .iter()
            .find(|entry| entry.path.file_name() == extra_stage.file_name())
            .unwrap()
            .file_type,
        rpodlib::PhotoDbRecoveryFileType::RegularFile
    );
    let photo_entry = entries[..2]
        .iter()
        .find(|entry| entry.path.file_name() == stage.file_name())
        .unwrap();
    let file_entry = entries[..2]
        .iter()
        .find(|entry| entry.path.file_name() == extra_stage.file_name())
        .unwrap();
    assert_eq!(photo_entry.read_note().unwrap().unwrap(), b"inspect first");
    assert_eq!(entries[2].read_note().unwrap().unwrap(), b"device recovery");
    assert!(file_entry.read_note().is_err());
    let note_path = stage.join("recovery.txt");
    let uppercase_note = stage.join("RECOVERY.TXT");
    std::fs::remove_file(&note_path).unwrap();
    std::fs::write(&uppercase_note, b"case-repaired").unwrap();
    assert_eq!(photo_entry.read_note().unwrap().unwrap(), b"case-repaired");
    #[cfg(unix)]
    {
        std::fs::write(&note_path, b"different").unwrap();
        assert!(photo_entry
            .read_note()
            .unwrap_err()
            .to_string()
            .contains("ambiguous recovery.txt names"));
        std::fs::remove_file(&note_path).unwrap();
    }
    std::fs::remove_file(&uppercase_note).unwrap();
    std::fs::write(&note_path, b"\0\xffbinary").unwrap();
    assert_eq!(photo_entry.read_note().unwrap().unwrap(), b"\0\xffbinary");
    std::fs::write(&note_path, b"").unwrap();
    assert_eq!(photo_entry.read_note().unwrap().unwrap(), b"");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&note_path)
        .unwrap();
    file.set_len((rpodlib::PHOTO_DB_RECOVERY_NOTE_MAX_BYTES + 1) as u64)
        .unwrap();
    drop(file);
    assert!(photo_entry
        .read_note()
        .unwrap_err()
        .to_string()
        .contains("size limit"));
    std::fs::remove_file(&note_path).unwrap();
    assert!(photo_entry.read_note().unwrap().is_none());
    std::fs::create_dir(&note_path).unwrap();
    assert!(photo_entry.read_note().is_err());
    std::fs::remove_dir(&note_path).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("missing-note"), &note_path).unwrap();
        assert!(photo_entry.read_note().is_err());
        std::fs::remove_file(&note_path).unwrap();
    }
    std::fs::write(&note_path, b"inspect first").unwrap();
    #[cfg(unix)]
    {
        let link = root.join("Photos/.rpodlib-photo-link");
        std::os::unix::fs::symlink(root.join("missing-target"), &link).unwrap();
        let snapshot = db.pending_recovery_entries().unwrap();
        assert_eq!(
            snapshot
                .iter()
                .find(|entry| entry.path.file_name() == link.file_name())
                .unwrap()
                .file_type,
            rpodlib::PhotoDbRecoveryFileType::Symlink
        );
        assert!(!root.join("missing-target").exists());
        std::fs::remove_file(link).unwrap();
    }
    assert_eq!(
        std::fs::read(sysinfo_stage.join("recovery.txt")).unwrap(),
        b"device recovery"
    );
    std::fs::remove_file(sysinfo_stage.join("recovery.txt")).unwrap();
    assert!(entries[2].read_note().unwrap().is_none());
    std::fs::remove_dir(&sysinfo_stage).unwrap();
    assert!(entries[2].read_note().is_err());
    assert_eq!(entries[2].path.file_name(), sysinfo_stage.file_name());
    assert_eq!(
        entries[2].file_type,
        rpodlib::PhotoDbRecoveryFileType::Directory
    );
    assert_eq!(db.pending_recovery_entries().unwrap().len(), 2);
    assert_eq!(
        std::fs::read(&extra_stage).unwrap(),
        b"other retained entry"
    );
    std::fs::remove_file(extra_stage).unwrap();
    assert_eq!(
        PhotoDb::parse_from_mountpoint(&root)
            .unwrap()
            .photo_albums
            .len(),
        1
    );
    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
    queue.set(Some(&info));
    let error = queue
        .write_to_mountpoint(&mut db, &mut [])
        .unwrap_err()
        .to_string();
    assert!(error.contains("pending recovery entry"));
    assert!(error.contains(stage.file_name().unwrap().to_str().unwrap()));
    assert!(queue.is_pending());
    assert_eq!(std::fs::read(&database).unwrap(), before);
    assert_eq!(
        std::fs::read(stage.join("recovery.txt")).unwrap(),
        b"inspect first"
    );
    assert!(!device.join("SysInfo").exists());
    std::fs::remove_file(stage.join("recovery.txt")).unwrap();
    std::fs::remove_dir(stage).unwrap();
    assert!(db.pending_recovery_entries().unwrap().is_empty());
    let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(status.sysinfo_error.is_none() && !queue.is_pending());
    assert_eq!(
        rpodlib::FlatSysInfo::read(&root)
            .unwrap()
            .get("ModelNumStr"),
        Some("MA623")
    );
    std::fs::remove_file(database).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_file(device.join("SysInfo")).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn recovery_inventory_rejects_invalid_parents() {
    assert!(PhotoDb::new().pending_recovery_entries().is_err());
    let root = std::env::temp_dir().join(format!(
        "rpod-photo-recovery-parents-{}",
        std::process::id()
    ));
    std::fs::create_dir(&root).unwrap();
    let db = PhotoDb::create(Some(root.clone()));
    assert!(db.pending_recovery_entries().unwrap().is_empty());
    let photos = root.join("Photos");
    std::fs::write(&photos, b"not a directory").unwrap();
    assert!(db
        .pending_recovery_entries()
        .unwrap_err()
        .to_string()
        .contains("recovery parent"));
    std::fs::remove_file(&photos).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("missing-target"), &photos).unwrap();
        assert!(db.pending_recovery_entries().is_err());
        std::fs::remove_file(&photos).unwrap();
    }
    let control = root.join("iPod_Control");
    std::fs::write(&control, b"not a directory").unwrap();
    assert!(db.pending_recovery_entries().is_err());
    std::fs::remove_file(&control).unwrap();
    std::fs::create_dir(&control).unwrap();
    let device = control.join("Device");
    std::fs::write(&device, b"not a directory").unwrap();
    assert!(db
        .pending_recovery_entries()
        .unwrap_err()
        .to_string()
        .contains("recovery parent"));
    std::fs::remove_file(device).unwrap();
    std::fs::remove_dir(control).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[cfg(unix)]
#[test]
fn colliding_recovery_parents_block_writes_without_losing_queue() {
    let root = std::env::temp_dir().join(format!(
        "rpod-photo-parent-collision-{}",
        std::process::id()
    ));
    let photos = root.join("Photos");
    let other_photos = root.join("photos");
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&photos).unwrap();
    if let Err(error) = std::fs::create_dir(&other_photos) {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            std::fs::remove_dir(&photos).unwrap();
            std::fs::remove_dir(&root).unwrap();
            return;
        }
        panic!("could not create case-collision fixture: {error}");
    }
    std::fs::create_dir_all(&device).unwrap();
    let stage = other_photos.join(".rpodlib-photo-held");
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("recovery.txt"), b"held").unwrap();
    let mut db = PhotoDb::create(Some(root.clone()));
    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
    queue.set(Some(&info));
    assert!(db
        .pending_recovery_entries()
        .unwrap_err()
        .to_string()
        .contains("ambiguous Photos names"));
    assert!(queue
        .write_to_mountpoint(&mut db, &mut [])
        .unwrap_err()
        .to_string()
        .contains("ambiguous Photos names"));
    assert!(queue.is_pending());
    assert!(!photos.join("Photo Database").exists());
    assert_eq!(std::fs::read(stage.join("recovery.txt")).unwrap(), b"held");
    std::fs::remove_file(stage.join("recovery.txt")).unwrap();
    std::fs::remove_dir(stage).unwrap();
    std::fs::remove_dir(other_photos).unwrap();
    let other_device = root.join("iPod_Control/device");
    std::fs::create_dir(&other_device).unwrap();
    let device_stage = other_device.join(".rpodlib-sysinfo-held");
    std::fs::create_dir(&device_stage).unwrap();
    std::fs::write(device_stage.join("recovery.txt"), b"device held").unwrap();
    assert!(db
        .pending_recovery_entries()
        .unwrap_err()
        .to_string()
        .contains("ambiguous Device names"));
    assert!(queue
        .write_to_mountpoint(&mut db, &mut [])
        .unwrap_err()
        .to_string()
        .contains("ambiguous Device names"));
    assert!(queue.is_pending());
    assert!(!photos.join("Photo Database").exists());
    assert_eq!(
        std::fs::read(device_stage.join("recovery.txt")).unwrap(),
        b"device held"
    );
    std::fs::remove_file(device_stage.join("recovery.txt")).unwrap();
    std::fs::remove_dir(device_stage).unwrap();
    std::fs::remove_dir(other_device).unwrap();
    let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(status.sysinfo_error.is_none() && !queue.is_pending());
    std::fs::remove_file(device.join("SysInfo")).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_file(photos.join("Photo Database")).unwrap();
    std::fs::remove_dir(photos).unwrap();
    std::fs::remove_dir(root).unwrap();
}
