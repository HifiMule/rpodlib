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

use rpodlib::{
    build_chapter_blob, music_dir_storage_info, storage_info, ChapterData, IpodDevice, ItunesDb,
    Playlist, Thumb, Track, MEDIA_TYPE_AUDIOBOOK, MEDIA_TYPE_PODCAST,
};
use std::fs;
use std::path::PathBuf;

struct TestMount(PathBuf);

impl TestMount {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rpodlib-ipod-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("iPod_Control/iTunes")).unwrap();
        fs::create_dir_all(path.join("iPod_Control/Artwork")).unwrap();
        fs::create_dir_all(path.join("iPod_Control/Music/F00")).unwrap();
        fs::create_dir_all(path.join("iPod_Control/Device")).unwrap();
        fs::write(path.join("iPod_Control/Device/SysInfo"), "ModelNumStr: MA350\n").unwrap();
        Self(path)
    }

    fn write_db(&self, db: &ItunesDb) {
        fs::write(self.0.join("iPod_Control/iTunes/iTunesDB"), db.serialize().unwrap()).unwrap();
    }
}

impl Drop for TestMount {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 1x1 transparent PNG.
const PNG_1X1: [u8; 67] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
    0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
    0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
    0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
    0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

fn gdk_available() -> bool {
    std::env::var_os("RPODLIB_GDK_PIXBUF_PATH").is_some()
        && std::env::var_os("RPODLIB_GOBJECT_PATH").is_some()
}

#[test]
fn open_device_reads_database_sysinfo_and_storage() {
    let mount = TestMount::new("open");
    let mut db = ItunesDb::new();
    db.mountpoint = Some(mount.0.clone());
    let mut track = Track::default();
    track.dbid = 0xdead_beef;
    track.title = Some("Song".into());
    db.add_track(track, None, false);
    mount.write_db(&db);

    let device = IpodDevice::open(&mount.0).unwrap();
    assert_eq!(device.mountpoint(), mount.0.as_path());
    assert_eq!(device.database().tracks.len(), 1);
    assert_eq!(device.database().tracks[0].dbid, 0xdead_beef);
    assert_eq!(device.music_dirs(), 1);
    assert!(device.storage_info().unwrap().capacity > 0);
    assert!(device.music_dir_storage_info(0).unwrap().capacity > 0);
    assert!(music_dir_storage_info(&mount.0, 3).is_err());
    // Model MA350 is a classic iPod nano 2nd gen-ish; just require a real generation.
    assert_ne!(device.generation(), rpodlib::IpodGeneration::Unknown);
    // No PhotoDB on this fake mount.
    assert!(device.photo_db().unwrap().is_none());
    // No artwork yet: cover lookup returns None, not an error.
    let id = device.database().tracks[0].id;
    assert!(device.track_cover(id, 0, 0).unwrap().is_none());
}

#[test]
fn sync_artwork_installs_fresh_database_then_merges() {
    if !gdk_available() {
        eprintln!("GdkPixbuf not configured; set RPODLIB_GDK_PIXBUF_PATH/RPODLIB_GOBJECT_PATH");
        return;
    }
    let mount = TestMount::new("sync");
    let mut db = ItunesDb::new();
    db.mountpoint = Some(mount.0.clone());
    let mut track = Track::default();
    track.dbid = 1001;
    db.add_track(track, None, false);
    mount.write_db(&db);

    let mut device = IpodDevice::open(&mount.0).unwrap();
    let id = device.database().tracks[0].id;
    device.database_mut().tracks[0].pending_artwork = Some(Thumb::new_from_data(PNG_1X1.to_vec()));

    // Fresh install: no ArtworkDB yet.
    let report = device.sync_artwork().unwrap();
    assert!(!report.database_replaced);
    assert_eq!(report.updates.len(), 1);
    assert_eq!(report.updates[0].track_dbid, 1001);
    let artwork_id = report.updates[0].artwork_id;
    assert!(artwork_id >= 64);
    let artwork_dir = mount.0.join("iPod_Control/Artwork");
    assert!(artwork_dir.join("ArtworkDB").is_file());
    assert!(fs::read_dir(&artwork_dir)
        .unwrap()
        .any(|entry| entry.unwrap().file_name().to_string_lossy().ends_with(".ithmb")));
    let track = &device.database().tracks[0];
    assert_eq!(track.artwork_id, artwork_id);
    assert_eq!(track.mhii_link, artwork_id);
    assert_eq!(track.has_artwork, 1);
    assert!(track.pending_artwork.is_none());

    // Second run with a new pending track merges into the existing ArtworkDB.
    let mut track2 = Track::default();
    track2.dbid = 1002;
    device.database_mut().add_track(track2, None, false);
    let id2 = device.database().tracks[1].id;
    let _ = id2;
    device.database_mut().tracks[1].pending_artwork = Some(Thumb::new_from_data(PNG_1X1.to_vec()));
    let report2 = device.sync_artwork().unwrap();
    assert!(report2.database_replaced);
    assert_eq!(report2.updates.len(), 1);
    assert_eq!(report2.updates[0].track_dbid, 1002);
    assert!(report2.updates[0].artwork_id > artwork_id);

    // Nothing pending: empty report, database untouched.
    let before = fs::read(artwork_dir.join("ArtworkDB")).unwrap();
    let report3 = device.sync_artwork().unwrap();
    assert!(report3.updates.is_empty());
    assert_eq!(fs::read(artwork_dir.join("ArtworkDB")).unwrap(), before);

    // The installed artwork is now readable through the device cover path.
    assert!(device.track_cover(id, 0, 0).unwrap().is_some());
}

#[test]
fn sync_artwork_rejects_duplicate_or_zero_dbid() {
    if !gdk_available() {
        return;
    }
    let mount = TestMount::new("sync-bad");
    let mut db = ItunesDb::new();
    db.mountpoint = Some(mount.0.clone());
    db.add_track(Track::default(), None, false); // dbid 0
    mount.write_db(&db);

    let mut device = IpodDevice::open(&mount.0).unwrap();
    device.database_mut().tracks[0].dbid = 0;
    device.database_mut().tracks[0].pending_artwork = Some(Thumb::new_from_data(PNG_1X1.to_vec()));
    assert!(device.sync_artwork().is_err());
}

#[test]
fn smart_recently_added_roundtrips_and_evaluates() {
    let mut db = ItunesDb::new();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let mut recent = Track::default();
    recent.time_added = now;
    let mut old = Track::default();
    old.time_added = now - 30 * 86_400;
    db.add_track(recent, None, false);
    db.add_track(old, None, false);

    let playlist = Playlist::smart_recently_added("Recently Added", 7, Some(10));
    assert!(playlist.is_spl);
    db.add_playlist(playlist, None);

    // Serialize/parse roundtrip preserves the rule.
    let parsed = ItunesDb::parse(&db.serialize().unwrap()).unwrap();
    let parsed_playlist = parsed.playlist_by_name("Recently Added").unwrap();
    let matched = parsed.spl_update(parsed_playlist);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].time_added, now);

    // Limit is stored as songs, most-recently-added first.
    let pref = parsed_playlist.spl_pref.as_ref().unwrap();
    assert!(pref.check_limits);
    assert_eq!(pref.limit_value, 10);
}

#[test]
fn podcast_and_audiobook_episode_flows() {
    let mut db = ItunesDb::new();
    let episode = Track {
        title: Some("Episode 1".into()),
        ..Default::default()
    };
    let id = db.add_podcast_episode(episode, false);
    let track = db.track_by_id(id).unwrap();
    assert_ne!(track.media_type & MEDIA_TYPE_PODCAST, 0);
    let podcasts = db.podcasts_playlist().unwrap();
    assert!(podcasts.track_ids.contains(&id));

    let book = Track {
        title: Some("Chapter 1".into()),
        ..Default::default()
    };
    let book_id = db.add_audiobook_episode(book, false);
    let track = db.track_by_id(book_id).unwrap();
    assert_ne!(track.media_type & MEDIA_TYPE_AUDIOBOOK, 0);
    let audiobooks = db.audiobooks_playlist().unwrap();
    assert!(audiobooks.track_ids.contains(&book_id));

    // Second episode reuses the same playlists.
    let id2 = db.add_podcast_episode(Track::default(), false);
    assert_eq!(db.podcasts_playlist().unwrap().track_ids, vec![id, id2]);
}

#[test]
fn chapter_blob_is_public_and_matches_internal_writer() {
    let mut chapters = ChapterData::new();
    chapters.add_chapter(0, "Intro");
    chapters.add_chapter(5_000, "Body");
    let blob = build_chapter_blob(&chapters);
    assert_eq!(&blob[16..20], b"sean");
    assert!(blob.windows(4).any(|w| w == b"hedr"));
}

#[test]
fn aggregate_storage_info_still_works() {
    let info = storage_info(std::env::temp_dir()).unwrap();
    assert!(info.free <= info.capacity);
}

fn two_colors(width: usize, height: usize) -> Thumb {
    // Red on the left, blue on the right.
    let row = (0..width).flat_map(|x| if x < width / 2 { [248, 0, 0] } else { [0, 0, 248] });
    let row: Vec<u8> = row.collect();
    Thumb::new_from_pixels(rpodlib::image::OwnedThumbnailPixels {
        pixels: row.repeat(height),
        width,
        height,
        layout: rpodlib::image::PixelLayout::Rgb,
    })
    .unwrap()
}

fn artwork_files(mount: &TestMount) -> Vec<String> {
    let entries = fs::read_dir(mount.0.join("iPod_Control/Artwork")).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn covers_given_as_pixels_need_no_other_library() {
    if gdk_available() {
        return;
    }
    let mount = TestMount::new("pixels");
    // An iPod of the fifth generation: each track has its own image.
    fs::write(mount.0.join("iPod_Control/Device/SysInfo"), "ModelNumStr: MA146\n").unwrap();
    let mut db = ItunesDb::new();
    db.mountpoint = Some(mount.0.clone());
    let cover = two_colors(300, 150);
    for dbid in [1001, 1002] {
        let mut track = Track { dbid, ..Default::default() };
        track.set_pixbuf_thumbnail(cover.clone()).unwrap();
        db.add_track(track, None, false);
    }
    db.write_to_mountpoint().unwrap();

    assert_eq!(artwork_files(&mount), ["ArtworkDB", "F1028_1.ithmb", "F1029_1.ithmb"]);
    let artwork = mount.0.join("iPod_Control/Artwork");
    let covers =
        rpodlib::artworkdb::parse_photo_db(&fs::read(artwork.join("ArtworkDB")).unwrap()).unwrap();
    assert_eq!(covers.photos.len(), 2);
    let stored = ItunesDb::parse_from_mountpoint(&mount.0).unwrap();
    for (track, photo) in stored.tracks.iter().zip(&covers.photos) {
        assert_eq!((track.has_artwork, track.mhii_link), (1, photo.id));
        assert_eq!(photo.dbid, track.dbid);
        let Some(Thumb::Ipod { items, .. }) = &photo.thumbnail else {
            panic!("no image");
        };
        for (item, size) in items.iter().zip([200usize, 100]) {
            let format = rpodlib::DeviceCapabilities::new(rpodlib::IpodGeneration::Video1)
                .cover_art_formats()
                .into_iter()
                .find(|format| format.format_id == item.format_id)
                .unwrap();
            let file = fs::read(artwork.join(&item.filename[1..])).unwrap();
            let image = item.image_item(&format).unwrap().decode_ithmb(&file).unwrap();
            assert_eq!((image.width, image.height), (size, size / 2));
            let at = |x: usize| &image.pixels[(size * 10 + x) * 3..][..3];
            assert_eq!((at(5), at(size - 5)), (&[248, 0, 0][..], &[0, 0, 248][..]));
        }
    }

    // One leaves with its image, and the other keeps its own.
    let mut db = stored;
    db.tracks.remove(0);
    let playlists = db.playlists.iter_mut();
    playlists.for_each(|list| list.track_ids.clear());
    db.write_to_mountpoint().unwrap();
    assert_eq!(artwork_files(&mount), ["ArtworkDB", "F1028_2.ithmb", "F1029_2.ithmb"]);

    // Images that have to be decoded still need it.
    db.tracks[0].set_thumbnails_from_data(&PNG_1X1);
    let error = db.write_to_mountpoint().unwrap_err().to_string();
    assert!(error.contains("RPODLIB_GDK_PIXBUF_PATH"), "{error}");
}

#[test]
fn an_artwork_database_that_cannot_be_rewritten_does_not_stop_the_library() {
    for (name, model, damage) in [
        ("foreign", "MA146", Some(&b"from another program"[..])),
        ("unknown", "none", None),
    ] {
        let mount = TestMount::new(name);
        let sysinfo = mount.0.join("iPod_Control/Device/SysInfo");
        fs::write(&sysinfo, "ModelNumStr: MA146\n").unwrap();
        // An image whose track is gone, which a rewrite would leave out.
        let mut db = ItunesDb::new();
        db.mountpoint = Some(mount.0.clone());
        let mut gone = Track { dbid: 9, ..Default::default() };
        gone.set_pixbuf_thumbnail(two_colors(10, 10)).unwrap();
        db.add_track(gone, None, false);
        db.write_to_mountpoint().unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(mount.0.clone());
        let path = mount.0.join("iPod_Control/Artwork/ArtworkDB");
        if let Some(damage) = damage {
            fs::write(&path, damage).unwrap();
        }
        let bytes = fs::read(&path).unwrap();
        fs::write(&sysinfo, format!("ModelNumStr: {model}\n")).unwrap();
        db.add_track(Track { dbid: 1, title: Some("Song".into()), ..Default::default() }, None, false);
        db.write_to_mountpoint().unwrap();
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");

        // New covers would be lost: that is told.
        db.tracks[0].set_pixbuf_thumbnail(two_colors(10, 10)).unwrap();
        assert!(db.write_to_mountpoint().is_err(), "{name}");
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
    }
}
