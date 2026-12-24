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

use rpodlib::{Artwork, IpodThumbItem, ItunesDb, Thumb, Track};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

struct TestMount(PathBuf);

impl Drop for TestMount {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn recovery_command_preserves_conflicts_and_unblocks_mountpoint_writes() {
    let mount = TestMount(std::env::temp_dir().join(format!(
        "rpodlib-artwork-recovery-command-{}",
        std::process::id()
    )));
    let artwork = mount.0.join("iPod_Control/Artwork");
    let itunes = mount.0.join("iPod_Control/iTunes");
    let backup = itunes.join("stage/.rpodlib-backup");
    fs::create_dir(&mount.0).unwrap();
    fs::create_dir_all(&artwork).unwrap();
    fs::create_dir_all(&backup).unwrap();
    let caller_stage_file = itunes.join("stage/iTunesDB");
    fs::write(&caller_stage_file, b"caller-owned stage").unwrap();

    let names = ["F3004_1.ithmb", "F3004_2.ithmb"];
    let mut db = ItunesDb::new();
    db.mountpoint = Some(mount.0.clone());
    let mut records = Vec::new();
    let mut slots = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let mut slot = vec![0; 8192];
        slot[6160..].fill(0xa5 + index as u8);
        fs::write(backup.join(name), &slot).unwrap();
        slots.push(slot);
        let id = 64 + index as u32;
        let dbid = 101 + index as u64;
        db.add_track(
            Track {
                dbid,
                artwork_id: id,
                mhii_link: id,
                ..Default::default()
            },
            None,
            false,
        );
        records.push(Artwork {
            id,
            dbid,
            thumbnail: Some(Thumb::Ipod {
                items: vec![IpodThumbItem {
                    filename: format!(":{name}"),
                    size: 6160,
                    format_id: 3004,
                    width: 56,
                    height: 55,
                    ..Default::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        });
    }
    let itunes_db = db.serialize().unwrap();
    fs::write(backup.join("iTunesDB"), &itunes_db).unwrap();
    let artwork_db = rpodlib::serialize_artwork_db(&records, &[]).unwrap();
    fs::write(backup.join("ArtworkDB"), &artwork_db).unwrap();
    assert!(db
        .write_to_mountpoint()
        .unwrap_err()
        .to_string()
        .contains("recovery required"));

    let run = || {
        Command::new(env!("CARGO_BIN_EXE_rpodlib-recover-artwork"))
            .arg(&mount.0)
            .arg(&backup)
            .output()
            .unwrap()
    };
    // Validate the pair before installing either database or any thumbnail.
    let mut mismatched = db.clone();
    mismatched.tracks[0].mhii_link = 999;
    fs::write(backup.join("iTunesDB"), mismatched.serialize().unwrap()).unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("link missing from ArtworkDB"));
    assert!(!artwork.join("ArtworkDB").exists());
    assert!(!itunes.join("iTunesDB").exists());
    assert!(!artwork.join(names[0]).exists());

    fs::write(backup.join("iTunesDB"), &itunes_db).unwrap();
    let itunes_live = itunes.join("iTunesDB");
    fs::write(&itunes_live, b"different database").unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("cannot replace existing database"));
    assert_eq!(fs::read(&itunes_live).unwrap(), b"different database");
    assert!(!artwork.join("ArtworkDB").exists());
    fs::remove_file(&itunes_live).unwrap();

    let existing = artwork.join(names[1]);
    fs::write(&existing, b"unrelated file").unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("cannot replace existing thumbnail"));
    assert_eq!(fs::read(&existing).unwrap(), b"unrelated file");
    assert!(!artwork.join(names[0]).exists());
    for (name, slot) in names.iter().zip(&slots) {
        assert_eq!(&fs::read(backup.join(name)).unwrap(), slot);
    }

    // A previous attempt can already have copied one of the slots and a database.
    fs::write(&existing, &slots[1]).unwrap();
    fs::write(artwork.join("ArtworkDB"), &artwork_db).unwrap();
    let recovered = run();
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&recovered.stdout).trim(),
        "Recovered 4 backup file(s)."
    );
    assert!(!backup.exists());
    assert_eq!(fs::read(caller_stage_file).unwrap(), b"caller-owned stage");
    for (name, slot) in names.iter().zip(&slots) {
        assert_eq!(&fs::read(artwork.join(name)).unwrap(), slot);
    }
    assert_eq!(fs::read(&itunes_live).unwrap(), itunes_db);
    assert_eq!(fs::read(artwork.join("ArtworkDB")).unwrap(), artwork_db);
    db.write_to_mountpoint().unwrap();
    assert_eq!(fs::read(artwork.join("ArtworkDB")).unwrap(), artwork_db);
}

#[test]
fn recovery_command_preflights_compressed_and_companion_files() {
    let mount = TestMount(std::env::temp_dir().join(format!(
        "rpodlib-compressed-recovery-command-{}",
        std::process::id()
    )));
    let itunes = mount.0.join("iPod_Control/iTunes");
    let library = itunes.join("iTunes Library.itlp");
    let stage = itunes.join(".rpodlib-stage-123-0");
    let backup = stage.join(".rpodlib-backup");
    fs::create_dir(&mount.0).unwrap();
    fs::create_dir_all(&backup).unwrap();
    let stage_artwork = stage.join("artwork");
    fs::create_dir(&stage_artwork).unwrap();
    fs::write(stage.join("iTunesDB"), b"staged database").unwrap();
    fs::write(stage.join("keep.txt"), b"unrelated note").unwrap();
    fs::write(stage_artwork.join("F3004_4.ithmb"), b"staged slot").unwrap();
    let nested = stage_artwork.join("ArtworkDB");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("keep"), b"nested data").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(stage.join("keep.txt"), stage.join("Locations.itdb")).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_rpodlib-recover-artwork"))
            .arg(&mount.0)
            .arg(&backup)
            .output()
            .unwrap()
    };
    let cdb = backup.join("iTunesCDB");
    let db = ItunesDb::new();
    db.write_file(&cdb).unwrap();
    fs::write(backup.join("iTunesDB"), []).unwrap();
    // Companion recovery copies retained bytes, including the signature.
    let checkpoint = "Locations.itdb.cbk";
    fs::write(backup.join(checkpoint), b"retained checkpoint").unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("no compressed payload"));
    assert!(!library.exists());
    assert!(!itunes.join("iTunesDB").exists());
    assert!(cdb.is_file());
    assert!(stage.join("iTunesDB").is_file());
    assert!(stage_artwork.join("F3004_4.ithmb").is_file());

    db.write_compressed_file(&cdb).unwrap();
    let compressed = fs::read(&cdb).unwrap();
    fs::create_dir(&library).unwrap();
    fs::write(library.join(checkpoint), b"live checkpoint").unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("cannot replace existing companion"));
    assert_eq!(
        fs::read(library.join(checkpoint)).unwrap(),
        b"live checkpoint"
    );
    assert!(!itunes.join("iTunesCDB").exists());

    fs::remove_file(library.join(checkpoint)).unwrap();
    fs::remove_dir(&library).unwrap();
    #[cfg(unix)]
    {
        let elsewhere = mount.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &library).unwrap();
        let rejected = run();
        assert!(!rejected.status.success());
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("must be a directory"));
        assert!(!elsewhere.join(checkpoint).exists());
        assert!(backup.join(checkpoint).exists());
        fs::remove_file(&library).unwrap();
    }

    let recovered = run();
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert!(!backup.exists());
    assert!(!stage.join("iTunesDB").exists());
    assert!(!stage_artwork.join("F3004_4.ithmb").exists());
    assert_eq!(fs::read(stage.join("keep.txt")).unwrap(), b"unrelated note");
    assert_eq!(fs::read(nested.join("keep")).unwrap(), b"nested data");
    #[cfg(unix)]
    assert!(stage.join("Locations.itdb").is_symlink());
    assert_eq!(fs::read(itunes.join("iTunesCDB")).unwrap(), compressed);
    assert_eq!(fs::metadata(itunes.join("iTunesDB")).unwrap().len(), 0);
    assert_eq!(
        fs::read(library.join(checkpoint)).unwrap(),
        b"retained checkpoint"
    );
    ItunesDb::parse_from_mountpoint(&mount.0).unwrap();

    // A prior rollback can have restored the compressed database already.
    fs::create_dir(&backup).unwrap();
    fs::rename(itunes.join("iTunesDB"), backup.join("iTunesDB")).unwrap();
    let retained = backup.join("iTunesDB");
    fs::write(&retained, b"invalid catalog").unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("missing mhbd magic"));
    assert_eq!(fs::read(&retained).unwrap(), b"invalid catalog");
    assert!(!itunes.join("iTunesDB").exists());

    let mut legacy = ItunesDb::new();
    legacy.add_track(
        Track {
            dbid: 42,
            mhii_link: 64,
            ..Default::default()
        },
        None,
        false,
    );
    legacy.write_file(&retained).unwrap();
    let legacy_bytes = fs::read(&retained).unwrap();
    let live_cdb = itunes.join("iTunesCDB");
    // When the live CDB has a dangling link, a parseable fallback cannot
    // make the prospective mount safe.
    legacy.write_compressed_file(&live_cdb).unwrap();
    let rejected = run();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("link missing from ArtworkDB"));
    assert_eq!(fs::read(&retained).unwrap(), legacy_bytes);
    assert!(!itunes.join("iTunesDB").exists());

    fs::write(&live_cdb, &compressed).unwrap();
    let recovered = run();
    assert!(
        recovered.status.success(),
        "{}",
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_eq!(fs::read(itunes.join("iTunesDB")).unwrap(), legacy_bytes);
    assert_eq!(fs::read(&live_cdb).unwrap(), compressed);
    assert!(ItunesDb::parse_from_mountpoint(&mount.0)
        .unwrap()
        .tracks
        .is_empty());
    assert!(!backup.exists());
}
