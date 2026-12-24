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

//! End-to-end golden tests for the iTunesDB binary parser.
//!
//! Builds a fully synthetic mhbd binary with known field values and verifies
//! that `ItunesDb::parse` extracts each value correctly.  Covers:
//!   - mhbd → mhsd → mhlt/mhlp → mhit/mhyp/mhip chain
//!   - UTF-8 and UTF-16 LE string MHOD entries
//!   - Mac-to-Unix timestamp conversion (time_added, time_modified, time_played)
//!   - `checked` field inversion (0 on disk → `true` in Rust)
//!   - sample_rate extraction from upper 16 bits of sr_packed
//!   - master-playlist sentinel (pl_type == 1 → name "Master-PL", is_master true)
//!   - named playlist name from MHOD_TITLE
//!   - playlist track ordering by ascending mhip position value
//!   - track_by_id linear lookup (found / not found)
//!   - track_id_map BTreeMap lookup
//!   - sorted_playlist_tracks for all 10 SortOrder variants

use rpodlib::{ItunesDb, SortOrder};

// ---------------------------------------------------------------------------
// Known test constants
// ---------------------------------------------------------------------------

/// Mac OS classic epoch → Unix epoch offset (seconds).
const MAC_EPOCH_DIFF: u32 = 2_082_844_800;

/// Unix timestamp for 2009-01-01 00:00:00 UTC.
const UNIX_2009_JAN_01: i64 = 1_230_768_000;

/// Same instant expressed as a Mac OS classic timestamp.
const MAC_2009_JAN_01: u32 = UNIX_2009_JAN_01 as u32 + MAC_EPOCH_DIFF;

// ---------------------------------------------------------------------------
// Minimal binary builder
// ---------------------------------------------------------------------------

struct Builder(Vec<u8>);

impl Builder {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn pos(&self) -> usize {
        self.0.len()
    }

    fn push_bytes(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }

    fn push_magic(&mut self, m: &[u8; 4]) {
        self.push_bytes(m);
    }

    fn push_u8(&mut self, v: u8) {
        self.0.push(v);
    }

    fn push_u16_le(&mut self, v: u16) {
        self.push_bytes(&v.to_le_bytes());
    }

    fn push_u32_le(&mut self, v: u32) {
        self.push_bytes(&v.to_le_bytes());
    }

    fn push_i32_le(&mut self, v: i32) {
        self.push_bytes(&v.to_le_bytes());
    }

    fn push_u64_le(&mut self, v: u64) {
        self.push_bytes(&v.to_le_bytes());
    }

    fn push_f32_le(&mut self, v: f32) {
        self.push_bytes(&v.to_le_bytes());
    }

    fn push_zeros(&mut self, n: usize) {
        self.0.extend(std::iter::repeat_n(0u8, n));
    }

    /// Overwrite 4 bytes at `pos` with a LE u32 (used to backfill total_len).
    fn patch_u32_le(&mut self, pos: usize, v: u32) {
        self.0[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn build(self) -> Vec<u8> {
        self.0
    }
}

// ---------------------------------------------------------------------------
// Byte-level helpers for each record type
// ---------------------------------------------------------------------------

/// Emit an MHOD string entry.  `header_len` is always 24 (0x18).
/// The string payload immediately follows: string_type (4) + byte_len (4) +
/// padding (8) + raw string bytes.
fn push_mhod_string(b: &mut Builder, mhod_type: u32, utf8_payload: bool, text: &str) {
    let raw_bytes: Vec<u8> = if utf8_payload {
        text.as_bytes().to_vec()
    } else {
        text.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    };
    let byte_len = raw_bytes.len() as u32;
    let total_len = 24u32 + 4 + 4 + 8 + byte_len;

    b.push_magic(b"mhod");
    b.push_u32_le(24); // header_len
    b.push_u32_le(total_len);
    b.push_u32_le(mhod_type);
    b.push_zeros(8); // header padding
                     // payload
    b.push_u32_le(if utf8_payload { 2 } else { 1 }); // string_type
    b.push_u32_le(byte_len);
    b.push_zeros(8); // payload padding
    b.push_bytes(&raw_bytes);
}

/// Emit an MHOD of type 100 (playlist position).
/// The position value sits at mhod_seek+24 (offset 24 from mhod start).
fn push_mhod_playlist_pos(b: &mut Builder, position: u32) {
    b.push_magic(b"mhod");
    b.push_u32_le(28); // header_len
    b.push_u32_le(28); // total_len (no payload beyond the header)
    b.push_u32_le(100); // type = MHOD_PLAYLIST_POS
    b.push_zeros(8); // header fields 16..24 (unused)
    b.push_u32_le(position); // at mhod_seek + 24
}

/// Emit one MHIP (playlist track reference) entry with a single type-100 MHOD.
fn push_mhip(b: &mut Builder, track_id: u32, position: u32) {
    // MHIP header: 36 bytes, total = 36 + 28 = 64.
    b.push_magic(b"mhip");
    b.push_u32_le(36); // header_len
    b.push_u32_le(64); // total_len
    b.push_u32_le(1); // mhod_count
    b.push_zeros(8); // unused fields at seek+16..+24
    b.push_u32_le(track_id); // at seek+24
    b.push_zeros(8); // pad to 36
    push_mhod_playlist_pos(b, position); // 28 bytes
}

// ---------------------------------------------------------------------------
// Assemble the complete synthetic iTunesDB
// ---------------------------------------------------------------------------

/// Build a minimal but complete little-endian iTunesDB binary with:
///   - 1 track (id=1, "Test Song" / "Test Artist")
///   - 2 playlists: master (unnamed, id=1 via sentinel) and "My Playlist"
///   - All numeric fields set to easily-verified constants
fn build_test_db() -> Vec<u8> {
    let mut b = Builder::new();

    // ------------------------------------------------------------------
    // mhbd header (112 bytes = 0x70)
    // Offsets from file start:
    //   +0x04  header_len
    //   +0x10  version
    //   +0x14  mhsd_count
    //   +0x18  id (u64)
    //   +0x6c  tz_offset (i32)
    // ------------------------------------------------------------------
    b.push_magic(b"mhbd");
    b.push_u32_le(0x70); // header_len = 112
    b.push_u32_le(0); // total_len (not used by parser)
    b.push_u32_le(0); // padding
    b.push_u32_le(19); // version
    b.push_u32_le(2); // mhsd_count
    b.push_u64_le(0x0102030405060708); // id
                                       // pad from offset 32 (0x20) to offset 108 (0x6c): 76 bytes
    b.push_zeros(76);
    b.push_i32_le(3600); // tz_offset = UTC+1
                         // now at 112 = 0x70 ✓

    // ------------------------------------------------------------------
    // mhsd type 1 (track list) — starts at 0x70
    // ------------------------------------------------------------------
    let mhsd1_start = b.pos(); // 112
    b.push_magic(b"mhsd");
    b.push_u32_le(16); // header_len
    let mhsd1_total_pos = b.pos();
    b.push_u32_le(0); // total_len — backfilled below
    b.push_u32_le(1); // type = 1

    // mhlt header (12 bytes) — starts at 0x80
    b.push_magic(b"mhlt");
    b.push_u32_le(12); // header_len
    b.push_u32_le(1); // track_count

    // ------------------------------------------------------------------
    // mhit (track 1) — header 156 bytes (0x9c), 2 mhod entries
    // Offsets are relative to mhit start.
    // ------------------------------------------------------------------
    let mhit_start = b.pos(); // 140 = 0x8c
    b.push_magic(b"mhit"); // +0x00
    b.push_u32_le(0x9c); // +0x04 header_len = 156
    let mhit_total_pos = b.pos();
    b.push_u32_le(0); // +0x08 total_len — backfilled below
    b.push_u32_le(2); // +0x0c mhod_count
    b.push_u32_le(1); // +0x10 id
    b.push_u32_le(1); // +0x14 visible
    b.push_u32_le(0); // +0x18 filetype_marker
    b.push_zeros(2); // +0x1c padding
    b.push_u8(0); // +0x1e compilation
    b.push_u8(60); // +0x1f rating
    b.push_u32_le(MAC_2009_JAN_01); // +0x20 time_modified
    b.push_u32_le(3_000_000); // +0x24 size
    b.push_u32_le(210_000); // +0x28 duration_ms (3:30)
    b.push_u32_le(1); // +0x2c track_number
    b.push_u32_le(10); // +0x30 track_count
    b.push_u32_le(2005); // +0x34 year
    b.push_u32_le(128_000); // +0x38 bitrate
    b.push_u32_le(44100u32 << 16); // +0x3c sr_packed (sample_rate = 44100)
    b.push_i32_le(0); // +0x40 volume
    b.push_u32_le(0); // +0x44 start_time_ms
    b.push_u32_le(0); // +0x48 stop_time_ms
    b.push_u32_le(0); // +0x4c sound_check
    b.push_u32_le(5); // +0x50 play_count
    b.push_u32_le(5); // +0x54 play_count2
    b.push_u32_le(MAC_2009_JAN_01); // +0x58 time_played
    b.push_u32_le(1); // +0x5c disc_number
    b.push_u32_le(1); // +0x60 disc_count
    b.push_u32_le(0); // +0x64 drm_user_id
    b.push_u32_le(MAC_2009_JAN_01); // +0x68 time_added
    b.push_u32_le(0); // +0x6c bookmark_time_ms
    b.push_u64_le(0xABCDEF01_23456789); // +0x70 dbid (8 bytes → +0x70..+0x77)
    b.push_u8(0); // +0x78 checked: 0 on disk = true in Rust
    b.push_u8(60); // +0x79 app_rating
    b.push_u16_le(128); // +0x7a bpm
    b.push_u16_le(0); // +0x7c artwork_count
    b.push_zeros(2); // +0x7e padding
    b.push_u32_le(0); // +0x80 artwork_size
    b.push_zeros(4); // +0x84 padding
    b.push_f32_le(44100.0f32); // +0x88 sample_rate2
    b.push_u32_le(MAC_2009_JAN_01); // +0x8c time_released
    b.push_zeros(2); // +0x90 padding
    b.push_u16_le(0); // +0x92 explicit_flag
                      // pad to header_len = 0x9c (8 more bytes from +0x94)
    b.push_zeros(8);
    assert_eq!(b.pos() - mhit_start, 0x9c);

    // Two MHOD string entries
    push_mhod_string(&mut b, 1, true, "Test Song"); // MHOD_TITLE, UTF-8
    push_mhod_string(&mut b, 4, false, "Test Artist"); // MHOD_ARTIST, UTF-16 LE

    let mhit_end = b.pos();
    b.patch_u32_le(mhit_total_pos, (mhit_end - mhit_start) as u32);

    let mhsd1_end = b.pos();
    b.patch_u32_le(mhsd1_total_pos, (mhsd1_end - mhsd1_start) as u32);

    // ------------------------------------------------------------------
    // mhsd type 2 (playlist section)
    // ------------------------------------------------------------------
    let mhsd2_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16); // header_len
    let mhsd2_total_pos = b.pos();
    b.push_u32_le(0); // total_len — backfilled below
    b.push_u32_le(2); // type = 2

    // mhlp header (12 bytes)
    b.push_magic(b"mhlp");
    b.push_u32_le(12); // header_len
    b.push_u32_le(2); // playlist_count

    // ---- mhyp 1: master playlist (pl_type=1, mhod_count=0) ----
    //
    // No MHOD_TITLE entry; the parser uses the pl_type sentinel to name it.
    let mhyp1_start = b.pos();
    b.push_magic(b"mhyp"); // +0x00
    b.push_u32_le(48); // +0x04 header_len
    let mhyp1_total_pos = b.pos();
    b.push_u32_le(0); // +0x08 total_len — backfilled
    b.push_u32_le(0); // +0x0c mhod_count = 0
    b.push_u32_le(1); // +0x10 mhip_count
    b.push_u8(1); // +0x14 pl_type = 1 (master)
    b.push_zeros(3); // +0x15..+0x17 padding
    b.push_u32_le(MAC_2009_JAN_01); // +0x18 timestamp
    b.push_u64_le(0xAABBCCDD_00001111); // +0x1c id (8 bytes)
    b.push_zeros(6); // +0x24..+0x29 padding
    b.push_u16_le(0); // +0x2a podcast_flag
    b.push_u32_le(0); // +0x2c sort_order
    assert_eq!(b.pos() - mhyp1_start, 48);

    push_mhip(&mut b, 1, 0); // track_id=1, position=0

    let mhyp1_end = b.pos();
    b.patch_u32_le(mhyp1_total_pos, (mhyp1_end - mhyp1_start) as u32);

    // ---- mhyp 2: named playlist "My Playlist" ----
    let mhyp2_start = b.pos();
    b.push_magic(b"mhyp"); // +0x00
    b.push_u32_le(48); // +0x04 header_len
    let mhyp2_total_pos = b.pos();
    b.push_u32_le(0); // +0x08 total_len — backfilled
    b.push_u32_le(1); // +0x0c mhod_count = 1
    b.push_u32_le(1); // +0x10 mhip_count
    b.push_u8(0); // +0x14 pl_type = 0 (not master)
    b.push_zeros(3); // +0x15..+0x17 padding
    b.push_u32_le(MAC_2009_JAN_01); // +0x18 timestamp
    b.push_u64_le(0x11223344_55667788); // +0x1c id
    b.push_zeros(6); // +0x24 padding
    b.push_u16_le(0); // +0x2a podcast_flag
    b.push_u32_le(1); // +0x2c sort_order
    assert_eq!(b.pos() - mhyp2_start, 48);

    push_mhod_string(&mut b, 1, true, "My Playlist"); // MHOD_TITLE, UTF-8
    push_mhip(&mut b, 1, 1); // track_id=1, position=1

    let mhyp2_end = b.pos();
    b.patch_u32_le(mhyp2_total_pos, (mhyp2_end - mhyp2_start) as u32);

    let mhsd2_end = b.pos();
    b.patch_u32_le(mhsd2_total_pos, (mhsd2_end - mhsd2_start) as u32);

    b.build()
}

/// Build a minimal iTunesDB with a type-5 `mhsd` playlist section.
///
/// Libgpod keeps these playlists in a separate private list (`mhsd5_playlists`)
/// instead of the normal playlist list. The fixture keeps the normal playlist
/// section empty so the separation is easy to assert.
fn build_mhsd5_db() -> Vec<u8> {
    let mut b = Builder::new();

    // mhbd with three sections: tracks, normal playlists, type-5 playlists.
    b.push_magic(b"mhbd");
    b.push_u32_le(0x70);
    b.push_u32_le(0);
    b.push_u32_le(0);
    b.push_u32_le(19);
    b.push_u32_le(3);
    b.push_u64_le(0x0102030405060708);
    b.push_zeros(76);
    b.push_i32_le(0);

    // Empty mhsd type 1 track list.
    let mhsd1_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let mhsd1_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(1);
    b.push_magic(b"mhlt");
    b.push_u32_le(12);
    b.push_u32_le(0);
    b.patch_u32_le(mhsd1_total_pos, (b.pos() - mhsd1_start) as u32);

    // Empty normal playlist section.
    let mhsd2_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let mhsd2_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(2);
    b.push_magic(b"mhlp");
    b.push_u32_le(12);
    b.push_u32_le(0);
    b.patch_u32_le(mhsd2_total_pos, (b.pos() - mhsd2_start) as u32);

    // Type-5 playlist section with one named SPL.
    let mhsd5_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let mhsd5_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(5);
    b.push_magic(b"mhlp");
    b.push_u32_le(12);
    b.push_u32_le(1);

    let mhyp_start = b.pos();
    b.push_magic(b"mhyp");
    b.push_u32_le(0x6c);
    let mhyp_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(2); // title + SPL pref
    b.push_u32_le(0); // type-5 playlists carry no mhip entries on write
    b.push_u8(0);
    b.push_zeros(3);
    b.push_u32_le(MAC_2009_JAN_01);
    b.push_u64_le(0x11223344_55667788);
    b.push_zeros(6);
    b.push_u16_le(0);
    b.push_u32_le(0);
    b.push_zeros(0x50 - 0x30);
    b.push_u16_le(6); // mhsd5_type, read by libgpod at mhyp+0x50
    b.push_u16_le(6); // writer duplicates the subtype at mhyp+0x52
    b.push_zeros(0x6c - 0x54);
    assert_eq!(b.pos() - mhyp_start, 0x6c);

    push_mhod_string(&mut b, 1, true, "Purchased");
    push_mhod_splpref(&mut b);

    b.patch_u32_le(mhyp_total_pos, (b.pos() - mhyp_start) as u32);
    b.patch_u32_le(mhsd5_total_pos, (b.pos() - mhsd5_start) as u32);

    b.build()
}

fn push_mhod_splpref(b: &mut Builder) {
    b.push_magic(b"mhod");
    b.push_u32_le(24);
    b.push_u32_le(38);
    b.push_u32_le(50);
    b.push_zeros(8);
    b.push_u8(1); // live_update
    b.push_u8(1); // check_rules
    b.push_u8(0); // check_limits
    b.push_u8(1); // limit_type = songs
    b.push_u8(2); // limit_sort raw
    b.push_zeros(3);
    b.push_u32_le(25); // limit_value
    b.push_u8(1); // match_checked_only
    b.push_u8(0); // limitsort_opposite
}

fn build_otg_playlist(entries: &[u32], header_len: u32, entry_len: u32, reversed: bool) -> Vec<u8> {
    let mut data = Vec::new();
    if reversed {
        data.extend_from_slice(b"ophm");
        data.extend_from_slice(&header_len.to_be_bytes());
        data.extend_from_slice(&entry_len.to_be_bytes());
        data.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        data.extend_from_slice(&0u32.to_be_bytes());
    } else {
        data.extend_from_slice(b"mhpo");
        data.extend_from_slice(&header_len.to_le_bytes());
        data.extend_from_slice(&entry_len.to_le_bytes());
        data.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
    }
    data.resize(header_len as usize, 0);

    for entry in entries {
        let start = data.len();
        if reversed {
            data.extend_from_slice(&entry.to_be_bytes());
        } else {
            data.extend_from_slice(&entry.to_le_bytes());
        }
        data.resize(start + entry_len as usize, 0xaa);
    }
    data
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

fn parsed_db() -> ItunesDb {
    ItunesDb::parse(&build_test_db()).expect("build_test_db should parse without error")
}

#[test]
fn db_top_level_fields() {
    let db = parsed_db();
    assert_eq!(db.version, 19);
    assert_eq!(db.id, 0x0102030405060708);
    assert_eq!(db.tz_offset, 3600);
    assert_eq!(db.tracks.len(), 1);
    assert_eq!(db.playlists.len(), 2);
    assert_eq!(db.mhsd5_playlists.len(), 0);
    assert_eq!(db.tracks_number(), 1);
    assert_eq!(db.playlists_number(), 2);
    assert_eq!(db.mhsd5_playlists_number(), 0);
    assert_eq!(db.tracks_number_nontransferred(), 0);
}

#[test]
fn parses_mhsd5_playlists_separately() {
    let db = ItunesDb::parse(&build_mhsd5_db()).expect("mhsd5 fixture should parse");

    assert_eq!(db.playlists_number(), 0);
    assert_eq!(db.mhsd5_playlists_number(), 1);
    assert!(db.mhsd5_playlist_by_index(1).is_none());

    let pl = db.mhsd5_playlist_by_index(0).unwrap();
    assert_eq!(pl.name, "Purchased");
    assert_eq!(pl.id, 0x11223344_55667788);
    assert_eq!(pl.track_ids, Vec::<u32>::new());
    assert_eq!(pl.mhsd5_type, Some(6));
    assert!(pl.is_spl);

    let pref = pl.spl_pref.as_ref().unwrap();
    assert!(pref.live_update);
    assert!(pref.check_rules);
    assert!(!pref.check_limits);
    assert!(pref.match_checked_only);
    assert_eq!(pref.limit_value, 25);
}

#[test]
fn add_otg_playlist_appends_named_playlist() {
    let mut db = sorting_test_db();
    let otg = build_otg_playlist(&[2, 0], 0x18, 0x08, false);

    assert!(db
        .add_otg_playlist(&otg, Some("OTG Playlist 1"))
        .expect("OTG playlist should parse"));

    assert_eq!(db.playlists_number(), 2);
    let pl = db.playlist_by_index(1).unwrap();
    assert_eq!(pl.name, "OTG Playlist 1");
    assert_eq!(pl.track_ids, vec![3, 1]);
    assert!(!pl.is_master);
    assert!(!pl.is_spl);
    assert_eq!(pl.sort_order, 1);
    assert_ne!(pl.id, 0);
}

#[test]
fn add_otg_playlist_accepts_reversed_endianness_and_default_name() {
    let mut db = sorting_test_db();
    let otg = build_otg_playlist(&[1], 0x14, 0x04, true);

    assert!(db
        .add_otg_playlist(&otg, None)
        .expect("reversed OTG playlist should parse"));

    let pl = db.playlist_by_index(1).unwrap();
    assert_eq!(pl.name, "OTG Playlist");
    assert_eq!(pl.track_ids, vec![2]);
}

#[test]
fn add_otg_playlist_empty_file_adds_nothing() {
    let mut db = sorting_test_db();
    let otg = build_otg_playlist(&[], 0x14, 0x04, false);

    assert!(!db
        .add_otg_playlist(&otg, Some("Empty OTG"))
        .expect("empty OTG playlist should parse"));

    assert_eq!(db.playlists_number(), 1);
}

#[test]
fn add_otg_playlist_rejects_dangling_track_index() {
    let mut db = sorting_test_db();
    let otg = build_otg_playlist(&[3], 0x14, 0x04, false);

    assert!(db.add_otg_playlist(&otg, Some("Bad OTG")).is_err());
    assert_eq!(db.playlists_number(), 1);
}

#[test]
fn add_otg_playlist_rejects_short_header_and_entry() {
    let mut db = sorting_test_db();

    let short_header = build_otg_playlist(&[0], 0x10, 0x04, false);
    assert!(db.add_otg_playlist(&short_header, None).is_err());

    let short_entry = build_otg_playlist(&[0], 0x14, 0x03, false);
    assert!(db.add_otg_playlist(&short_entry, None).is_err());
}

#[test]
fn track_numeric_fields() {
    let t = &parsed_db().tracks[0];

    assert_eq!(t.id, 1);
    assert_eq!(t.rating, 60);
    assert_eq!(t.play_count, 5);
    assert_eq!(t.play_count2, 5);
    assert_eq!(t.bpm, 128);
    assert_eq!(t.sample_rate, 44100);
    assert_eq!(t.duration_ms, 210_000);
    assert_eq!(t.bitrate, 128_000);
    assert_eq!(t.year, 2005);
    assert_eq!(t.track_number, 1);
    assert_eq!(t.track_count, 10);
    assert_eq!(t.disc_number, 1);
    assert_eq!(t.disc_count, 1);
    assert_eq!(t.size, 3_000_000);
    assert_eq!(t.dbid, 0xABCDEF01_23456789);
    assert_eq!(t.app_rating, 60);
}

#[test]
fn track_checked_inversion() {
    // The binary stores 0 = checked; Rust should expose this as `true`.
    assert!(parsed_db().tracks[0].checked);
}

#[test]
fn parsed_track_is_marked_transferred() {
    // libgpod marks tracks read from an iTunesDB as already present on-device.
    assert!(parsed_db().tracks[0].transferred);
}

#[test]
fn track_visible_flag() {
    assert!(parsed_db().tracks[0].visible);
}

#[test]
fn track_timestamps() {
    let t = &parsed_db().tracks[0];
    assert_eq!(t.time_added, UNIX_2009_JAN_01);
    assert_eq!(t.time_modified, UNIX_2009_JAN_01);
    assert_eq!(t.time_played, UNIX_2009_JAN_01);
    assert_eq!(t.time_released, UNIX_2009_JAN_01);
}

#[test]
fn track_utf8_title() {
    assert_eq!(parsed_db().tracks[0].title.as_deref(), Some("Test Song"));
}

#[test]
fn track_utf16_artist() {
    assert_eq!(parsed_db().tracks[0].artist.as_deref(), Some("Test Artist"));
}

#[test]
fn track_unset_string_fields_are_none() {
    let t = &parsed_db().tracks[0];
    assert!(t.album.is_none());
    assert!(t.composer.is_none());
    assert!(t.genre.is_none());
    assert!(t.comment.is_none());
}

#[test]
fn master_playlist() {
    let db = parsed_db();
    let master = db
        .playlists
        .iter()
        .find(|p| p.is_master)
        .expect("master playlist not found");

    assert_eq!(master.name, "Master-PL");
    assert!(!master.is_podcast);
    assert_eq!(master.id, 0xAABBCCDD_00001111);
    assert_eq!(master.timestamp, UNIX_2009_JAN_01);
    assert_eq!(master.track_ids, vec![1]);
}

#[test]
fn named_playlist() {
    let db = parsed_db();
    let pl = db
        .playlists
        .iter()
        .find(|p| !p.is_master)
        .expect("named playlist not found");

    assert_eq!(pl.name, "My Playlist");
    assert!(!pl.is_podcast);
    assert_eq!(pl.id, 0x11223344_55667788);
    assert_eq!(pl.sort_order, 1);
    assert_eq!(pl.track_ids, vec![1]);
}

#[test]
fn playlist_ordering_by_position() {
    // Both playlists in the synthetic db contain only track 1.
    // This test verifies the sort-by-position logic by re-building a variant
    // with two mhip entries in reverse position order and confirming the parser
    // produces ascending output.
    //
    // We re-use the helpers to build a standalone mhyp section wrapped in a
    // minimal mhbd that has 2 tracks and 1 playlist with mhip entries in
    // position order [1, 0] on disk (reversed) → expected output [1, 2].
    //
    // Track IDs and positions:   disk order: (id=2, pos=1) then (id=1, pos=0)
    //                            expected track_ids: [1, 2]  (sorted ascending by pos)
    let mut b = Builder::new();

    // mhbd header
    b.push_magic(b"mhbd");
    b.push_u32_le(0x70); // header_len
    b.push_u32_le(0);
    b.push_u32_le(0);
    b.push_u32_le(19); // version
    b.push_u32_le(2); // mhsd_count
    b.push_u64_le(0);
    b.push_zeros(76);
    b.push_i32_le(0); // tz_offset

    // mhsd type 1 (empty track list with 2 stub tracks)
    let ms1_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let ms1_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(1);

    b.push_magic(b"mhlt");
    b.push_u32_le(12);
    b.push_u32_le(2); // 2 tracks

    // track id=1 (minimal 0x9c header, 0 mhods)
    let mit1 = b.pos();
    b.push_magic(b"mhit");
    b.push_u32_le(0x9c);
    let mit1_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(0); // mhod_count
    b.push_u32_le(1); // id
    b.push_zeros(0x9c - 16); // pad to header_len
    b.patch_u32_le(mit1_total, (b.pos() - mit1) as u32);

    // track id=2 (minimal 0x9c header, 0 mhods)
    let mit2 = b.pos();
    b.push_magic(b"mhit");
    b.push_u32_le(0x9c);
    let mit2_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(0); // mhod_count
    b.push_u32_le(2); // id
    b.push_zeros(0x9c - 16);
    b.patch_u32_le(mit2_total, (b.pos() - mit2) as u32);

    b.patch_u32_le(ms1_total, (b.pos() - ms1_start) as u32);

    // mhsd type 2 (1 playlist with 2 mhip entries in reversed position order)
    let ms2_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let ms2_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(2);

    b.push_magic(b"mhlp");
    b.push_u32_le(12);
    b.push_u32_le(1); // 1 playlist

    let mhy_start = b.pos();
    b.push_magic(b"mhyp");
    b.push_u32_le(48);
    let mhy_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(0); // mhod_count
    b.push_u32_le(2); // mhip_count
    b.push_u8(0); // pl_type = 0
    b.push_zeros(3);
    b.push_u32_le(0); // timestamp
    b.push_u64_le(0); // id
    b.push_zeros(6);
    b.push_u16_le(0);
    b.push_u32_le(0);

    // Disk order: (id=2, pos=1) first, then (id=1, pos=0)
    // After ascending sort the parser should output [1, 2].
    push_mhip(&mut b, 2, 1);
    push_mhip(&mut b, 1, 0);

    b.patch_u32_le(mhy_total, (b.pos() - mhy_start) as u32);
    b.patch_u32_le(ms2_total, (b.pos() - ms2_start) as u32);

    let data = b.build();
    let db = ItunesDb::parse(&data).expect("ordering test db should parse");
    assert_eq!(db.playlists[0].track_ids, vec![1, 2]);
}

// ---------------------------------------------------------------------------
// Sorting / lookup tests
// ---------------------------------------------------------------------------
//
// Three tracks with distinct values for every sortable field, plus one
// playlist referencing all three.
//
//  id | title    | artist | play_count | rating | time_added (unix) | time_played (unix)
//  ---+----------+--------+------------+--------+-------------------+-------------------
//   1 | "Banana" | "Zara" |     5      |  40    |       100         |       200
//   2 | "Apple"  | "Bob"  |    10      |  80    |       300         |       100
//   3 | "Cherry" | "Mia"  |     1      |  20    |       200         |       300

/// Emit one minimal mhit header (0x9c bytes) with specified field values,
/// followed by MHOD entries for title (UTF-8) and artist (UTF-16 LE).
#[allow(clippy::too_many_arguments)]
fn push_mhit_with_fields(
    b: &mut Builder,
    id: u32,
    title: &str,
    artist: &str,
    play_count: u32,
    rating: u8,
    time_added_unix: i64,
    time_played_unix: i64,
) {
    let mac_added = (time_added_unix + MAC_EPOCH_DIFF as i64) as u32;
    let mac_played = (time_played_unix + MAC_EPOCH_DIFF as i64) as u32;
    let mhit_start = b.pos();
    b.push_magic(b"mhit");
    b.push_u32_le(0x9c); // +0x04 header_len
    let total_pos = b.pos();
    b.push_u32_le(0); // +0x08 total_len — backfilled
    b.push_u32_le(2); // +0x0c mhod_count
    b.push_u32_le(id); // +0x10 id
    b.push_u32_le(1); // +0x14 visible
    b.push_u32_le(0); // +0x18 filetype_marker
    b.push_zeros(2); // +0x1c padding
    b.push_u8(0); // +0x1e compilation
    b.push_u8(rating); // +0x1f rating
    b.push_u32_le(0); // +0x20 time_modified
    b.push_u32_le(0); // +0x24 size
    b.push_u32_le(0); // +0x28 duration_ms
    b.push_u32_le(0); // +0x2c track_number
    b.push_u32_le(0); // +0x30 track_count
    b.push_u32_le(0); // +0x34 year
    b.push_u32_le(0); // +0x38 bitrate
    b.push_u32_le(0); // +0x3c sr_packed
    b.push_i32_le(0); // +0x40 volume
    b.push_u32_le(0); // +0x44 start_time_ms
    b.push_u32_le(0); // +0x48 stop_time_ms
    b.push_u32_le(0); // +0x4c sound_check
    b.push_u32_le(play_count); // +0x50 play_count
    b.push_u32_le(0); // +0x54 play_count2
    b.push_u32_le(mac_played); // +0x58 time_played
    b.push_u32_le(0); // +0x5c disc_number
    b.push_u32_le(0); // +0x60 disc_count
    b.push_u32_le(0); // +0x64 drm_user_id
    b.push_u32_le(mac_added); // +0x68 time_added
    b.push_u32_le(0); // +0x6c bookmark_time_ms
    b.push_u64_le(0); // +0x70 dbid
    b.push_u8(0); // +0x78 checked
    b.push_u8(0); // +0x79 app_rating
    b.push_u16_le(0); // +0x7a bpm
    b.push_u16_le(0); // +0x7c artwork_count
    b.push_zeros(2); // +0x7e padding
    b.push_u32_le(0); // +0x80 artwork_size
    b.push_zeros(4); // +0x84 padding
    b.push_f32_le(0.0); // +0x88 sample_rate2
    b.push_u32_le(0); // +0x8c time_released
    b.push_zeros(2); // +0x90 padding
    b.push_u16_le(0); // +0x92 explicit_flag
    b.push_zeros(8); // +0x94..+0x9b padding to header_len
    assert_eq!(b.pos() - mhit_start, 0x9c);

    push_mhod_string(b, 1, true, title); // MHOD_TITLE, UTF-8
    push_mhod_string(b, 4, false, artist); // MHOD_ARTIST, UTF-16 LE
    b.patch_u32_le(total_pos, (b.pos() - mhit_start) as u32);
}

fn build_sorting_test_db() -> Vec<u8> {
    let mut b = Builder::new();

    // mhbd header
    b.push_magic(b"mhbd");
    b.push_u32_le(0x70);
    b.push_u32_le(0);
    b.push_u32_le(0);
    b.push_u32_le(19);
    b.push_u32_le(2); // mhsd_count
    b.push_u64_le(0);
    b.push_zeros(76);
    b.push_i32_le(0);

    // mhsd type 1 — 3 tracks
    let ms1_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let ms1_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(1);
    b.push_magic(b"mhlt");
    b.push_u32_le(12);
    b.push_u32_le(3);

    push_mhit_with_fields(&mut b, 1, "Banana", "Zara", 5, 40, 100, 200);
    push_mhit_with_fields(&mut b, 2, "Apple", "Bob", 10, 80, 300, 100);
    push_mhit_with_fields(&mut b, 3, "Cherry", "Mia", 1, 20, 200, 300);

    b.patch_u32_le(ms1_total, (b.pos() - ms1_start) as u32);

    // mhsd type 2 — 1 playlist referencing all 3 tracks
    let ms2_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let ms2_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(2);
    b.push_magic(b"mhlp");
    b.push_u32_le(12);
    b.push_u32_le(1);

    let mhy_start = b.pos();
    b.push_magic(b"mhyp");
    b.push_u32_le(48);
    let mhy_total = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(0); // mhod_count
    b.push_u32_le(3); // mhip_count
    b.push_u8(0); // pl_type = 0
    b.push_zeros(3);
    b.push_u32_le(0);
    b.push_u64_le(1);
    b.push_zeros(6);
    b.push_u16_le(0);
    b.push_u32_le(0);

    push_mhip(&mut b, 1, 0);
    push_mhip(&mut b, 2, 1);
    push_mhip(&mut b, 3, 2);

    b.patch_u32_le(mhy_total, (b.pos() - mhy_start) as u32);
    b.patch_u32_le(ms2_total, (b.pos() - ms2_start) as u32);

    b.build()
}

fn sorting_test_db() -> ItunesDb {
    ItunesDb::parse(&build_sorting_test_db()).expect("sorting_test_db should parse")
}

#[test]
fn track_by_id_found() {
    let db = sorting_test_db();
    let t = db.track_by_id(2).expect("track 2 should be found");
    assert_eq!(t.id, 2);
    assert_eq!(t.title.as_deref(), Some("Apple"));
}

#[test]
fn track_by_id_not_found() {
    let db = sorting_test_db();
    assert!(db.track_by_id(99).is_none());
}

#[test]
fn track_id_map_contains_all_tracks() {
    let db = sorting_test_db();
    let map = db.track_id_map();
    assert_eq!(map.len(), 3);
    assert_eq!(map[&1].title.as_deref(), Some("Banana"));
    assert_eq!(map[&2].title.as_deref(), Some("Apple"));
    assert_eq!(map[&3].title.as_deref(), Some("Cherry"));
}

fn sorted_ids(db: &ItunesDb, order: SortOrder) -> Vec<u32> {
    let pl = &db.playlists[0];
    db.sorted_playlist_tracks(pl, order)
        .iter()
        .map(|t| t.id)
        .collect()
}

#[test]
fn sort_by_title() {
    // "Apple" < "Banana" < "Cherry"  →  ids [2, 1, 3]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::Title),
        vec![2, 1, 3]
    );
}

#[test]
fn sort_by_artist() {
    // "Bob" < "Mia" < "Zara"  →  ids [2, 3, 1]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::Artist),
        vec![2, 3, 1]
    );
}

#[test]
fn sort_by_most_recently_added() {
    // time_added: id1=100, id2=300, id3=200  →  desc: [2(300), 3(200), 1(100)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::MostRecentlyAdded),
        vec![2, 3, 1]
    );
}

#[test]
fn sort_by_least_recently_added() {
    // asc time_added: [1(100), 3(200), 2(300)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::LeastRecentlyAdded),
        vec![1, 3, 2]
    );
}

#[test]
fn sort_by_most_often_played() {
    // play_count: id1=5, id2=10, id3=1  →  desc: [2(10), 1(5), 3(1)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::MostOftenPlayed),
        vec![2, 1, 3]
    );
}

#[test]
fn sort_by_least_often_played() {
    // asc play_count: [3(1), 1(5), 2(10)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::LeastOftenPlayed),
        vec![3, 1, 2]
    );
}

#[test]
fn sort_by_most_recently_played() {
    // time_played: id1=200, id2=100, id3=300  →  desc: [3(300), 1(200), 2(100)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::MostRecentlyPlayed),
        vec![3, 1, 2]
    );
}

#[test]
fn sort_by_least_recently_played() {
    // asc time_played: [2(100), 1(200), 3(300)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::LeastRecentlyPlayed),
        vec![2, 1, 3]
    );
}

#[test]
fn sort_by_highest_rating() {
    // rating: id1=40, id2=80, id3=20  →  desc: [2(80), 1(40), 3(20)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::HighestRating),
        vec![2, 1, 3]
    );
}

#[test]
fn sort_by_lowest_rating() {
    // asc rating: [3(20), 1(40), 2(80)]
    assert_eq!(
        sorted_ids(&sorting_test_db(), SortOrder::LowestRating),
        vec![3, 1, 2]
    );
}

// ---------------------------------------------------------------------------
// iTunesCDB compressed-file tests
// ---------------------------------------------------------------------------
//
// Ports `itdb_zlib_check_decompress_fimp` (inflate path) from itdb_zlib.c.
//
// An iTunesCDB has the same mhbd structure but the mhbd header must be at
// least 0xa9 bytes (so offset 0xa8 is reachable) and everything after the
// header is zlib-compressed.
//
// We build a variant of the main test database that uses a 0xb0-byte mhbd
// header (header_len = 0xb0, giving 7 bytes of slack past the 0xa9 minimum).
// Byte 0xa8 = 1 signals compression; offsets 8–11 hold the total file size
// including the compressed payload (matching the C cSize field).

/// Build the same database as `build_test_db` but with an extended 0xb0-byte
/// mhbd header.  mhsd sections start at 0xb0; bytes 0x70–0xaf are zero padding.
fn build_extended_header_test_db() -> Vec<u8> {
    const HEADER_LEN: u32 = 0xb0; // 176 bytes — larger than the 0xa9 minimum
    let mut b = Builder::new();

    // mhbd header (0xb0 bytes)
    b.push_magic(b"mhbd");
    b.push_u32_le(HEADER_LEN); // +0x04 header_len
    b.push_u32_le(0); // +0x08 total_len (unused by parser; 0 is fine)
    b.push_u32_le(0); // +0x0c padding
    b.push_u32_le(19); // +0x10 version
    b.push_u32_le(2); // +0x14 mhsd_count
    b.push_u64_le(0x0102030405060708); // +0x18 id
                                       // pad 0x20 → 0x6c (76 bytes)
    b.push_zeros(76);
    b.push_i32_le(3600); // +0x6c tz_offset = UTC+1
                         // pad 0x70 → 0xb0 (64 bytes, includes offset 0xa8 which stays 0 here)
    b.push_zeros(64);
    assert_eq!(b.pos(), HEADER_LEN as usize);

    // mhsd type 1 (track list) — starts at 0xb0
    let mhsd1_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let mhsd1_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(1);

    b.push_magic(b"mhlt");
    b.push_u32_le(12);
    b.push_u32_le(1); // 1 track

    let mhit_start = b.pos();
    b.push_magic(b"mhit");
    b.push_u32_le(0x9c);
    let mhit_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(2); // mhod_count
    b.push_u32_le(1); // id
    b.push_u32_le(1); // visible
    b.push_u32_le(0); // filetype_marker
    b.push_zeros(2);
    b.push_u8(0); // compilation
    b.push_u8(60); // rating
    b.push_u32_le(MAC_2009_JAN_01); // time_modified
    b.push_u32_le(3_000_000); // size
    b.push_u32_le(210_000); // duration_ms
    b.push_u32_le(1); // track_number
    b.push_u32_le(10); // track_count
    b.push_u32_le(2005); // year
    b.push_u32_le(128_000); // bitrate
    b.push_u32_le(44100u32 << 16); // sr_packed
    b.push_i32_le(0); // volume
    b.push_u32_le(0); // start_time_ms
    b.push_u32_le(0); // stop_time_ms
    b.push_u32_le(0); // sound_check
    b.push_u32_le(5); // play_count
    b.push_u32_le(5); // play_count2
    b.push_u32_le(MAC_2009_JAN_01); // time_played
    b.push_u32_le(1); // disc_number
    b.push_u32_le(1); // disc_count
    b.push_u32_le(0); // drm_user_id
    b.push_u32_le(MAC_2009_JAN_01); // time_added
    b.push_u32_le(0); // bookmark_time_ms
    b.push_u64_le(0xABCDEF01_23456789); // dbid
    b.push_u8(0); // checked (0 → true)
    b.push_u8(60); // app_rating
    b.push_u16_le(128); // bpm
    b.push_u16_le(0); // artwork_count
    b.push_zeros(2);
    b.push_u32_le(0); // artwork_size
    b.push_zeros(4);
    b.push_f32_le(44100.0f32); // sample_rate2
    b.push_u32_le(MAC_2009_JAN_01); // time_released
    b.push_zeros(2);
    b.push_u16_le(0); // explicit_flag
    b.push_zeros(8); // pad to header_len
    assert_eq!(b.pos() - mhit_start, 0x9c);

    push_mhod_string(&mut b, 1, true, "Test Song");
    push_mhod_string(&mut b, 4, false, "Test Artist");
    b.patch_u32_le(mhit_total_pos, (b.pos() - mhit_start) as u32);

    b.patch_u32_le(mhsd1_total_pos, (b.pos() - mhsd1_start) as u32);

    // mhsd type 2 (playlist section)
    let mhsd2_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let mhsd2_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(2);

    b.push_magic(b"mhlp");
    b.push_u32_le(12);
    b.push_u32_le(1); // 1 playlist

    let mhyp_start = b.pos();
    b.push_magic(b"mhyp");
    b.push_u32_le(48);
    let mhyp_total_pos = b.pos();
    b.push_u32_le(0);
    b.push_u32_le(0); // mhod_count
    b.push_u32_le(1); // mhip_count
    b.push_u8(1); // pl_type = 1 (master)
    b.push_zeros(3);
    b.push_u32_le(0);
    b.push_u64_le(0xAABBCCDD_00001111);
    b.push_zeros(6);
    b.push_u16_le(0);
    b.push_u32_le(0);
    assert_eq!(b.pos() - mhyp_start, 48);
    push_mhip(&mut b, 1, 0);
    b.patch_u32_le(mhyp_total_pos, (b.pos() - mhyp_start) as u32);

    b.patch_u32_le(mhsd2_total_pos, (b.pos() - mhsd2_start) as u32);

    b.build()
}

/// Compress `payload` as RFC 1950 zlib (matching `deflateInit` / `compress2` in the C code).
fn zlib_compress(payload: &[u8]) -> Vec<u8> {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(payload).unwrap();
    enc.finish().unwrap()
}

/// Wrap `build_extended_header_test_db()` in an iTunesCDB envelope:
/// header (0xb0 bytes, flag set) + zlib-compressed mhsd payload.
fn build_compressed_cdb() -> Vec<u8> {
    const HEADER_SIZE: usize = 0xb0;
    let uncompressed = build_extended_header_test_db();
    let header = &uncompressed[..HEADER_SIZE];
    let payload = &uncompressed[HEADER_SIZE..];
    let compressed = zlib_compress(payload);
    let total_size = HEADER_SIZE + compressed.len();

    let mut cdb = header.to_vec();
    // Patch total_size (cSize in the C code) into the mhbd header at offset 8.
    cdb[8..12].copy_from_slice(&(total_size as u32).to_le_bytes());
    // Set compression flag at offset 0xa8.
    cdb[0xa8] = 1;
    cdb.extend_from_slice(&compressed);
    cdb
}

#[test]
fn compressed_cdb_auto_decompresses() {
    // ItunesDb::parse should transparently inflate the payload and produce the
    // same fields as the equivalent uncompressed database.
    let plain = ItunesDb::parse(&build_extended_header_test_db())
        .expect("extended-header uncompressed should parse");
    let cdb = ItunesDb::parse(&build_compressed_cdb()).expect("compressed CDB should parse");

    assert_eq!(cdb.version, plain.version);
    assert_eq!(cdb.id, plain.id);
    assert_eq!(cdb.tz_offset, plain.tz_offset);
    assert_eq!(cdb.tracks.len(), plain.tracks.len());
    assert_eq!(cdb.tracks[0].title, plain.tracks[0].title);
    assert_eq!(cdb.tracks[0].artist, plain.tracks[0].artist);
    assert_eq!(cdb.tracks[0].rating, plain.tracks[0].rating);
    assert_eq!(cdb.playlists.len(), plain.playlists.len());
    assert!(cdb.playlists[0].is_master);
}

#[test]
fn compressed_cdb_correct_field_values() {
    // Spot-check that parsing a compressed CDB yields expected constant values
    // (mirrors db_top_level_fields / track_numeric_fields for the uncompressed path).
    let db = ItunesDb::parse(&build_compressed_cdb()).expect("compressed CDB should parse");
    assert_eq!(db.version, 19);
    assert_eq!(db.id, 0x0102030405060708);
    assert_eq!(db.tz_offset, 3600);
    assert_eq!(db.tracks[0].rating, 60);
    assert_eq!(db.tracks[0].sample_rate, 44100);
    assert_eq!(db.tracks[0].duration_ms, 210_000);
    assert_eq!(db.tracks[0].title.as_deref(), Some("Test Song"));
    assert_eq!(db.tracks[0].artist.as_deref(), Some("Test Artist"));
}

#[test]
fn uncompressed_flag_zero_passes_through() {
    // flag byte 0xa8 == 0 → no decompression, parse succeeds normally.
    let data = build_extended_header_test_db();
    assert_eq!(
        data[0xa8], 0,
        "flag should be 0 in the plain extended-header binary"
    );
    let db = ItunesDb::parse(&data).expect("flag=0 should parse without decompression");
    assert_eq!(db.id, 0x0102030405060708);
}
