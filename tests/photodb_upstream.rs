//! Opt-in differential tests against libgpod's public PhotoDB writer.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use rpodlib::{
    Artwork, BigEndianStringTag, ByteOrder, FlatSysInfo, IpodThumbItem, PhotoAlbum,
    PhotoAlbumHeaderLayout, PhotoDb, PhotoDbStringTag, PhotoDbSysInfoQueue, Thumb,
};

const FORMAT_XML: &str = r#"<?xml version="1.0"?><plist version="1.0"><dict>
<key>ImageSpecifications</key><array><dict>
<key>FormatId</key><integer>10</integer>
<key>RenderWidth</key><integer>8</integer>
<key>RenderHeight</key><integer>8</integer>
<key>PixelFormat</key><string>4C353635</string>
</dict></array></dict></plist>"#;
const FLAT: &[u8] = b"ModelNumStr: MA623\nTestKey: original\n";
const SLIDESHOW_SONG_ID: i64 = 0x0102_0304_0506_0708;
const DB_PATH: &str = "Photos/Photo Database";
const SYSINFO_PATH: &str = "iPod_Control/Device/SysInfo";

struct Fixture {
    root: PathBuf,
    writer: PathBuf,
    image: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Option<Self> {
        Self::with_library(name, "RPODLIB_UPSTREAM_LIBGPOD")
    }

    fn with_library(name: &str, variable: &str) -> Option<Self> {
        let Some(library) = std::env::var_os(variable) else {
            eprintln!("Set {variable} to run the upstream PhotoDB comparison");
            return None;
        };
        let library = fs::canonicalize(library).expect("upstream libgpod shared library");
        let root =
            std::env::temp_dir().join(format!("rpodlib-upstream-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let writer = root.join("writer");
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let image = manifest.join("tests/fixtures/thumbnail-tiny.png");
        let fixture = Self {
            root,
            writer,
            image,
        };
        let flags = Command::new("pkg-config")
            .args(["--cflags", "glib-2.0"])
            .output()
            .expect("pkg-config and GLib headers required");
        assert!(
            flags.status.success(),
            "GLib headers are required: {}",
            String::from_utf8_lossy(&flags.stderr),
        );
        let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
        let build = Command::new(compiler)
            .arg("-I")
            .arg(manifest.join("../gtkpod-libgpod/src"))
            .args(
                std::str::from_utf8(&flags.stdout)
                    .unwrap()
                    .split_whitespace(),
            )
            .arg(manifest.join("tests/c_reference/photodb_upstream.c"))
            .arg(&library)
            .arg(format!(
                "-Wl,-rpath,{}",
                library.parent().unwrap().display()
            ))
            .arg("-o")
            .arg(&fixture.writer)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "upstream writer runner failed to build: {}",
            String::from_utf8_lossy(&build.stderr),
        );
        Some(fixture)
    }

    fn mount(&self, name: &str, format_xml: Option<&str>) -> PathBuf {
        let mount = self.root.join(name);
        let device = mount.join("iPod_Control/Device");
        fs::create_dir_all(&device).unwrap();
        fs::create_dir_all(mount.join("Photos/Thumbs")).unwrap();
        fs::write(mount.join(SYSINFO_PATH), FLAT).unwrap();
        if let Some(xml) = format_xml {
            fs::write(device.join("SysInfoExtended"), xml).unwrap();
        }
        mount
    }

    fn big_endian_mount(&self, name: &str, format_xml: &str) -> PathBuf {
        let mount = self.mount(name, Some(format_xml));
        let itunes = mount.join("iPod_Control/iTunes");
        fs::create_dir(&itunes).unwrap();
        // Both writers inspect the first record tag to select device byte order.
        fs::write(itunes.join("iTunesDB"), b"dbhm").unwrap();
        mount
    }

    fn album_layout(&self) -> PhotoAlbumHeaderLayout {
        let layout = Command::new(&self.writer).arg("layout").output().unwrap();
        assert!(layout.status.success());
        match std::str::from_utf8(&layout.stdout).unwrap().trim() {
            "52 60" => PhotoAlbumHeaderLayout::Packed,
            "56 64" => PhotoAlbumHeaderLayout::Aligned,
            unexpected => panic!("unexpected upstream album field offsets: {unexpected}"),
        }
    }

    fn write_c(&self, mode: &str, mount: &Path) -> String {
        let output = Command::new(&self.writer)
            .arg(mode)
            .arg(mount)
            .arg(&self.image)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "upstream {mode} exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn photo(&self) -> Arc<Artwork> {
        Arc::new(Artwork {
            thumbnail: Some(Thumb::new_from_file(&self.image)),
            artwork_size: fs::metadata(&self.image).unwrap().len().try_into().unwrap(),
            ..Artwork::default()
        })
    }

    fn add_rust_photo(&self, db: &mut PhotoDb) {
        let photo = self.photo();
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(photo);
    }

    fn create_rust(&self, mount: &Path) -> (PhotoDb, PhotoDbSysInfoQueue) {
        let mut db = PhotoDb::create(Some(mount));
        self.add_rust_photo(&mut db);
        self.add_rust_photo(&mut db);
        let mut album = PhotoAlbum::new("Selection");
        album.song_id = SLIDESHOW_SONG_ID;
        album.members.push(Arc::clone(&db.photos[1]));
        db.try_add_album(album, -1).unwrap();
        let mut info = FlatSysInfo::read(mount).unwrap();
        info.set("TestKey", Some("changed"));
        let mut queue = PhotoDbSysInfoQueue::default();
        queue.set(Some(&info));
        (db, queue)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn thumb_item(photo: &Artwork, format_id: i32) -> &IpodThumbItem {
    photo
        .thumbnail
        .as_ref()
        .unwrap()
        .ipod_items()
        .iter()
        .find(|item| item.format_id == format_id)
        .unwrap()
}

#[test]
fn upstream_photo_database_bytes_and_sysinfo() {
    let Some(fixture) = Fixture::new("bytes") else {
        return;
    };
    let c = fixture.mount("c", Some(FORMAT_XML));
    let rust = fixture.mount("rust", Some(FORMAT_XML));
    assert_eq!(fixture.write_c("create", &c), "1 0");
    let upstream_bytes = fs::read(c.join(DB_PATH)).unwrap();
    let mut c_db = PhotoDb::parse_from_mountpoint(&c).unwrap();
    assert_eq!(c_db.photo_albums[1].song_id, SLIDESHOW_SONG_ID);
    assert_eq!(c_db.photo_albums[1].prev_album_id, 101);
    assert!(rpodlib::artworkdb::serialize_photo_db(&c_db).unwrap() == upstream_bytes);

    let expected_layout = fixture.album_layout();
    assert_eq!(c_db.album_header_layout, expected_layout);
    let (mut db, mut queue) = fixture.create_rust(&rust);
    db.album_header_layout = expected_layout;
    let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
    assert!(status.sysinfo_committed && status.sysinfo_error.is_none());
    assert!(!queue.is_pending());
    let rust_bytes = fs::read(rust.join(DB_PATH)).unwrap();
    assert!(
        upstream_bytes == rust_bytes,
        "first PhotoDB byte difference: {:?}, sizes {} / {}",
        upstream_bytes
            .iter()
            .zip(&rust_bytes)
            .position(|(c, rust)| c != rust),
        upstream_bytes.len(),
        rust_bytes.len()
    );

    c_db.photo_albums[1].name = "Edited in Rust".into();
    c_db.write_to_mountpoint().unwrap();
    let edited = fs::read(c.join(DB_PATH)).unwrap();
    assert_ne!(edited, upstream_bytes);
    assert_eq!(fixture.write_c("rewrite", &c), "1 0");
    assert!(fs::read(c.join(DB_PATH)).unwrap() == edited);
    let rust_db = PhotoDb::parse_from_mountpoint(&rust).unwrap();
    assert_eq!(c_db.file_formats, rust_db.file_formats);
    assert_eq!(c_db.photos.len(), rust_db.photos.len());
    assert_eq!(c_db.photo_albums.len(), rust_db.photo_albums.len());
    for (c_photo, rust_photo) in c_db.photos.iter().zip(&rust_db.photos) {
        assert_eq!(c_photo.id, rust_photo.id);
        let c_item = thumb_item(c_photo, 10);
        let rust_item = thumb_item(rust_photo, 10);
        assert_eq!(
            (&c_item.filename, c_item.offset, c_item.size),
            (&rust_item.filename, rust_item.offset, rust_item.size)
        );
    }
    let ithmb = "Photos/Thumbs/F10_1.ithmb";
    assert_eq!(
        fs::read(c.join(ithmb)).unwrap(),
        fs::read(rust.join(ithmb)).unwrap()
    );
    for mount in [&c, &rust] {
        let info = FlatSysInfo::read(mount).unwrap();
        assert_eq!(info.get("ModelNumStr"), Some("MA623"));
        assert_eq!(info.get("TestKey"), Some("changed"));
    }
}

#[test]
fn upstream_photo_rollover_at_the_device_limit() {
    let Some(fixture) = Fixture::new("rollover") else {
        return;
    };
    const LIMIT: u32 = 256_000_000;
    const THUMBS: &str = "Photos/Thumbs";
    for orphan in [false, true] {
        let c = fixture.mount(&format!("c-{orphan}"), Some(FORMAT_XML));
        let rust = fixture.mount(&format!("rust-{orphan}"), Some(FORMAT_XML));
        for mount in [&c, &rust] {
            // A synthetic, fully referenced file hits the real threshold.
            // Filesystems with sparse files allocate no thumbnail payload.
            fs::File::create(mount.join(THUMBS).join("F10_1.ithmb"))
                .unwrap()
                .set_len(u64::from(LIMIT))
                .unwrap();
            let mut db = PhotoDb::create(Some(mount));
            db.file_formats.push((10, 128));
            let photo = Arc::new(Artwork {
                id: 64,
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: ":Thumbs:F10_1.ithmb".into(),
                        format_id: 10,
                        size: LIMIT,
                        width: 8,
                        height: 8,
                        ..IpodThumbItem::default()
                    }],
                    rotation: 0,
                }),
                ..Artwork::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
            fs::write(
                mount.join(DB_PATH),
                rpodlib::artworkdb::serialize_photo_db(&db).unwrap(),
            )
            .unwrap();
            if orphan {
                fs::write(mount.join(THUMBS).join("F10_2.ithmb"), b"obsolete").unwrap();
            }
        }
        assert_eq!(fixture.write_c("append", &c), "1 0");
        let mut db = PhotoDb::parse_from_mountpoint(&rust).unwrap();
        fixture.add_rust_photo(&mut db);
        db.write_to_mountpoint().unwrap();

        let c_db = PhotoDb::parse_from_mountpoint(&c).unwrap();
        let rust_db = PhotoDb::parse_from_mountpoint(&rust).unwrap();
        let rust_new = if orphan { "F10_3.ithmb" } else { "F10_2.ithmb" };
        for (mount, db, new_file) in [(&c, &c_db, "F10_2.ithmb"), (&rust, &rust_db, rust_new)] {
            let item = thumb_item(&db.photos[1], 10);
            assert_eq!(item.filename, format!(":Thumbs:{new_file}"));
            assert_eq!((item.offset, item.size), (0, 128));
            assert_eq!(
                fs::metadata(mount.join(THUMBS).join("F10_1.ithmb"))
                    .unwrap()
                    .len(),
                u64::from(LIMIT)
            );
        }
        assert_eq!(
            fs::read(c.join(THUMBS).join("F10_2.ithmb")).unwrap(),
            fs::read(rust.join(THUMBS).join(rust_new)).unwrap()
        );
        if orphan {
            assert!(!rust.join(THUMBS).join("F10_2.ithmb").exists());
        }
        fs::remove_dir_all(c).unwrap();
        fs::remove_dir_all(rust).unwrap();
    }
}

#[test]
fn upstream_photo_padded_slot_cleanup() {
    let Some(fixture) = Fixture::new("padded") else {
        return;
    };
    let c = fixture.mount("c", None);
    let rust = fixture.mount("rust", None);
    assert_eq!(fixture.write_c("create", &c), "1 0");
    let (mut db, mut queue) = fixture.create_rust(&rust);
    assert!(
        queue
            .write_to_mountpoint(&mut db, &mut [])
            .unwrap()
            .sysinfo_committed
    );
    let original = "Photos/Thumbs/F3004_1.ithmb";
    for mount in [&c, &rust] {
        let path = mount.join(original);
        let mut slots = fs::read(&path).unwrap();
        assert_eq!(slots.len(), 2 * 8192);
        // Distinguish the two otherwise identical thumbnails and prove that
        // compaction moved padding along with the live image.
        slots[2 * 8192 - 1] = 0xa5;
        fs::write(path, slots).unwrap();
    }
    let first = Arc::clone(&db.photos[0]);
    db.remove_photo(None, &first);
    db.write_to_mountpoint().unwrap();
    assert_eq!(fixture.write_c("prune", &c), "1 0");

    let c_db = PhotoDb::parse_from_mountpoint(&c).unwrap();
    let rust_db = PhotoDb::parse_from_mountpoint(&rust).unwrap();
    assert_eq!(c_db.photos.len(), 1);
    assert_eq!(rust_db.photos.len(), 1);
    let c_item = thumb_item(&c_db.photos[0], 3004);
    let rust_item = thumb_item(&rust_db.photos[0], 3004);
    assert_eq!(
        (c_item.filename.as_str(), c_item.offset, c_item.size),
        (":Thumbs:F3004_1.ithmb", 8192, 6160)
    );
    assert_eq!(
        (
            rust_item.filename.as_str(),
            rust_item.offset,
            rust_item.size
        ),
        (":Thumbs:F3004_2.ithmb", 0, 6160)
    );
    let c_slots = fs::read(c.join(original)).unwrap();
    assert_eq!(c_slots.len(), 2 * 8192);
    assert_eq!(
        &c_slots[8192..],
        &fs::read(rust.join("Photos/Thumbs/F3004_2.ithmb")).unwrap()
    );
    assert!(!rust.join(original).exists());
}

#[test]
fn upstream_photo_sysinfo_commit_boundaries() {
    let Some(fixture) = Fixture::new("sysinfo") else {
        return;
    };
    let c = fixture.mount("c", Some(FORMAT_XML));
    let rust = fixture.mount("rust", Some(FORMAT_XML));
    for mount in [&c, &rust] {
        fs::create_dir(mount.join(DB_PATH)).unwrap();
    }
    // Upstream's buffered database flush discards its I/O error. SysInfo is
    // written even though the database target is still a directory.
    assert_eq!(fixture.write_c("create", &c), "1 0");
    assert!(c.join(DB_PATH).is_dir());
    assert_eq!(
        FlatSysInfo::read(&c).unwrap().get("TestKey"),
        Some("changed")
    );
    let (mut db, mut queue) = fixture.create_rust(&rust);
    assert!(queue.write_to_mountpoint(&mut db, &mut []).is_err());
    assert!(queue.is_pending());
    assert_eq!(fs::read(rust.join(SYSINFO_PATH)).unwrap(), FLAT);

    for mount in [&c, &rust] {
        fs::remove_dir(mount.join(DB_PATH)).unwrap();
        fs::write(mount.join(SYSINFO_PATH), FLAT).unwrap();
    }
    assert_eq!(fixture.write_c("create", &c), "1 0");
    assert!(
        queue
            .write_to_mountpoint(&mut db, &mut [])
            .unwrap()
            .sysinfo_committed
    );
    let unchanged = b"ModelNumStr:\tMA623\nTestKey: unchanged\n";
    for mount in [&c, &rust] {
        fs::write(mount.join(SYSINFO_PATH), unchanged).unwrap();
    }
    assert_eq!(fixture.write_c("rewrite", &c), "1 0");
    let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
    assert!(!status.sysinfo_committed && status.sysinfo_error.is_none());
    for mount in [&c, &rust] {
        assert_eq!(fs::read(mount.join(SYSINFO_PATH)).unwrap(), unchanged);
    }

    for mount in [&c, &rust] {
        fs::remove_file(mount.join(SYSINFO_PATH)).unwrap();
        fs::create_dir(mount.join(SYSINFO_PATH)).unwrap();
    }
    assert_eq!(fixture.write_c("sysinfo", &c), "1 1");
    assert!(c.join(SYSINFO_PATH).is_dir());
    db.try_add_album(PhotoAlbum::new("SysInfo write"), -1)
        .unwrap();
    queue.set(Some(&FlatSysInfo::from_bytes(
        b"ModelNumStr: MA623\nTestKey: retry\n",
    )));
    let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(!status.sysinfo_committed && status.sysinfo_error.is_some());
    assert!(queue.is_pending());
    for mount in [&c, &rust] {
        let parsed = PhotoDb::parse_from_mountpoint(mount).unwrap();
        assert_eq!(parsed.photo_albums[2].name, "SysInfo write");
    }
    fs::remove_dir(rust.join(SYSINFO_PATH)).unwrap();
    assert!(
        queue
            .write_to_mountpoint(&mut db, &mut [])
            .unwrap()
            .sysinfo_committed
    );
    assert!(!queue.is_pending());
    assert_eq!(
        FlatSysInfo::read(&rust).unwrap().get("TestKey"),
        Some("retry")
    );

    let c = fixture.mount("c-mixed-case", Some(FORMAT_XML));
    let rust = fixture.mount("rust-mixed-case", Some(FORMAT_XML));
    const MIXED_CASE: &str = "iPod_Control/Device/sYsInFo";
    for mount in [&c, &rust] {
        fs::rename(mount.join(SYSINFO_PATH), mount.join(MIXED_CASE)).unwrap();
    }
    let case_sensitive = !c.join(SYSINFO_PATH).exists();
    assert_eq!(fixture.write_c("create", &c), "1 0");
    let (mut db, mut queue) = fixture.create_rust(&rust);
    assert!(
        queue
            .write_to_mountpoint(&mut db, &mut [])
            .unwrap()
            .sysinfo_committed
    );
    assert_eq!(
        FlatSysInfo::from_bytes(&fs::read(c.join(SYSINFO_PATH)).unwrap()).get("TestKey"),
        Some("changed")
    );
    assert_eq!(
        FlatSysInfo::from_bytes(&fs::read(rust.join(MIXED_CASE)).unwrap()).get("TestKey"),
        Some("changed")
    );
    if case_sensitive {
        assert_eq!(fs::read(c.join(MIXED_CASE)).unwrap(), FLAT);
        assert!(!rust.join(SYSINFO_PATH).exists());
    }
}

#[test]
fn upstream_big_endian_photo_metadata_round_trip() {
    let Some(fixture) = Fixture::new("big-endian-metadata") else {
        return;
    };
    let c = fixture.big_endian_mount("c", FORMAT_XML);
    let rust = fixture.big_endian_mount("rust", FORMAT_XML);
    // This exercises the unmodified writer without entering its undefined
    // big-endian filename branch.
    assert_eq!(fixture.write_c("metadata", &c), "1 0");
    let upstream = fs::read(c.join(DB_PATH)).unwrap();
    assert_eq!(&upstream[..4], b"dfhm");
    let layout = fixture.album_layout();
    let mut db = PhotoDb::parse_from_mountpoint(&c).unwrap();
    assert_eq!(db.byte_order, ByteOrder::Big);
    assert_eq!(db.album_header_layout, layout);
    assert!(db.photos.is_empty());
    assert_eq!(db.photo_albums[1].name, "Sélection 📷");
    assert_eq!(db.photo_albums[1].song_id, SLIDESHOW_SONG_ID);
    assert_eq!(db.file_formats, [(10, 128)]);
    assert!(rpodlib::artworkdb::serialize_photo_db(&db).unwrap() == upstream);
    db.write_to_mountpoint().unwrap();
    assert!(fs::read(c.join(DB_PATH)).unwrap() == upstream);
    assert_eq!(fixture.write_c("rewrite", &c), "1 0");
    assert!(fs::read(c.join(DB_PATH)).unwrap() == upstream);

    let mut db = PhotoDb::create(Some(&rust));
    assert_eq!(db.byte_order, ByteOrder::Big);
    db.album_header_layout = layout;
    let mut album = PhotoAlbum::new("Sélection 📷");
    album.song_id = SLIDESHOW_SONG_ID;
    db.try_add_album(album, -1).unwrap();
    db.write_to_mountpoint().unwrap();
    assert!(fs::read(rust.join(DB_PATH)).unwrap() == upstream);

    let mut with_tail = upstream.clone();
    add_database_tail(&mut with_tail, ByteOrder::Big);
    fs::write(c.join(DB_PATH), with_tail).unwrap();
    assert_eq!(fixture.write_c("rewrite", &c), "1 0");
    assert_eq!(fs::read(c.join(DB_PATH)).unwrap(), upstream);
}

const NAME_FIXTURE_THUMBNAILS: [(i32, i16, &str); 2] =
    [(10, 8, "F10_été.ithmb"), (11, 4, "F11_📷.ithmb")];

fn write_filename_fixture(fixture: &Fixture, order: ByteOrder) -> PathBuf {
    let formats = FORMAT_XML.replace(
        "</array>",
        r#"<dict>
<key>FormatId</key><integer>11</integer>
<key>RenderWidth</key><integer>4</integer>
<key>RenderHeight</key><integer>4</integer>
<key>PixelFormat</key><string>4C353635</string>
</dict></array>"#,
    );
    let mount = match order {
        ByteOrder::Little => fixture.mount("filenames", Some(&formats)),
        ByteOrder::Big => fixture.big_endian_mount("filenames", &formats),
    };
    let mut db = PhotoDb::create(Some(&mount));
    db.album_header_layout = fixture.album_layout();
    let items = NAME_FIXTURE_THUMBNAILS
        .iter()
        .map(|&(format_id, dimension, name)| {
            let size = u32::from(dimension as u16).pow(2) * 2;
            fs::write(
                mount.join("Photos/Thumbs").join(name),
                vec![0x5a; size as usize],
            )
            .unwrap();
            IpodThumbItem {
                filename: format!(":Thumbs:{name}"),
                format_id,
                size,
                width: dimension,
                height: dimension,
                ..IpodThumbItem::default()
            }
        })
        .collect();
    let photo = Arc::new(Artwork {
        thumbnail: Some(Thumb::Ipod { rotation: 0, items }),
        ..Artwork::default()
    });
    db.photos.push(Arc::clone(&photo));
    db.photo_albums[0].members.push(photo);
    db.write_to_mountpoint().unwrap();
    mount
}

fn mhod_records(bytes: &[u8], kind: u8, order: ByteOrder) -> Vec<usize> {
    let (tag, kind) = match order {
        ByteOrder::Big => (b"dohm", [0, kind]),
        ByteOrder::Little => (b"mhod", [kind, 0]),
    };
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(offset, magic)| {
            (magic == tag && bytes.get(offset + 12..offset + 14) == Some(&kind)).then_some(offset)
        })
        .collect()
}

fn name_tags(bytes: &[u8], kind: u8, order: ByteOrder) -> Vec<u8> {
    mhod_records(bytes, kind, order)
        .into_iter()
        .map(|offset| bytes[offset + 28])
        .collect()
}

#[test]
fn upstream_reads_rust_big_endian_thumbnail_filenames() {
    let Some(fixture) = Fixture::new("big-endian-filenames") else {
        return;
    };
    let mount = write_filename_fixture(&fixture, ByteOrder::Big);
    let first = fs::read(mount.join(DB_PATH)).unwrap();

    let records = mhod_records(&first, 3, ByteOrder::Big);
    assert_eq!(records.len(), NAME_FIXTURE_THUMBNAILS.len());
    for (offset, (_, _, name)) in records.iter().copied().zip(NAME_FIXTURE_THUMBNAILS) {
        let filename = format!(":Thumbs:{name}");
        let record = &first[offset..];
        let length = u32::from_be_bytes(record[24..28].try_into().unwrap()) as usize;
        let total = u32::from_be_bytes(record[8..12].try_into().unwrap()) as usize;
        assert_eq!(record[28], 1);
        assert_eq!(length, filename.len());
        assert_eq!(&record[36..36 + length], filename.as_bytes());
        assert_eq!(total, (36 + length).next_multiple_of(4));
        assert_eq!(usize::from(record[15]), total - 36 - length);
        assert!(record[36 + length..total].iter().all(|byte| *byte == 0));
    }
    // libgpod prepends parsed items. The portable Rust codec retains record order.
    let expected = "11 0 32 :Thumbs:F11_📷.ithmb\n10 0 128 :Thumbs:F10_été.ithmb";
    assert_eq!(fixture.write_c("inspect", &mount), expected);
    let mut reloaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    reloaded.write_to_mountpoint().unwrap();
    assert!(fs::read(mount.join(DB_PATH)).unwrap() == first);
    assert_eq!(fixture.write_c("inspect", &mount), expected);

    let mut mixed = first.clone();
    mixed[records[0] + 28] = 0;
    fs::write(mount.join(DB_PATH), &mixed).unwrap();
    assert_eq!(fixture.write_c("inspect", &mount), expected);

    let mut reloaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    assert_eq!(
        rpodlib::artworkdb::serialize_photo_db(&reloaded).unwrap(),
        mixed
    );
    reloaded.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(mount.join(DB_PATH)).unwrap(), mixed);

    reloaded.photo_albums[0].name = "Edited with mixed tags".into();
    reloaded.write_to_mountpoint().unwrap();
    let edited = fs::read(mount.join(DB_PATH)).unwrap();
    assert_ne!(edited, mixed);
    assert_eq!(name_tags(&edited, 3, ByteOrder::Big), [0, 1]);
    assert_eq!(fixture.write_c("inspect", &mount), expected);
}

#[test]
fn upstream_reads_mixed_big_endian_string_encodings_after_rewrite() {
    compare_mixed_string_encodings("big-endian-mixed-encodings", ByteOrder::Big);
}

#[test]
fn upstream_reads_mixed_little_endian_string_encodings_after_rewrite() {
    compare_mixed_string_encodings("little-endian-mixed-encodings", ByteOrder::Little);
}

fn compare_mixed_string_encodings(name: &str, order: ByteOrder) {
    let Some(fixture) = Fixture::new(name) else {
        return;
    };
    let mount = write_filename_fixture(&fixture, order);
    let path = mount.join(DB_PATH);
    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    let photo = Arc::make_mut(&mut db.photos[0]);
    let Some(Thumb::Ipod { items, .. }) = &mut photo.thumbnail else {
        panic!("expected on-device thumbnails");
    };
    match order {
        ByteOrder::Big => {
            items[0].big_endian_filename_tag = BigEndianStringTag::LegacyUtf8;
            items[1].big_endian_filename_tag = BigEndianStringTag::Utf16;
        }
        ByteOrder::Little => items[0].little_endian_filename_tag = Some(PhotoDbStringTag::Utf8),
    }
    db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);

    let mut album = PhotoAlbum::new("Café");
    album.big_endian_name_tag = BigEndianStringTag::Utf8;
    album.little_endian_name_tag = PhotoDbStringTag::LegacyUtf8;
    db.try_add_album(album, -1).unwrap();
    let mut album = PhotoAlbum::new("Sélection 📷");
    album.big_endian_name_tag = BigEndianStringTag::Utf16;
    album.little_endian_name_tag = PhotoDbStringTag::Utf16;
    album.members.push(Arc::clone(&db.photos[0]));
    let selection = db.try_add_album(album, -1).unwrap();
    db.write_to_mountpoint().unwrap();

    let original = fs::read(&path).unwrap();
    let mut loaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    assert_eq!(
        rpodlib::artworkdb::serialize_photo_db(&loaded).unwrap(),
        original
    );
    assert_eq!(
        fixture.write_c("inspect-albums", &mount),
        "Photo Library\nCafé\nSélection 📷"
    );
    let filenames = "11 0 32 :Thumbs:F11_📷.ithmb\n10 0 128 :Thumbs:F10_été.ithmb";
    assert_eq!(fixture.write_c("inspect", &mount), filenames);
    loaded.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);

    let new_name = "Sélection 📷 2026";
    loaded.photo_albums[selection].name = new_name.into();
    loaded.write_to_mountpoint().unwrap();
    let updated = fs::read(&path).unwrap();
    let names = mhod_records(&updated, 1, order);
    let filenames_on_disk = mhod_records(&updated, 3, order);
    let (expected_album_tags, expected_filename_tags) = match order {
        ByteOrder::Big => ([0, 1, 2], [0, 2]),
        ByteOrder::Little => ([1, 0, 2], [1, 2]),
    };
    assert_eq!(name_tags(&updated, 1, order), expected_album_tags);
    assert_eq!(name_tags(&updated, 3, order), expected_filename_tags);
    for (offset, text) in [
        (names[selection], new_name),
        (filenames_on_disk[1], ":Thumbs:F11_📷.ithmb"),
    ] {
        let record = &updated[offset..];
        let payload: Vec<_> = text
            .encode_utf16()
            .flat_map(|unit| match order {
                ByteOrder::Big => unit.to_be_bytes(),
                ByteOrder::Little => unit.to_le_bytes(),
            })
            .collect();
        let read_u32 = |offset| {
            let bytes = record[offset..offset + 4].try_into().unwrap();
            (match order {
                ByteOrder::Big => u32::from_be_bytes(bytes),
                ByteOrder::Little => u32::from_le_bytes(bytes),
            }) as usize
        };
        let length = read_u32(24);
        let total = read_u32(8);
        assert_eq!(length, payload.len());
        assert_eq!(&record[36..36 + length], payload);
        assert_eq!(total, (36 + length).next_multiple_of(4));
        assert_eq!(usize::from(record[15]), total - 36 - length);
        assert!(record[36 + length..total].iter().all(|byte| *byte == 0));
    }
    assert_eq!(fixture.write_c("inspect", &mount), filenames);
    assert_eq!(
        fixture.write_c("inspect-albums", &mount),
        format!("Photo Library\nCafé\n{new_name}")
    );
    if order == ByteOrder::Little {
        assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
        let canonical = fs::read(&path).unwrap();
        assert_eq!(name_tags(&canonical, 1, order), [1, 1, 1]);
        assert_eq!(name_tags(&canonical, 3, order), [2, 2]);
        assert_eq!(
            fixture.write_c("inspect-albums", &mount),
            format!("Photo Library\nCafé\n{new_name}")
        );
        assert_eq!(
            fixture.write_c("inspect", &mount),
            "10 0 128 :Thumbs:F10_été.ithmb\n11 0 32 :Thumbs:F11_📷.ithmb"
        );
    }
}

const RESERVED_NAME_HEADER_OFFSETS: [usize; 16] = [
    14, 16, 17, 18, 19, 20, 21, 22, 23, 29, 30, 31, 32, 33, 34, 35,
];

fn mark_reserved_name_header(bytes: &mut [u8], record: usize, seed: u8) {
    for (index, offset) in RESERVED_NAME_HEADER_OFFSETS.into_iter().enumerate() {
        bytes[record + offset] = seed + index as u8;
    }
}

fn reserved_name_header(bytes: &[u8], record: usize) -> [u8; 16] {
    RESERVED_NAME_HEADER_OFFSETS.map(|offset| bytes[record + offset])
}

fn reserved_photo_header_ranges(
    bytes: &[u8],
    order: ByteOrder,
    layout: PhotoAlbumHeaderLayout,
) -> Vec<std::ops::Range<usize>> {
    let mut ranges: Vec<_> = mhod_records(bytes, 3, order)
        .into_iter()
        .map(|name| name - 0x4c + 36..name)
        .collect();
    let containers = mhod_records(bytes, 2, order);
    assert_eq!(containers.len(), ranges.len());
    ranges.extend(
        containers
            .into_iter()
            .map(|offset| offset + 14..offset + header_word(bytes, offset + 4, order) as usize),
    );
    for name in mhod_records(bytes, 1, order) {
        let header = name - 0x94;
        let end_of_fields = if layout == PhotoAlbumHeaderLayout::Aligned {
            ranges.push(header + 52..header + 56);
            header + 68
        } else {
            header + 64
        };
        ranges.push(end_of_fields..name);
    }
    ranges
}

fn mark_reserved_photo_headers(bytes: &mut [u8], order: ByteOrder, layout: PhotoAlbumHeaderLayout) {
    for (record, range) in reserved_photo_header_ranges(bytes, order, layout)
        .into_iter()
        .enumerate()
    {
        for (index, byte) in bytes[range].iter_mut().enumerate() {
            *byte = (0x11 + record * 13 + index) as u8;
        }
    }
}

const THUMBNAIL_CONTAINER_TAILS: [&[u8]; 2] = [
    &[0x91, 0x37, 0, 0],
    &[0x82, 0x41, 0, 0x95, 0x23, 0x11, 0, 0],
];
const MHNI_TAILS: [&[u8]; 2] = [&[0xc4, 0x52, 0, 0], &[0, 0, 0, 0, 0, 0, 0, 0]];

fn add_thumbnail_tails(bytes: &mut Vec<u8>, order: ByteOrder) {
    let [image_section, _, _] = section_offsets(bytes, order);
    let [image_list, _, _] = list_offsets(bytes, order);
    assert_eq!(header_word(bytes, image_list + 8, order), 1);
    let photo = image_list + header_word(bytes, image_list + 4, order) as usize;
    let containers = mhod_records(bytes, 2, order);
    assert_eq!(containers.len(), THUMBNAIL_CONTAINER_TAILS.len());
    for (container, (container_tail, image_tail)) in containers
        .into_iter()
        .zip(THUMBNAIL_CONTAINER_TAILS.into_iter().zip(MHNI_TAILS))
        .rev()
    {
        let image = container + header_word(bytes, container + 4, order) as usize;
        let filename = image + header_word(bytes, image + 4, order) as usize;
        let end = filename + header_word(bytes, filename + 8, order) as usize;
        assert_eq!(end, image + header_word(bytes, image + 8, order) as usize);
        assert_eq!(
            end,
            container + header_word(bytes, container + 8, order) as usize
        );
        bytes.splice(end..end, image_tail.iter().chain(container_tail).copied());
        // Grow the ancestors of both tails while leaving the filename extent unchanged.
        let total_growth = image_tail.len() + container_tail.len();
        for (offset, growth) in [
            (0, total_growth),
            (image_section, total_growth),
            (photo, total_growth),
            (container, total_growth),
            (image, image_tail.len()),
        ] {
            let length = header_word(bytes, offset + 8, order) + growth as u32;
            let encoded = match order {
                ByteOrder::Little => length.to_le_bytes(),
                ByteOrder::Big => length.to_be_bytes(),
            };
            bytes[offset + 8..offset + 12].copy_from_slice(&encoded);
        }
    }
}

fn thumbnail_container_tails(bytes: &[u8], order: ByteOrder) -> Vec<&[u8]> {
    mhod_records(bytes, 2, order)
        .into_iter()
        .map(|container| {
            let image = container + header_word(bytes, container + 4, order) as usize;
            let end = container + header_word(bytes, container + 8, order) as usize;
            &bytes[image + header_word(bytes, image + 8, order) as usize..end]
        })
        .collect()
}

fn mhni_tails(bytes: &[u8], order: ByteOrder) -> Vec<&[u8]> {
    mhod_records(bytes, 2, order)
        .into_iter()
        .map(|container| {
            let image = container + header_word(bytes, container + 4, order) as usize;
            let filename = image + header_word(bytes, image + 4, order) as usize;
            let end = image + header_word(bytes, image + 8, order) as usize;
            &bytes[filename + header_word(bytes, filename + 8, order) as usize..end]
        })
        .collect()
}

#[test]
fn upstream_reads_little_endian_names_with_reserved_headers_and_tails() {
    compare_string_metadata("little-endian-string-tails", ByteOrder::Little);
}

#[test]
fn upstream_reads_big_endian_names_with_reserved_headers_and_tails() {
    compare_string_metadata("big-endian-string-tails", ByteOrder::Big);
}

fn compare_string_metadata(name: &str, order: ByteOrder) {
    let Some(fixture) = Fixture::new(name) else {
        return;
    };
    let mount = write_filename_fixture(&fixture, order);
    let path = mount.join(DB_PATH);
    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    let mut album = PhotoAlbum::new("Sélection 📷X");
    album.big_endian_name_tag = PhotoDbStringTag::Utf16;
    album.little_endian_name_tag = PhotoDbStringTag::Utf16;
    db.try_add_album(album, -1).unwrap();

    let photo = Arc::make_mut(&mut db.photos[0]);
    let Some(Thumb::Ipod { items, .. }) = &mut photo.thumbnail else {
        panic!("expected on-device thumbnails");
    };
    let thumbs = mount.join("Photos/Thumbs");
    let names = ["F10_ét.ithmb", "F11_x📷.ithmb"];
    for (item, ((_, _, old), new)) in items
        .iter_mut()
        .zip(NAME_FIXTURE_THUMBNAILS.into_iter().zip(names))
    {
        fs::copy(thumbs.join(old), thumbs.join(new)).unwrap();
        item.filename = format!(":Thumbs:{new}");
    }
    items[0].little_endian_filename_tag = Some(PhotoDbStringTag::Utf8);
    items[1].big_endian_filename_tag = PhotoDbStringTag::Utf16;
    db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
    db.write_to_mountpoint().unwrap();

    let read_u32 = |data: &[u8], offset| {
        let bytes = data[offset..offset + 4].try_into().unwrap();
        match order {
            ByteOrder::Little => u32::from_le_bytes(bytes),
            ByteOrder::Big => u32::from_be_bytes(bytes),
        }
    };
    let counted_terminator = |data: &mut [u8], offset, width: u8, marker: Option<u8>| {
        assert!(data[offset + 15] >= width);
        let length = read_u32(data, offset + 24) + u32::from(width);
        let encoded = match order {
            ByteOrder::Little => length.to_le_bytes(),
            ByteOrder::Big => length.to_be_bytes(),
        };
        data[offset + 24..offset + 28].copy_from_slice(&encoded);
        data[offset + 15] -= width;
        if let Some(marker) = marker {
            assert!(data[offset + 15] > 0);
            data[offset + 36 + length as usize] = marker;
        }
    };

    let mut original = fs::read(&path).unwrap();
    let layout = db.album_header_layout;
    mark_reserved_photo_headers(&mut original, order, layout);
    let filenames = mhod_records(&original, 3, order);
    let albums = mhod_records(&original, 1, order);
    assert_eq!(filenames.len(), 2);
    assert_eq!(albums.len(), 2);
    counted_terminator(&mut original, filenames[0], 1, Some(0xa5));
    assert_eq!(original[filenames[1] + 15], 2);
    // This UTF-16 terminator sits outside both the declared text and padding.
    original[filenames[1] + 15] = 0;
    counted_terminator(&mut original, albums[0], 1, Some(0xb6));
    counted_terminator(&mut original, albums[1], 2, None);
    let reserved_seeds = [0x10, 0x30, 0x80, 0xa0];
    for (record, seed) in filenames.iter().chain(&albums).copied().zip(reserved_seeds) {
        mark_reserved_name_header(&mut original, record, seed);
    }
    let reserved_before: Vec<_> = filenames
        .iter()
        .chain(&albums)
        .map(|&record| reserved_name_header(&original, record))
        .collect();
    add_thumbnail_tails(&mut original, order);
    let mhii_tail = &[0x73, 0x47, 0, 0];
    add_photo_tails(&mut original, order, &[mhii_tail]);
    let album_tails: [&[u8]; 2] = [&[0; 8], &[0xa3, 0x71, 0, 0]];
    add_album_tails(&mut original, order, &album_tails);
    assert_eq!(mhni_tails(&original, order), MHNI_TAILS);
    assert_eq!(
        thumbnail_container_tails(&original, order),
        THUMBNAIL_CONTAINER_TAILS
    );
    fs::write(&path, &original).unwrap();

    assert_eq!(
        fixture.write_c("inspect-albums", &mount),
        "Photo Library\nSélection 📷X"
    );
    assert_eq!(
        fixture.write_c("inspect", &mount),
        "11 0 32 :Thumbs:F11_x📷.ithmb\n10 0 128 :Thumbs:F10_ét.ithmb"
    );
    let mut loaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    assert_eq!(loaded.photo_albums[0].name, "Photo Library");
    assert_eq!(loaded.photo_albums[1].name, "Sélection 📷X");
    assert_eq!(
        rpodlib::artworkdb::serialize_photo_db(&loaded).unwrap(),
        original
    );
    loaded.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);

    let source = thumbs.join(names[0]);
    fs::write(&source, [0x5a; 256]).unwrap();
    let new_names = ["Café 📷", "Sélection 📷X+"];
    for (album, new) in loaded.photo_albums.iter_mut().zip(new_names) {
        album.name = new.into();
    }
    loaded.album_add_photo(1, Arc::clone(&loaded.photos[0]), 0);
    loaded.write_to_mountpoint().unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read(thumbs.join("F10_1.ithmb")).unwrap(), [0x5a; 128]);

    let edited = fs::read(&path).unwrap();
    let photo = image_and_member_records(&edited, order).0[0];
    assert_eq!(photo_tail(&edited, photo, order), mhii_tail);
    assert_eq!(read_album_tails(&edited, order), album_tails);
    assert_eq!(mhni_tails(&edited, order), MHNI_TAILS);
    assert_eq!(
        thumbnail_container_tails(&edited, order),
        THUMBNAIL_CONTAINER_TAILS
    );
    let filenames = mhod_records(&edited, 3, order);
    let albums = mhod_records(&edited, 1, order);
    let reserved_after: Vec<_> = filenames
        .iter()
        .chain(&albums)
        .map(|&record| reserved_name_header(&edited, record))
        .collect();
    assert_eq!(reserved_after, reserved_before);
    let original_ranges = reserved_photo_header_ranges(&original, order, layout);
    let edited_ranges = reserved_photo_header_ranges(&edited, order, layout);
    assert_eq!(original_ranges.len(), edited_ranges.len());
    for (before, after) in original_ranges.into_iter().zip(edited_ranges) {
        assert_eq!(original[before], edited[after]);
    }
    for (offset, counted_width, marker) in [
        (filenames[0], 1, Some(0xa5)),
        (filenames[1], 0, None),
        (albums[0], 1, Some(0xb6)),
        (albums[1], 2, None),
    ] {
        let length = read_u32(&edited, offset + 24) as usize;
        let total = read_u32(&edited, offset + 8) as usize;
        let end = offset + 36 + length;
        assert!(edited[end - counted_width..end]
            .iter()
            .all(|&byte| byte == 0));
        assert!(total.is_multiple_of(4));
        if let Some(marker) = marker {
            assert_eq!(edited[end], marker);
        }
        if counted_width == 0 {
            assert_eq!(&edited[end..offset + total], [0, 0]);
            assert_eq!(edited[offset + 15], 0);
        }
    }
    assert_eq!(
        fixture.write_c("inspect-albums", &mount),
        new_names.join("\n")
    );
    assert_eq!(
        fixture.write_c("inspect-members", &mount),
        "Café 📷: 64\nSélection 📷X+: 64"
    );
    assert_eq!(
        fixture.write_c("inspect", &mount),
        "11 0 32 :Thumbs:F11_x📷.ithmb\n10 0 128 :Thumbs:F10_1.ithmb"
    );
    let mut reloaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    reloaded.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), edited);
    if order == ByteOrder::Little {
        assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
        let rewritten = fs::read(path).unwrap();
        assert_eq!(read_album_tails(&rewritten, order), [&[][..]; 2]);
        assert_eq!(mhni_tails(&rewritten, order), [&[][..]; 2]);
        assert_eq!(thumbnail_container_tails(&rewritten, order), [&[][..]; 2]);
        for range in reserved_photo_header_ranges(&rewritten, order, layout) {
            assert!(rewritten[range].iter().all(|&byte| byte == 0));
        }
        for kind in [1, 3] {
            for record in mhod_records(&rewritten, kind, order) {
                assert_eq!(reserved_name_header(&rewritten, record), [0; 16]);
            }
        }
    }
}

fn image_and_member_records(bytes: &[u8], order: ByteOrder) -> (Vec<usize>, Vec<usize>) {
    let (photo, member) = match order {
        ByteOrder::Little => (b"mhii", b"mhia"),
        ByteOrder::Big => (b"iihm", b"aihm"),
    };
    let offsets = |magic| {
        bytes
            .windows(4)
            .enumerate()
            .filter_map(|(offset, tag)| (tag == magic).then_some(offset))
            .collect()
    };
    (offsets(photo), offsets(member))
}

fn mark_image_and_member_headers(bytes: &mut [u8], order: ByteOrder) {
    let (photos, members) = image_and_member_records(bytes, order);
    for (index, record) in photos.into_iter().enumerate() {
        bytes[record + 52..record + 0x98].fill(0x11 + index as u8 * 16);
    }
    for (index, record) in members.into_iter().enumerate() {
        let marker = 0x51 + index as u8 * 17;
        bytes[record + 12..record + 16].copy_from_slice(&[marker, 2, 0xe7, 0x40]);
        bytes[record + 20..record + 40].fill(marker);
    }
}

fn add_photo_tails(bytes: &mut Vec<u8>, order: ByteOrder, tails: &[&[u8]]) {
    let [image_section, _, _] = section_offsets(bytes, order);
    let (photos, _) = image_and_member_records(bytes, order);
    add_record_tails(bytes, order, image_section, photos, tails);
}

fn add_album_tails(bytes: &mut Vec<u8>, order: ByteOrder, tails: &[&[u8]]) {
    let [_, album_section, _] = section_offsets(bytes, order);
    let albums = album_offsets(bytes, order);
    add_record_tails(bytes, order, album_section, albums, tails);
}

fn add_record_tails(
    bytes: &mut Vec<u8>,
    order: ByteOrder,
    section: usize,
    records: Vec<usize>,
    tails: &[&[u8]],
) {
    assert_eq!(records.len(), tails.len());
    for (record, tail) in records.into_iter().zip(tails).rev() {
        let end = record + header_word(bytes, record + 8, order) as usize;
        bytes.splice(end..end, tail.iter().copied());
        for offset in [0, section, record] {
            let length = header_word(bytes, offset + 8, order) + tail.len() as u32;
            let encoded = match order {
                ByteOrder::Little => length.to_le_bytes(),
                ByteOrder::Big => length.to_be_bytes(),
            };
            bytes[offset + 8..offset + 12].copy_from_slice(&encoded);
        }
    }
}

fn album_offsets(bytes: &[u8], order: ByteOrder) -> Vec<usize> {
    let [_, list, _] = list_offsets(bytes, order);
    let count = header_word(bytes, list + 8, order);
    let tag = match order {
        ByteOrder::Little => b"mhba",
        ByteOrder::Big => b"abhm",
    };
    let mut offset = list + header_word(bytes, list + 4, order) as usize;
    (0..count)
        .map(|_| {
            let album = offset;
            assert_eq!(&bytes[album..album + 4], tag);
            offset += header_word(bytes, album + 8, order) as usize;
            album
        })
        .collect()
}

fn read_album_tails(bytes: &[u8], order: ByteOrder) -> Vec<&[u8]> {
    album_offsets(bytes, order)
        .into_iter()
        .map(|album| {
            let mut child = album + header_word(bytes, album + 4, order) as usize;
            let count =
                header_word(bytes, album + 12, order) + header_word(bytes, album + 16, order);
            for _ in 0..count {
                child += header_word(bytes, child + 8, order) as usize;
            }
            &bytes[child..album + header_word(bytes, album + 8, order) as usize]
        })
        .collect()
}

fn photo_tail(bytes: &[u8], photo: usize, order: ByteOrder) -> &[u8] {
    let mut offset = photo + header_word(bytes, photo + 4, order) as usize;
    for _ in 0..header_word(bytes, photo + 12, order) {
        offset += header_word(bytes, offset + 8, order) as usize;
    }
    &bytes[offset..photo + header_word(bytes, photo + 8, order) as usize]
}

#[test]
fn upstream_reads_little_endian_photo_and_member_headers_after_rewrite() {
    compare_photo_and_member_headers("little-endian-photo-members", ByteOrder::Little);
}

#[test]
fn upstream_reads_big_endian_photo_and_member_headers_after_rewrite() {
    compare_photo_and_member_headers("big-endian-photo-members", ByteOrder::Big);
}

fn compare_photo_and_member_headers(name: &str, order: ByteOrder) {
    let Some(fixture) = Fixture::new(name) else {
        return;
    };
    let mount = write_filename_fixture(&fixture, order);
    let path = mount.join(DB_PATH);
    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    let mut second = db.photos[0].as_ref().clone();
    let Some(Thumb::Ipod { items, .. }) = &mut Arc::make_mut(&mut db.photos[0]).thumbnail else {
        panic!("expected on-device thumbnails");
    };
    let second_thumbnail = items.pop().unwrap();
    second.thumbnail = Some(Thumb::Ipod {
        rotation: 0,
        items: vec![second_thumbnail],
    });
    let second = Arc::new(second);
    let first = Arc::clone(&db.photos[0]);
    db.photos.push(Arc::clone(&second));
    db.photo_albums[0].members = vec![Arc::clone(&first), Arc::clone(&second)];
    let mut album = PhotoAlbum::new("Selection");
    album.members = vec![Arc::clone(&first), Arc::clone(&second), first];
    db.try_add_album(album, -1).unwrap();
    db.write_to_mountpoint().unwrap();

    let mut original = fs::read(&path).unwrap();
    mark_image_and_member_headers(&mut original, order);
    let tails: [&[u8]; 2] = [&[0; 8], &[0x59, 0x84, 0, 0]];
    add_photo_tails(&mut original, order, &tails);
    let album_tails: [&[u8]; 2] = [&[0x76, 0x95, 0, 0], &[0x13, 0x21, 0x89, 0, 0, 0, 0, 0]];
    add_album_tails(&mut original, order, &album_tails);
    fs::write(&path, &original).unwrap();
    assert_eq!(
        fixture.write_c("inspect-members", &mount),
        "Photo Library: 64 65\nSelection: 64 65 64"
    );
    let mut loaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    loaded.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);

    let first = Arc::clone(&loaded.photos[0]);
    // A direct reorder of distinct members is reconciled by identity. The
    // supported edit then removes the first of the two matching occurrences.
    loaded.photo_albums[1].members.swap(1, 2);
    loaded.remove_photo(Some(1), &first);
    loaded.album_add_photo(1, first, 0);
    let mut detached = loaded.photo_albums.remove(1);
    loaded.photos.swap(0, 1);
    loaded
        .write_to_mountpoint_with_detached_albums(std::slice::from_mut(&mut detached))
        .unwrap();
    loaded.try_add_album(detached, -1).unwrap();
    loaded.write_to_mountpoint().unwrap();

    assert_eq!(
        fixture.write_c("inspect-members", &mount),
        "Photo Library: 65 64\nSelection: 65 65 64"
    );
    let edited = fs::read(&path).unwrap();
    assert_eq!(read_album_tails(&edited, order), album_tails);
    let (images, members) = image_and_member_records(&edited, order);
    assert_eq!(images.len(), 2);
    assert_eq!(members.len(), 5);
    for (record, (marker, tail)) in images
        .into_iter()
        .zip([0x21, 0x11].into_iter().zip(tails.into_iter().rev()))
    {
        assert_eq!(&edited[record + 52..record + 0x98], &[marker; 100]);
        assert_eq!(photo_tail(&edited, record, order), tail);
    }
    for (record, marker) in members.into_iter().zip([0x51, 0x62, 0, 0x95, 0x84]) {
        let unknown = if marker == 0 {
            [0; 4]
        } else {
            [marker, 2, 0xe7, 0x40]
        };
        assert_eq!(&edited[record + 12..record + 16], &unknown);
        assert_eq!(&edited[record + 20..record + 40], &[marker; 20]);
    }
    if order == ByteOrder::Little {
        assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
        let rewritten = fs::read(&path).unwrap();
        let (images, members) = image_and_member_records(&rewritten, order);
        assert_eq!(images.len(), 2);
        assert_eq!(members.len(), 5);
        for record in images {
            assert_eq!(&rewritten[record + 52..record + 0x98], &[0; 100]);
            assert!(photo_tail(&rewritten, record, order).is_empty());
        }
        for record in members {
            assert_eq!(&rewritten[record + 12..record + 16], &[0; 4]);
            assert_eq!(&rewritten[record + 20..record + 40], &[0; 20]);
        }
    }
}

#[test]
fn upstream_reads_little_endian_database_section_and_list_headers_after_rewrite() {
    compare_database_section_and_list_headers("little-endian-db-headers", ByteOrder::Little);
}

#[test]
fn upstream_reads_big_endian_database_section_and_list_headers_after_rewrite() {
    compare_database_section_and_list_headers("big-endian-db-headers", ByteOrder::Big);
}

fn header_word(bytes: &[u8], offset: usize, order: ByteOrder) -> u32 {
    let word = bytes[offset..offset + 4].try_into().unwrap();
    match order {
        ByteOrder::Little => u32::from_le_bytes(word),
        ByteOrder::Big => u32::from_be_bytes(word),
    }
}

fn section_offsets(bytes: &[u8], order: ByteOrder) -> [usize; 3] {
    let mut offset = header_word(bytes, 4, order) as usize;
    let sections = [1u16, 2, 3].map(|index| {
        let kind = match order {
            ByteOrder::Little => index.to_le_bytes(),
            ByteOrder::Big => index.to_be_bytes(),
        };
        assert_eq!(&bytes[offset + 12..offset + 14], &kind);
        let start = offset;
        offset += header_word(bytes, offset + 8, order) as usize;
        start
    });
    let declared_end = header_word(bytes, 8, order) as usize;
    assert!(offset <= declared_end && declared_end <= bytes.len());
    sections
}

const DATABASE_TAIL: &[u8] = &[0x91, 0x45, 0, 0x63, 0, 0, 0, 0];
const FILE_TAIL: &[u8] = &[0x19, 0x82, 0, 0, 0x4c, 0, 0];

fn add_database_tail(bytes: &mut Vec<u8>, order: ByteOrder) {
    bytes.extend_from_slice(DATABASE_TAIL);
    let length = bytes.len() as u32;
    let encoded = match order {
        ByteOrder::Little => length.to_le_bytes(),
        ByteOrder::Big => length.to_be_bytes(),
    };
    bytes[8..12].copy_from_slice(&encoded);
}

fn database_tail(bytes: &[u8], order: ByteOrder) -> &[u8] {
    let [_, _, last] = section_offsets(bytes, order);
    let end = last + header_word(bytes, last + 8, order) as usize;
    &bytes[end..header_word(bytes, 8, order) as usize]
}

fn database_header_ranges(bytes: &[u8], order: ByteOrder) -> [std::ops::Range<usize>; 6] {
    let root_end = header_word(bytes, 4, order) as usize;
    let [images, albums, formats] = section_offsets(bytes, order)
        .map(|offset| offset + 14..offset + header_word(bytes, offset + 4, order) as usize);
    [12..20, 24..28, 32..root_end, images, albums, formats]
}

fn mark_database_headers(bytes: &mut [u8], order: ByteOrder) {
    for (index, range) in database_header_ranges(bytes, order).into_iter().enumerate() {
        for (byte_index, byte) in bytes[range].iter_mut().enumerate() {
            *byte = 0x31 + index as u8 * 19 + byte_index as u8;
        }
    }
    let version = match order {
        ByteOrder::Little => 1u32.to_le_bytes(),
        ByteOrder::Big => 1u32.to_be_bytes(),
    };
    bytes[16..20].copy_from_slice(&version);
}

fn list_offsets(bytes: &[u8], order: ByteOrder) -> [usize; 3] {
    section_offsets(bytes, order)
        .map(|section| section + header_word(bytes, section + 4, order) as usize)
}

fn list_header_ranges(bytes: &[u8], order: ByteOrder) -> [std::ops::Range<usize>; 3] {
    list_offsets(bytes, order)
        .map(|offset| offset + 12..offset + header_word(bytes, offset + 4, order) as usize)
}

fn mark_list_headers(bytes: &mut [u8], order: ByteOrder) {
    for (range, marker) in list_header_ranges(bytes, order)
        .into_iter()
        .zip([0x21, 0x58, 0x92])
    {
        for (index, byte) in bytes[range].iter_mut().enumerate() {
            *byte = marker + index as u8;
        }
    }
}

const LIST_TAILS: [&[u8]; 3] = [
    &[0x21, 0x07, 0, 0],
    &[0x98, 0x61, 0x10, 0, 0, 0, 0, 0],
    &[0; 8],
];

fn add_list_tails(bytes: &mut Vec<u8>, order: ByteOrder) {
    for (section, tail) in section_offsets(bytes, order)
        .into_iter()
        .zip(LIST_TAILS)
        .rev()
    {
        let end = section + header_word(bytes, section + 8, order) as usize;
        bytes.splice(end..end, tail.iter().copied());
        for offset in [0, section] {
            let length = header_word(bytes, offset + 8, order) + tail.len() as u32;
            let encoded = match order {
                ByteOrder::Little => length.to_le_bytes(),
                ByteOrder::Big => length.to_be_bytes(),
            };
            bytes[offset + 8..offset + 12].copy_from_slice(&encoded);
        }
    }
}

fn list_tails(bytes: &[u8], order: ByteOrder) -> [&[u8]; 3] {
    section_offsets(bytes, order).map(|section| {
        let list = section + header_word(bytes, section + 4, order) as usize;
        let mut child = list + header_word(bytes, list + 4, order) as usize;
        for _ in 0..header_word(bytes, list + 8, order) {
            child += header_word(bytes, child + 8, order) as usize;
        }
        &bytes[child..section + header_word(bytes, section + 8, order) as usize]
    })
}

fn compare_database_section_and_list_headers(name: &str, order: ByteOrder) {
    let Some(fixture) = Fixture::new(name) else {
        return;
    };
    let mount = write_filename_fixture(&fixture, order);
    let path = mount.join(DB_PATH);
    let canonical = fs::read(&path).unwrap();
    let mut original = canonical.clone();
    mark_database_headers(&mut original, order);
    mark_list_headers(&mut original, order);
    add_list_tails(&mut original, order);
    add_database_tail(&mut original, order);
    assert_eq!(list_tails(&original, order), LIST_TAILS);
    assert_eq!(database_tail(&original, order), DATABASE_TAIL);
    original.extend_from_slice(FILE_TAIL);
    fs::write(&path, &original).unwrap();
    // The upstream parser checks the declared length against the file size
    // and falls back to an empty Photo Library on a mismatch.
    assert_eq!(fixture.write_c("inspect-members", &mount), "Photo Library:");

    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    db.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);

    let mut album = PhotoAlbum::new("Sélection 📷");
    album.members.push(Arc::clone(&db.photos[0]));
    db.try_add_album(album, -1).unwrap();
    db.write_to_mountpoint().unwrap();

    let edited = fs::read(&path).unwrap();
    assert_eq!(list_tails(&edited, order), LIST_TAILS);
    assert_eq!(database_tail(&edited, order), DATABASE_TAIL);
    let declared_end = header_word(&edited, 8, order) as usize;
    assert_eq!(&edited[declared_end..], FILE_TAIL);
    assert_eq!(fixture.write_c("inspect-members", &mount), "Photo Library:");
    assert_eq!(header_word(&edited, 20, order), 3);
    let next_id = header_word(&edited, 28, order);
    assert!(next_id > header_word(&original, 28, order));
    assert_eq!(next_id, db.max_photo_id() as u32 + 1);
    let [_, old_album, old_formats] = section_offsets(&original, order);
    let [_, new_album, new_formats] = section_offsets(&edited, order);
    assert_eq!(new_album, old_album);
    assert!(new_formats > old_formats);
    let counts = |bytes: &[u8]| {
        list_offsets(bytes, order).map(|offset| header_word(bytes, offset + 8, order))
    };
    assert_eq!(counts(&original), [1, 1, 2]);
    assert_eq!(counts(&edited), [1, 2, 2]);
    let ranges = |bytes: &[u8]| {
        database_header_ranges(bytes, order)
            .into_iter()
            .chain(list_header_ranges(bytes, order))
    };
    for (old, new) in ranges(&original).zip(ranges(&edited)) {
        assert_eq!(&edited[new], &original[old]);
    }

    // Upstream can read the edited MHFD record on its own.
    fs::write(&path, &edited[..declared_end]).unwrap();
    assert_eq!(
        fixture.write_c("inspect-members", &mount),
        "Photo Library: 64\nSélection 📷: 64"
    );

    if order == ByteOrder::Little {
        assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
        let rewritten = fs::read(&path).unwrap();
        assert_eq!(list_tails(&rewritten, order), [&[][..]; 3]);
        assert!(database_tail(&rewritten, order).is_empty());
        for (default, new) in ranges(&canonical).zip(ranges(&rewritten)) {
            assert_eq!(&rewritten[new], &canonical[default]);
        }
    }
}

#[test]
fn upstream_reads_reordered_little_endian_sections_after_rewrite() {
    compare_reordered_sections("little-endian-section-order", ByteOrder::Little);
}

#[test]
fn upstream_reads_reordered_big_endian_sections_after_rewrite() {
    compare_reordered_sections("big-endian-section-order", ByteOrder::Big);
}

fn section_records(bytes: &[u8], order: ByteOrder) -> Vec<(u16, &[u8])> {
    let mut offset = header_word(bytes, 4, order) as usize;
    (0..header_word(bytes, 20, order))
        .map(|_| {
            let index = bytes[offset + 12..offset + 14].try_into().unwrap();
            let index = match order {
                ByteOrder::Little => u16::from_le_bytes(index),
                ByteOrder::Big => u16::from_be_bytes(index),
            };
            let end = offset + header_word(bytes, offset + 8, order) as usize;
            let record = &bytes[offset..end];
            offset = end;
            (index, record)
        })
        .collect()
}

fn reorder_sections(bytes: &[u8], order: ByteOrder) -> Vec<u8> {
    let (tag, word, index): (&[u8; 4], fn(u32) -> [u8; 4], fn(u16) -> [u8; 2]) = match order {
        ByteOrder::Little => (b"mhsd", u32::to_le_bytes, u16::to_le_bytes),
        ByteOrder::Big => (b"dshm", u32::to_be_bytes, u16::to_be_bytes),
    };
    let unknown = |kind, marker| {
        let mut section = vec![marker; 32];
        section[..4].copy_from_slice(tag);
        section[4..8].copy_from_slice(&word(24));
        section[8..12].copy_from_slice(&word(32));
        section[12..14].copy_from_slice(&index(kind));
        section
    };
    let sections = section_records(bytes, order);
    let header_len = header_word(bytes, 4, order) as usize;
    assert_eq!(
        header_len
            + sections
                .iter()
                .map(|(_, record)| record.len())
                .sum::<usize>(),
        bytes.len()
    );
    let mut reordered = bytes[..header_len].to_vec();
    reordered.extend(unknown(9, 0x11));
    reordered.extend_from_slice(sections[1].1);
    reordered.extend(unknown(7, 0x42));
    reordered.extend_from_slice(sections[2].1);
    reordered.extend_from_slice(sections[0].1);
    reordered.extend(unknown(9, 0x87));
    let length = reordered.len() as u32;
    reordered[8..12].copy_from_slice(&word(length));
    reordered[20..24].copy_from_slice(&word(6));
    reordered
}

fn compare_reordered_sections(name: &str, order: ByteOrder) {
    let Some(fixture) = Fixture::new(name) else {
        return;
    };
    let mount = write_filename_fixture(&fixture, order);
    let path = mount.join(DB_PATH);
    let canonical = fs::read(&path).unwrap();
    let mut original = reorder_sections(&canonical, order);
    add_database_tail(&mut original, order);
    fs::write(&path, &original).unwrap();
    assert_eq!(
        fixture.write_c("inspect-members", &mount),
        "Photo Library: 64"
    );

    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    db.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);

    let mut album = PhotoAlbum::new("Sélection 📷");
    album.members.push(Arc::clone(&db.photos[0]));
    db.try_add_album(album, -1).unwrap();
    db.write_to_mountpoint().unwrap();
    assert_eq!(
        fixture.write_c("inspect-members", &mount),
        "Photo Library: 64\nSélection 📷: 64"
    );

    let edited = fs::read(&path).unwrap();
    assert_eq!(header_word(&edited, 8, order) as usize, edited.len());
    let sections = section_records(&edited, order);
    assert_eq!(
        sections.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
        [9, 2, 7, 3, 1, 9]
    );
    let originals = section_records(&original, order);
    for (position, ((_, before), (_, after))) in originals.iter().zip(&sections).enumerate() {
        if position == 1 {
            assert!(after.len() > before.len());
        } else {
            assert_eq!(after, before);
        }
    }
    assert!(edited.ends_with(DATABASE_TAIL));

    if order == ByteOrder::Little {
        assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
        let rewritten = fs::read(&path).unwrap();
        let sections = section_records(&rewritten, order);
        assert_eq!(
            sections.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            [1, 2, 3]
        );
        assert_eq!(
            fixture.write_c("inspect-members", &mount),
            "Photo Library: 64\nSélection 📷: 64"
        );
    }
}

#[test]
fn upstream_rewrites_little_endian_file_format_headers() {
    compare_file_format_headers("little-endian-format-headers", ByteOrder::Little);
}

#[test]
fn upstream_rewrites_big_endian_file_format_headers() {
    compare_file_format_headers("big-endian-format-headers", ByteOrder::Big);
}

fn file_format_offsets(bytes: &[u8], order: ByteOrder) -> Vec<usize> {
    let list = list_offsets(bytes, order)[2];
    let count = header_word(bytes, list + 8, order);
    let mut offset = list + header_word(bytes, list + 4, order) as usize;
    let records = (0..count)
        .map(|_| {
            let start = offset;
            let tag = match order {
                ByteOrder::Little => b"mhif",
                ByteOrder::Big => b"fihm",
            };
            assert_eq!(&bytes[offset..offset + 4], tag);
            offset += header_word(bytes, offset + 8, order) as usize;
            start
        })
        .collect();
    assert_eq!(offset, bytes.len());
    records
}

fn compare_file_format_headers(name: &str, order: ByteOrder) {
    let Some(fixture) = Fixture::new(name) else {
        return;
    };
    let mount = match order {
        ByteOrder::Little => fixture.mount("formats", Some(FORMAT_XML)),
        ByteOrder::Big => fixture.big_endian_mount("formats", FORMAT_XML),
    };
    let mut db = PhotoDb::create(Some(&mount));
    db.album_header_layout = fixture.album_layout();
    db.file_formats = vec![(10, 128), (11, 32), (10, 128)];
    db.write_to_mountpoint().unwrap();

    let path = mount.join(DB_PATH);
    let mut original = fs::read(&path).unwrap();
    for (offset, marker) in file_format_offsets(&original, order)
        .into_iter()
        .zip([0x21, 0x58, 0x92])
    {
        original[offset + 12..offset + 16].copy_from_slice(&[marker, 0x13, 0x7d, 0xd1]);
        original[offset + 24..offset + 0x7c].fill(marker);
    }
    fs::write(&path, &original).unwrap();
    assert_eq!(fixture.write_c("inspect-albums", &mount), "Photo Library");

    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    db.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);

    let formats = |bytes: &[u8]| {
        file_format_offsets(bytes, order)
            .into_iter()
            .map(|offset| {
                (
                    header_word(bytes, offset + 16, order),
                    header_word(bytes, offset + 20, order),
                    bytes[offset + 12..offset + 16].to_vec(),
                    bytes[offset + 24..offset + 0x7c].to_vec(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
    assert_eq!(
        formats(&fs::read(&path).unwrap()),
        [(10, 128, vec![0; 4], vec![0; 100])]
    );
    fs::write(&path, &original).unwrap();

    // The device now advertises a different size for format 10. Its new
    // record precedes the retained records, including both old occurrences.
    let resized = FORMAT_XML.replace("<integer>8</integer>", "<integer>6</integer>");
    fs::write(mount.join("iPod_Control/Device/SysInfoExtended"), resized).unwrap();
    db.write_to_mountpoint().unwrap();
    assert_eq!(fixture.write_c("inspect-albums", &mount), "Photo Library");
    let edited = fs::read(&path).unwrap();
    let records = formats(&edited);
    let canonical = (10, 72, vec![0; 4], vec![0; 100]);
    assert_eq!(records[0], canonical);
    assert_eq!(&records[1..], formats(&original));

    assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
    assert_eq!(formats(&fs::read(&path).unwrap()), [canonical]);
}

#[test]
fn upstream_big_endian_populated_writer_with_filename_fix() {
    let Some(fixture) =
        Fixture::with_library("big-endian-writer", "RPODLIB_UPSTREAM_LIBGPOD_BE_FIXED")
    else {
        return;
    };
    let c = fixture.big_endian_mount("c", FORMAT_XML);
    let rust = fixture.big_endian_mount("rust", FORMAT_XML);
    assert_eq!(fixture.write_c("create", &c), "1 0");
    let upstream = fs::read(c.join(DB_PATH)).unwrap();
    assert_eq!(&upstream[..4], b"dfhm");

    let (mut db, mut queue) = fixture.create_rust(&rust);
    assert_eq!(db.byte_order, ByteOrder::Big);
    db.album_header_layout = fixture.album_layout();
    let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
    assert!(status.sysinfo_committed);
    let output = fs::read(rust.join(DB_PATH)).unwrap();
    assert!(
        output == upstream,
        "first populated big-endian byte difference: {:?}, sizes {} / {}",
        output.iter().zip(&upstream).position(|(rust, c)| rust != c),
        output.len(),
        upstream.len()
    );
    let path = "Photos/Thumbs/F10_1.ithmb";
    assert_eq!(
        fs::read(c.join(path)).unwrap(),
        fs::read(rust.join(path)).unwrap()
    );
    assert_eq!(fixture.write_c("rewrite", &rust), "1 0");
    assert!(fs::read(rust.join(DB_PATH)).unwrap() == upstream);
    assert_eq!(
        FlatSysInfo::read(&rust).unwrap().get("TestKey"),
        Some("changed")
    );

    let mount = write_filename_fixture(&fixture, ByteOrder::Big);
    let original = fs::read(mount.join(DB_PATH)).unwrap();
    let mut reversed = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    for photo in &mut reversed.photos {
        let Some(Thumb::Ipod { items, .. }) = &mut Arc::make_mut(photo).thumbnail else {
            panic!("expected on-device thumbnails");
        };
        items.reverse();
    }
    let reversed = rpodlib::artworkdb::serialize_photo_db(&reversed).unwrap();
    assert_ne!(original, reversed);
    // The corrected C writer preserves the filename bytes but writes its
    // prepended thumbnail list in reverse order after each reload.
    assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
    assert_eq!(fs::read(mount.join(DB_PATH)).unwrap(), reversed);
    assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
    assert_eq!(fs::read(mount.join(DB_PATH)).unwrap(), original);

    let mut mixed = original;
    mark_database_headers(&mut mixed, ByteOrder::Big);
    mark_list_headers(&mut mixed, ByteOrder::Big);
    mark_image_and_member_headers(&mut mixed, ByteOrder::Big);
    mark_reserved_photo_headers(&mut mixed, ByteOrder::Big, fixture.album_layout());
    let first_filename = mhod_records(&mixed, 3, ByteOrder::Big)[0];
    mixed[first_filename + 28] = 0;
    let album_name = mhod_records(&mixed, 1, ByteOrder::Big)[0];
    mark_reserved_name_header(&mut mixed, first_filename, 0x30);
    mark_reserved_name_header(&mut mixed, album_name, 0x60);
    add_thumbnail_tails(&mut mixed, ByteOrder::Big);
    add_photo_tails(&mut mixed, ByteOrder::Big, &[&[0x76, 0x34, 0, 0]]);
    add_album_tails(&mut mixed, ByteOrder::Big, &[&[0x51, 0x06, 0, 0]]);
    add_list_tails(&mut mixed, ByteOrder::Big);
    let mixed = reorder_sections(&mixed, ByteOrder::Big);
    fs::write(mount.join(DB_PATH), &mixed).unwrap();
    assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
    // Upstream writes tag 1, drops the tails, restores standard headers, and reverses the items.
    assert_eq!(fs::read(mount.join(DB_PATH)).unwrap(), reversed);

    let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
    let photo = Arc::make_mut(&mut db.photos[0]);
    let Some(Thumb::Ipod { items, .. }) = &mut photo.thumbnail else {
        panic!("expected on-device thumbnails");
    };
    items[0].big_endian_filename_tag = BigEndianStringTag::Utf16;
    db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
    db.photo_albums[0].name = "Sélection 📷".into();
    db.photo_albums[0].big_endian_name_tag = BigEndianStringTag::Utf16;
    db.write_to_mountpoint().unwrap();
    let utf16 = fs::read(mount.join(DB_PATH)).unwrap();
    assert_eq!(name_tags(&utf16, 1, ByteOrder::Big), [2]);
    assert_eq!(name_tags(&utf16, 3, ByteOrder::Big), [2, 1]);

    assert_eq!(fixture.write_c("rewrite", &mount), "1 0");
    let canonical = fs::read(mount.join(DB_PATH)).unwrap();
    assert_eq!(name_tags(&canonical, 1, ByteOrder::Big), [0]);
    assert_eq!(name_tags(&canonical, 3, ByteOrder::Big), [1, 1]);
    assert_eq!(fixture.write_c("inspect-albums", &mount), "Sélection 📷");
    assert_eq!(
        fixture.write_c("inspect", &mount),
        "11 0 32 :Thumbs:F11_📷.ithmb\n10 0 128 :Thumbs:F10_été.ithmb"
    );
}
