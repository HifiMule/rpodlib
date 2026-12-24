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

//! Golden tests for smart playlist (SPL) parsing and Play Counts merging.
//!
//! SPL tests build synthetic mhyd entries containing MHOD type 50 (pref) and
//! type 51 (rules) and verify that the Rust parser produces the expected structs.
//!
//! PlayCounts tests verify the mhdp binary parser and positional merge logic.

use rpodlib::{
    itunesdb::Track,
    playcounts::{merge_playcounts, parse_itunesstats, parse_play_counts, PlayCount},
    ItunesDb, LimitSort, LimitType, Playlist, SplAction, SplActionType, SplField, SplFieldType,
    SplMatch, SplPref, SplRule, SplRuleValue, SplRules,
};

// ---------------------------------------------------------------------------
// Builder (mirrors the one in itunesdb_golden.rs)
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
    fn push_u32_be(&mut self, v: u32) {
        self.push_bytes(&v.to_be_bytes());
    }
    fn push_u64_le(&mut self, v: u64) {
        self.push_bytes(&v.to_le_bytes());
    }
    fn push_u64_be(&mut self, v: u64) {
        self.push_bytes(&v.to_be_bytes());
    }
    fn push_i64_be(&mut self, v: i64) {
        self.push_bytes(&v.to_be_bytes());
    }
    fn push_i32_le(&mut self, v: i32) {
        self.push_bytes(&v.to_le_bytes());
    }
    fn push_zeros(&mut self, n: usize) {
        self.0.extend(std::iter::repeat_n(0u8, n));
    }
    fn patch_u32_le(&mut self, pos: usize, v: u32) {
        self.0[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn build(self) -> Vec<u8> {
        self.0
    }
}

const MAC_EPOCH_DIFF: u32 = 2_082_844_800;

// ---------------------------------------------------------------------------
// MHOD 50 (SPL pref) builder
//
// Layout after the 24-byte MHOD header:
//   +0   liveupdate        u8
//   +1   checkrules        u8
//   +2   checklimits       u8
//   +3   limittype         u8
//   +4   limitsort         u8
//   +5..+7  padding
//   +8   limitvalue        u32 LE
//   +12  matchcheckedonly  u8
//   +13  limitsort_opposite u8  (if non-zero → set high bit of limitsort)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn push_mhod_splpref(
    b: &mut Builder,
    live_update: bool,
    check_rules: bool,
    check_limits: bool,
    limit_type: u8,
    limit_sort_raw: u8,
    limit_value: u32,
    match_checked_only: bool,
    limitsort_opposite: bool,
) {
    let payload_len = 14usize;
    let total_len = (24 + payload_len) as u32;
    b.push_magic(b"mhod");
    b.push_u32_le(24); // header_len
    b.push_u32_le(total_len); // total_len
    b.push_u32_le(50); // MHOD_SPLPREF
    b.push_zeros(8); // header padding
                     // payload
    b.push_u8(live_update as u8);
    b.push_u8(check_rules as u8);
    b.push_u8(check_limits as u8);
    b.push_u8(limit_type);
    b.push_u8(limit_sort_raw);
    b.push_zeros(3); // padding +5..+7
    b.push_u32_le(limit_value);
    b.push_u8(match_checked_only as u8);
    b.push_u8(limitsort_opposite as u8);
}

// ---------------------------------------------------------------------------
// MHOD 51 (SPL rules) builder
//
// SLst block (big-endian):
//   "SLst" magic (4)
//   unk004       u32 BE
//   numrules     u32 BE
//   match_op     u32 BE
//   120 bytes padding (fixed 136-byte header)
// Each rule:
//   field        u32 BE
//   action       u32 BE
//   44 bytes padding
//   length       u32 BE (0x44 for numeric, byte count for string)
//   payload      length bytes
// ---------------------------------------------------------------------------

/// Emit an SPL numeric rule (INT / DATE / BOOLEAN / PLAYLIST / BINARY_AND).
/// `fromunits` is typically 1 for simple comparisons, 0 otherwise.
fn push_spl_numeric_rule(b: &mut Builder, field: u32, action: u32, fromvalue: u64, fromunits: u64) {
    b.push_u32_be(field);
    b.push_u32_be(action);
    b.push_zeros(44); // per-rule padding
    b.push_u32_be(0x44); // length = 68 bytes
                         // payload
    b.push_u64_be(fromvalue);
    b.push_i64_be(0); // fromdate
    b.push_u64_be(fromunits);
    b.push_u64_be(0); // tovalue
    b.push_i64_be(0); // todate
    b.push_u64_be(0); // tounits
    b.push_u32_be(0); // unk052
    b.push_u32_be(0); // unk056
    b.push_u32_be(0); // unk060
    b.push_u32_be(0); // unk064
    b.push_u32_be(0); // unk068
}

/// Emit an SPL string rule (STRING fields).  `text` is encoded as UTF-16 BE.
fn push_spl_string_rule(b: &mut Builder, field: u32, action: u32, text: &str) {
    let utf16_be: Vec<u8> = text.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
    let length = utf16_be.len() as u32;
    b.push_u32_be(field);
    b.push_u32_be(action);
    b.push_zeros(44);
    b.push_u32_be(length);
    b.push_bytes(&utf16_be);
}

/// Build and emit a complete MHOD 51 with an explicit rule count.
fn emit_mhod_splrules(
    b: &mut Builder,
    unk004: u32,
    match_op: u32,
    numrules: u32,
    rules_bytes: &[u8],
) {
    let slst_header_len = 136usize;
    let slst_total = slst_header_len + rules_bytes.len();
    let mhod_total = 24 + slst_total;

    b.push_magic(b"mhod");
    b.push_u32_le(24); // mhod header_len
    b.push_u32_le(mhod_total as u32); // mhod total_len
    b.push_u32_le(51); // MHOD_SPLRULES
    b.push_zeros(8); // header padding

    // SLst header (136 bytes, big-endian)
    b.push_magic(b"SLst"); // +0
    b.push_u32_be(unk004); // +4
    b.push_u32_be(numrules); // +8
    b.push_u32_be(match_op); // +12
    b.push_zeros(136 - 16); // +16..+135 padding
    b.push_bytes(rules_bytes);
}

// ---------------------------------------------------------------------------
// Minimal mhbd builder for SPL tests
//
// Produces: mhbd + mhsd(1,0 tracks) + mhsd(2,1 smart playlist)
// ---------------------------------------------------------------------------

fn build_spl_db(spl_mhod_count: u32, mhod_bytes: &[u8]) -> Vec<u8> {
    let mut b = Builder::new();

    // mhbd (0x70 bytes)
    b.push_magic(b"mhbd");
    b.push_u32_le(0x70); // header_len
    b.push_u32_le(0); // total_len (not used by parser)
    b.push_u32_le(0); // padding
    b.push_u32_le(19); // version
    b.push_u32_le(2); // mhsd_count
    b.push_u64_le(0x0102030405060708);
    b.push_zeros(76); // pad to +0x6c
    b.push_i32_le(0); // tz_offset

    // mhsd type 1 (empty track list)
    let mhsd1_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16); // header_len
    let mhsd1_total_pos = b.pos();
    b.push_u32_le(0); // backfilled
    b.push_u32_le(1); // type=1
    b.push_magic(b"mhlt");
    b.push_u32_le(12); // header_len
    b.push_u32_le(0); // track_count=0
    b.patch_u32_le(mhsd1_total_pos, (b.pos() - mhsd1_start) as u32);

    // mhsd type 2 (playlist section)
    let mhsd2_start = b.pos();
    b.push_magic(b"mhsd");
    b.push_u32_le(16);
    let mhsd2_total_pos = b.pos();
    b.push_u32_le(0); // backfilled
    b.push_u32_le(2); // type=2
    b.push_magic(b"mhlp");
    b.push_u32_le(12);
    b.push_u32_le(1); // playlist_count=1

    // mhyp (smart playlist, no mhip entries)
    let mhyp_start = b.pos();
    b.push_magic(b"mhyp");
    b.push_u32_le(48); // header_len
    let mhyp_total_pos = b.pos();
    b.push_u32_le(0); // backfilled
    b.push_u32_le(spl_mhod_count); // mhod_count
    b.push_u32_le(0); // mhip_count=0
    b.push_u8(0); // pl_type (not master)
    b.push_zeros(3);
    b.push_u32_le(0); // timestamp
    b.push_u64_le(0xDEAD_BEEF_1234_5678); // id
    b.push_zeros(6);
    b.push_u16_le(0); // podcast_flag
    b.push_u32_le(0); // sort_order
    assert_eq!(b.pos() - mhyp_start, 48);

    // Emit the caller-provided MHOD bytes
    b.push_bytes(mhod_bytes);

    b.patch_u32_le(mhyp_total_pos, (b.pos() - mhyp_start) as u32);
    b.patch_u32_le(mhsd2_total_pos, (b.pos() - mhsd2_start) as u32);

    b.build()
}

// ---------------------------------------------------------------------------
// SPL pref tests
// ---------------------------------------------------------------------------

#[test]
fn spl_pref_fields_parse_correctly() {
    let mut mhod_buf = Builder::new();
    push_mhod_splpref(
        &mut mhod_buf,
        true,  // live_update
        true,  // check_rules
        false, // check_limits
        0x03,  // limit_type = Songs
        0x17,  // limit_sort_raw = HighestRating
        25,    // limit_value
        false, // match_checked_only
        false, // limitsort_opposite
    );
    let data = build_spl_db(1, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("spl pref db should parse");

    assert_eq!(db.playlists.len(), 1);
    let pl = &db.playlists[0];
    assert!(pl.is_spl, "playlist with MHOD 50 must be marked is_spl");

    let pref = pl.spl_pref.as_ref().expect("spl_pref must be present");
    assert!(pref.live_update);
    assert!(pref.check_rules);
    assert!(!pref.check_limits);
    assert_eq!(pref.limit_type, LimitType::Songs);
    assert_eq!(pref.limit_sort, LimitSort::HighestRating);
    assert_eq!(pref.limit_value, 25);
    assert!(!pref.match_checked_only);
}

#[test]
fn spl_pref_limitsort_opposite_sets_high_bit() {
    let mut mhod_buf = Builder::new();
    // limitsort_raw = 0x17 (HighestRating), opposite flag set → 0x80000017 = LowestRating
    push_mhod_splpref(
        &mut mhod_buf,
        false,
        false,
        false,
        0x05,
        0x17,
        0,
        false,
        true,
    );
    let data = build_spl_db(1, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("should parse");
    let pref = db.playlists[0].spl_pref.as_ref().unwrap();
    assert_eq!(pref.limit_sort, LimitSort::LowestRating);
}

// ---------------------------------------------------------------------------
// SPL rules tests
// ---------------------------------------------------------------------------

#[test]
fn spl_rules_int_rule_parse() {
    // Rule: RATING (0x19) IS_GREATER_THAN (0x10) 60, fromunits=1
    let mut rules_buf = Builder::new();
    push_spl_numeric_rule(&mut rules_buf, 0x19, 0x0000_0010, 60, 1);
    let rules_bytes = rules_buf.build();

    let mut mhod_buf = Builder::new();
    emit_mhod_splrules(&mut mhod_buf, 0, 0, 1, &rules_bytes);
    let data = build_spl_db(1, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("should parse");

    let pl = &db.playlists[0];
    assert!(pl.is_spl);
    let rules = pl.spl_rules.as_ref().expect("spl_rules must be present");
    assert_eq!(rules.match_operator, SplMatch::And);
    assert_eq!(rules.rules.len(), 1);

    let rule = &rules.rules[0];
    assert_eq!(rule.field, SplField(0x19));
    assert_eq!(rule.action, SplAction(0x0000_0010));
    assert_eq!(rule.field.field_type(), SplFieldType::Int);

    let SplRuleValue::Numeric {
        fromvalue,
        fromunits,
        tovalue,
        ..
    } = &rule.value
    else {
        panic!("expected Numeric value");
    };
    assert_eq!(*fromvalue, 60);
    assert_eq!(*fromunits, 1);
    assert_eq!(*tovalue, 0);
}

#[test]
fn spl_rules_string_rule_parse() {
    // Rule: SONG_NAME (0x02) CONTAINS (0x01000002) "Rock"
    let mut rules_buf = Builder::new();
    push_spl_string_rule(&mut rules_buf, 0x02, 0x0100_0002, "Rock");
    let rules_bytes = rules_buf.build();

    let mut mhod_buf = Builder::new();
    emit_mhod_splrules(&mut mhod_buf, 0, 1, 1, &rules_bytes); // match_op=1 (OR)
    let data = build_spl_db(1, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("should parse");

    let pl = &db.playlists[0];
    let rules = pl.spl_rules.as_ref().expect("spl_rules must be present");
    assert_eq!(rules.match_operator, SplMatch::Or);
    assert_eq!(rules.rules.len(), 1);

    let rule = &rules.rules[0];
    assert_eq!(rule.field.field_type(), SplFieldType::String);
    let SplRuleValue::String(s) = &rule.value else {
        panic!("expected String value")
    };
    assert_eq!(s, "Rock");
}

#[test]
fn spl_rules_two_rules() {
    // Two rules: RATING >= 60 (int), ARTIST (0x04) IS "ABBA" (string)
    let mut rules_buf = Builder::new();
    push_spl_numeric_rule(&mut rules_buf, 0x19, 0x0000_0001, 60, 1); // IS_INT
    push_spl_string_rule(&mut rules_buf, 0x04, 0x0100_0001, "ABBA"); // IS_STRING
    let rules_bytes = rules_buf.build();

    let mut mhod_buf = Builder::new();
    emit_mhod_splrules(&mut mhod_buf, 0xCAFE, 0, 2, &rules_bytes);
    let data = build_spl_db(1, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("should parse");

    let rules = db.playlists[0].spl_rules.as_ref().unwrap();
    assert_eq!(rules.unk004, 0xCAFE);
    assert_eq!(rules.rules.len(), 2);
    assert_eq!(rules.rules[0].field, SplField(0x19));
    assert_eq!(rules.rules[1].field, SplField(0x04));
}

#[test]
fn spl_pref_and_rules_both_set_is_spl() {
    // Playlist with both MHOD 50 and MHOD 51 must have is_spl=true and both fields set.
    let mut rules_buf = Builder::new();
    push_spl_numeric_rule(&mut rules_buf, 0x16, 0x0000_0001, 0, 1); // PLAYCOUNT IS_INT 0

    let mut mhod_buf = Builder::new();
    push_mhod_splpref(
        &mut mhod_buf,
        true,
        true,
        false,
        0x03,
        0x02,
        10,
        false,
        false,
    );
    emit_mhod_splrules(&mut mhod_buf, 0, 0, 1, &rules_buf.build());
    let data = build_spl_db(2, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("should parse");

    let pl = &db.playlists[0];
    assert!(pl.is_spl);
    assert!(pl.spl_pref.is_some());
    assert!(pl.spl_rules.is_some());
}

#[test]
fn non_spl_playlist_has_is_spl_false() {
    // A playlist built without MHOD 50/51 must not be marked as SPL.
    let data = build_spl_db(0, &[]);
    let db = ItunesDb::parse(&data).expect("empty mhod list should parse");
    for pl in &db.playlists {
        assert!(!pl.is_spl, "playlist '{}' should not be SPL", pl.name);
    }
}

// ---------------------------------------------------------------------------
// SPL date rule conversion test
// ---------------------------------------------------------------------------

#[test]
fn spl_date_rule_mac_to_unix_conversion() {
    // DATE_ADDED (0x10) IS_INT (0x01) → absolute date → Mac-to-Unix conversion.
    // Use MAC_2009_JAN_01 as from_value; expect Unix 2009-01-01.
    const UNIX_2009: u64 = 1_230_768_000u64;
    const MAC_2009: u64 = UNIX_2009 + MAC_EPOCH_DIFF as u64;

    let mut rules_buf = Builder::new();
    push_spl_numeric_rule(&mut rules_buf, 0x10, 0x0000_0001, MAC_2009, 1);

    let mut mhod_buf = Builder::new();
    emit_mhod_splrules(&mut mhod_buf, 0, 0, 1, &rules_buf.build());
    let data = build_spl_db(1, &mhod_buf.build());
    let db = ItunesDb::parse(&data).expect("should parse");

    let rule = &db.playlists[0].spl_rules.as_ref().unwrap().rules[0];
    let SplRuleValue::Numeric { fromvalue, .. } = &rule.value else {
        panic!()
    };
    assert_eq!(
        *fromvalue, UNIX_2009,
        "Mac epoch must be converted to Unix epoch"
    );
}

// ---------------------------------------------------------------------------
// Play Counts binary parser tests
// ---------------------------------------------------------------------------

/// Build a minimal valid "Play Counts" binary (mhdp format).
/// header_length = 0x60, entry_length, 1 entry.
fn build_play_counts_binary(
    entry_length: u32,
    playcount: u32,
    mac_time_played: u32,
    bookmark_time: u32,
    rating: Option<u32>,
    skip_count: Option<u32>,
    mac_skip: Option<u32>,
) -> Vec<u8> {
    let mut b = Builder::new();
    // mhdp header (0x60 = 96 bytes)
    b.push_magic(b"mhdp");
    b.push_u32_le(0x60); // header_length
    b.push_u32_le(entry_length); // entry_length
    b.push_u32_le(1); // entry_num
    b.push_zeros(0x60 - 16); // pad to 0x60

    // Entry at offset 0x60
    b.push_u32_le(playcount); // +0
    b.push_u32_le(mac_time_played); // +4
    b.push_u32_le(bookmark_time); // +8
    if entry_length >= 0x10 {
        b.push_u32_le(rating.unwrap_or(0)); // +12
    }
    if entry_length >= 0x14 {
        b.push_u32_le(0); // pc_unk16
    }
    if entry_length >= 0x1c {
        b.push_u32_le(skip_count.unwrap_or(0)); // +20
        b.push_u32_le(mac_skip.unwrap_or(0)); // +24
        b.push_zeros(4); // pad to entry_length
    }
    // Pad remaining bytes to hit entry_length exactly.
    let entry_start = 0x60usize;
    let filled = b.pos() - entry_start;
    if (entry_length as usize) > filled {
        b.push_zeros(entry_length as usize - filled);
    }
    b.build()
}

/// Mac epoch → Unix epoch offset.
const MAC_EPOCH: u32 = 2_082_844_800;
/// 2009-01-01 00:00:00 UTC as Unix timestamp.
const UNIX_2009: i64 = 1_230_768_000;
/// Same as Mac timestamp.
const MAC_2009: u32 = UNIX_2009 as u32 + MAC_EPOCH;

#[test]
fn play_counts_basic_fields() {
    let data = build_play_counts_binary(0x0c, 3, MAC_2009, 0, None, None, None);
    let pcs = parse_play_counts(&data).expect("valid mhdp should parse");
    assert_eq!(pcs.len(), 1);
    assert_eq!(pcs[0].playcount, 3);
    assert_eq!(pcs[0].time_played, UNIX_2009);
    assert_eq!(pcs[0].bookmark_time, 0);
    assert_eq!(pcs[0].rating, None); // entry_length < 0x10
}

#[test]
fn play_counts_with_rating() {
    let data = build_play_counts_binary(0x10, 1, 0, 500, Some(80), None, None);
    let pcs = parse_play_counts(&data).expect("valid mhdp should parse");
    assert_eq!(pcs[0].rating, Some(80));
    assert_eq!(pcs[0].bookmark_time, 500);
}

#[test]
fn play_counts_with_skipcount() {
    let data = build_play_counts_binary(0x1c, 0, 0, 0, Some(0), Some(4), Some(MAC_2009));
    let pcs = parse_play_counts(&data).expect("valid mhdp should parse");
    assert_eq!(pcs[0].skip_count, 4);
    assert_eq!(pcs[0].last_skipped, UNIX_2009);
}

#[test]
fn play_counts_rejects_corrupt_magic() {
    let mut data = build_play_counts_binary(0x0c, 0, 0, 0, None, None, None);
    data[0] = b'X'; // corrupt magic
    assert!(parse_play_counts(&data).is_err());
}

#[test]
fn play_counts_big_endian_file() {
    // Build an equivalent file with big-endian "pdhm" magic.
    let mut data = build_play_counts_binary(0x0c, 5, MAC_2009, 0, None, None, None);
    // Swap the magic and flip the u32 byte order.
    data[0..4].copy_from_slice(b"pdhm");
    // Flip all u32 fields in the header (header_len at 4, entry_length at 8, entry_num at 12).
    for off in [4usize, 8, 12] {
        let le = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
        data[off..off + 4].copy_from_slice(&le.to_be_bytes());
    }
    // Flip the 3 u32 fields in the single entry (at 0x60).
    let entry_start = 0x60usize;
    for i in 0..3 {
        let off = entry_start + i * 4;
        let le = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
        data[off..off + 4].copy_from_slice(&le.to_be_bytes());
    }
    let pcs = parse_play_counts(&data).expect("big-endian mhdp should parse");
    assert_eq!(pcs[0].playcount, 5);
    assert_eq!(pcs[0].time_played, UNIX_2009);
}

// ---------------------------------------------------------------------------
// PlayCounts merge tests
// ---------------------------------------------------------------------------

fn make_track(id: u32, play_count: u32) -> Track {
    Track {
        id,
        play_count,
        ..Default::default()
    }
}

#[test]
fn merge_updates_play_count_and_recent() {
    let pc = vec![PlayCount {
        playcount: 4,
        time_played: 9999,
        ..Default::default()
    }];
    let mut tracks = vec![make_track(1, 10)];
    merge_playcounts(&mut tracks, pc);
    assert_eq!(tracks[0].play_count, 14);
    assert_eq!(tracks[0].recent_playcount, 4);
    assert_eq!(tracks[0].time_played, 9999);
}

#[test]
fn merge_zero_playcount_leaves_play_count_unchanged() {
    let pc = vec![PlayCount {
        playcount: 0,
        ..Default::default()
    }];
    let mut tracks = vec![make_track(1, 7)];
    merge_playcounts(&mut tracks, pc);
    assert_eq!(tracks[0].play_count, 7); // 7 + 0 = 7
    assert_eq!(tracks[0].recent_playcount, 0);
}

#[test]
fn merge_excess_playcounts_ignored() {
    let pc = vec![
        PlayCount {
            playcount: 1,
            ..Default::default()
        },
        PlayCount {
            playcount: 2,
            ..Default::default()
        }, // extra — no track for this
    ];
    let mut tracks = vec![make_track(1, 0)];
    merge_playcounts(&mut tracks, pc);
    assert_eq!(tracks[0].play_count, 1);
}

#[test]
fn merge_mark_unplayed_cleared_when_nonzero() {
    let pc = vec![PlayCount {
        playcount: 1,
        ..Default::default()
    }];
    let mut tracks = vec![Track {
        id: 1,
        mark_unplayed: false,
        ..Default::default()
    }];
    merge_playcounts(&mut tracks, pc);
    assert!(tracks[0].mark_unplayed);
}

#[test]
fn merge_rating_updates_app_rating() {
    let pc = vec![PlayCount {
        rating: Some(100),
        ..Default::default()
    }];
    let mut tracks = vec![Track {
        id: 1,
        rating: 40,
        ..Default::default()
    }];
    merge_playcounts(&mut tracks, pc);
    assert_eq!(tracks[0].rating, 100);
    assert_eq!(tracks[0].app_rating, 40);
}

// ---------------------------------------------------------------------------
// iTunesStats parser (Shuffle) test
// ---------------------------------------------------------------------------

#[test]
fn itunesstats_new_format_basic() {
    // New format: entry_num (u32 LE) at 0, seek starts at 8.
    // One entry: entry_length=32, bookmark=0, playcount=3, raw timestamp, skip=1.
    let entry_len: u32 = 32;
    let entry_num: u32 = 1;
    let mut data = Vec::new();
    data.extend_from_slice(&entry_num.to_le_bytes()); // offset 0
    data.extend_from_slice(&[0u8; 4]); // offset 4 (pad)
                                       // entry at offset 8:
    data.extend_from_slice(&entry_len.to_le_bytes()); // +0 entry_length
    data.extend_from_slice(&0u32.to_le_bytes()); // +4 bookmark_time
    data.extend_from_slice(&3u32.to_le_bytes()); // +8 playcount
    data.extend_from_slice(&MAC_2009.to_le_bytes()); // +12 time_played
    data.extend_from_slice(&1u32.to_le_bytes()); // +16 skip_count
    data.extend_from_slice(&0u32.to_le_bytes()); // +20 last_skipped
    data.extend_from_slice(&[0u8; 8]); // +24..+31 unknowns

    let pcs = parse_itunesstats(&data).expect("new iTunesStats should parse");
    assert_eq!(pcs.len(), 1);
    assert_eq!(pcs[0].playcount, 3);
    assert_eq!(pcs[0].time_played, i64::from(MAC_2009));
    assert_eq!(pcs[0].skip_count, 1);
}

// ---------------------------------------------------------------------------
// SplRule::eval unit tests — mirrors itdb_splr_eval() in itdb_playlist.c
// ---------------------------------------------------------------------------

fn str_rule(field: u32, action: u32, s: &str) -> SplRule {
    SplRule {
        field: SplField(field),
        action: SplAction(action),
        value: SplRuleValue::String(s.to_owned()),
    }
}

fn int_rule(field: u32, action: u32, from: u64, to: u64) -> SplRule {
    SplRule {
        field: SplField(field),
        action: SplAction(action),
        value: SplRuleValue::Numeric {
            fromvalue: from,
            fromdate: 0,
            fromunits: 0,
            tovalue: to,
            todate: 0,
            tounits: 0,
            unk052: 0,
            unk056: 0,
            unk060: 0,
            unk064: 0,
            unk068: 0,
        },
    }
}

fn date_rule_in_the_last(field: u32, action: u32, fromdate: i64, fromunits: u64) -> SplRule {
    SplRule {
        field: SplField(field),
        action: SplAction(action),
        value: SplRuleValue::Numeric {
            fromvalue: 0,
            fromdate,
            fromunits,
            tovalue: 0,
            todate: 0,
            tounits: 0,
            unk052: 0,
            unk056: 0,
            unk060: 0,
            unk064: 0,
            unk068: 0,
        },
    }
}

// SplAction::is_known — mirrors itdb_spl_action_known()
#[test]
fn spl_action_known_accepts_all_libgpod_action_codes() {
    let known = [
        0x00000001, // IS_INT
        0x00000010, // IS_GREATER_THAN
        0x00000040, // IS_LESS_THAN
        0x00000100, // IS_IN_THE_RANGE
        0x00000200, // IS_IN_THE_LAST
        0x00000400, // BINARY_AND
        0x00000800, // BINARY_UNKNOWN1, still recognised by libgpod
        0x01000001, // IS_STRING
        0x01000002, // CONTAINS
        0x01000004, // STARTS_WITH
        0x01000008, // ENDS_WITH
        0x02000001, // IS_NOT_INT
        0x02000010, // IS_NOT_GREATER_THAN
        0x02000040, // IS_NOT_LESS_THAN
        0x02000100, // IS_NOT_IN_THE_RANGE
        0x02000200, // IS_NOT_IN_THE_LAST
        0x02000400, // NOT_BINARY_AND
        0x02000800, // BINARY_UNKNOWN2, still recognised by libgpod
        0x03000001, // IS_NOT
        0x03000002, // DOES_NOT_CONTAIN
        0x03000004, // DOES_NOT_START_WITH
        0x03000008, // DOES_NOT_END_WITH
    ];

    for action in known {
        assert!(SplAction(action).is_known(), "action {action:#x}");
    }
}

#[test]
fn spl_action_known_rejects_unknown_action_codes() {
    assert!(!SplAction(0).is_known());
    assert!(!SplAction(0x0400_0001).is_known());
}

// String field (SONG_NAME = 0x02)
#[test]
fn eval_string_is() {
    let t = Track {
        title: Some("Bohemian Rhapsody".into()),
        ..Default::default()
    };
    assert!(str_rule(0x02, 0x01000001, "Bohemian Rhapsody").eval(&t, &[]));
    assert!(str_rule(0x02, 0x01000001, "bohemian rhapsody").eval(&t, &[])); // case fold
    assert!(!str_rule(0x02, 0x01000001, "Something Else").eval(&t, &[]));
}

#[test]
fn eval_string_is_not() {
    let t = Track {
        title: Some("Stairway to Heaven".into()),
        ..Default::default()
    };
    assert!(str_rule(0x02, 0x03000001, "Hotel California").eval(&t, &[]));
    assert!(!str_rule(0x02, 0x03000001, "stairway to heaven").eval(&t, &[]));
}

#[test]
fn eval_string_contains() {
    let t = Track {
        artist: Some("The Beatles".into()),
        ..Default::default()
    };
    assert!(str_rule(0x04, 0x01000002, "beatles").eval(&t, &[])); // case-insensitive
    assert!(!str_rule(0x04, 0x01000002, "Stones").eval(&t, &[]));
}

#[test]
fn eval_string_does_not_contain() {
    let t = Track {
        genre: Some("Rock".into()),
        ..Default::default()
    };
    assert!(str_rule(0x08, 0x03000002, "Jazz").eval(&t, &[]));
    assert!(!str_rule(0x08, 0x03000002, "rock").eval(&t, &[]));
}

#[test]
fn eval_string_starts_with() {
    let t = Track {
        album: Some("Led Zeppelin IV".into()),
        ..Default::default()
    };
    assert!(str_rule(0x03, 0x01000004, "led").eval(&t, &[]));
    assert!(!str_rule(0x03, 0x01000004, "Zeppelin").eval(&t, &[]));
}

#[test]
fn eval_string_ends_with() {
    let t = Track {
        album: Some("Led Zeppelin IV".into()),
        ..Default::default()
    };
    assert!(str_rule(0x03, 0x01000008, "iv").eval(&t, &[])); // case fold
    assert!(!str_rule(0x03, 0x01000008, "Led").eval(&t, &[]));
}

#[test]
fn eval_string_missing_field_is_false() {
    // title is None — all string rules should return false
    let t = Track {
        title: None,
        ..Default::default()
    };
    assert!(!str_rule(0x02, 0x01000001, "").eval(&t, &[]));
}

// Int field (RATING = 0x19)
#[test]
fn eval_int_is() {
    let t = Track {
        rating: 80,
        ..Default::default()
    };
    assert!(int_rule(0x19, 0x00000001, 80, 0).eval(&t, &[]));
    assert!(!int_rule(0x19, 0x00000001, 60, 0).eval(&t, &[]));
}

#[test]
fn eval_int_is_not() {
    let t = Track {
        rating: 80,
        ..Default::default()
    };
    assert!(int_rule(0x19, 0x02000001, 60, 0).eval(&t, &[]));
    assert!(!int_rule(0x19, 0x02000001, 80, 0).eval(&t, &[]));
}

#[test]
fn eval_int_greater_than() {
    let t = Track {
        play_count: 10,
        ..Default::default()
    };
    assert!(int_rule(0x16, 0x00000010, 5, 0).eval(&t, &[]));
    assert!(!int_rule(0x16, 0x00000010, 10, 0).eval(&t, &[]));
}

#[test]
fn eval_int_less_than() {
    let t = Track {
        play_count: 3,
        ..Default::default()
    };
    assert!(int_rule(0x16, 0x00000040, 10, 0).eval(&t, &[]));
    assert!(!int_rule(0x16, 0x00000040, 3, 0).eval(&t, &[]));
}

#[test]
fn eval_int_in_range() {
    let t = Track {
        year: 2010,
        ..Default::default()
    };
    // Range [2005, 2015] — from=2005 to=2015
    assert!(int_rule(0x07, 0x00000100, 2005, 2015).eval(&t, &[]));
    // Range reversed order — from=2015 to=2005
    assert!(int_rule(0x07, 0x00000100, 2015, 2005).eval(&t, &[]));
    assert!(!int_rule(0x07, 0x00000100, 2015, 2020).eval(&t, &[]));
}

#[test]
fn eval_int_not_in_range() {
    let t = Track {
        year: 1999,
        ..Default::default()
    };
    assert!(int_rule(0x07, 0x02000100, 2005, 2015).eval(&t, &[]));
    assert!(!int_rule(0x07, 0x02000100, 1990, 2000).eval(&t, &[]));
}

// Boolean field (COMPILATION = 0x1f)
#[test]
fn eval_bool_compilation_is_set() {
    let t_comp = Track {
        compilation: true,
        ..Default::default()
    };
    let t_no = Track {
        compilation: false,
        ..Default::default()
    };
    let is_set = int_rule(0x1f, 0x00000001, 0, 0); // IS_INT = "is set"
    let is_not_set = int_rule(0x1f, 0x02000001, 0, 0); // IS_NOT_INT = "not set"
    assert!(is_set.eval(&t_comp, &[]));
    assert!(!is_set.eval(&t_no, &[]));
    assert!(is_not_set.eval(&t_no, &[]));
    assert!(!is_not_set.eval(&t_comp, &[]));
}

// Date field (DATE_ADDED = 0x10) — IS_IN_THE_LAST / IS_NOT_IN_THE_LAST
#[test]
fn eval_date_in_the_last() {
    // Track added "now" should be in the last 7 days (fromdate=-7, fromunits=86400).
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let t_recent = Track {
        time_added: now,
        ..Default::default()
    };
    let t_old = Track {
        time_added: 0,
        ..Default::default()
    }; // 1970-01-01

    // IS_IN_THE_LAST (0x200): fromdate=-7, fromunits=86400 (days)
    let rule = date_rule_in_the_last(0x10, 0x00000200, -7, 86400);
    assert!(rule.eval(&t_recent, &[]));
    assert!(!rule.eval(&t_old, &[]));
}

#[test]
fn eval_date_not_in_the_last() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let t_old = Track {
        time_added: 0,
        ..Default::default()
    };
    let t_recent = Track {
        time_added: now,
        ..Default::default()
    };

    let rule = date_rule_in_the_last(0x10, 0x02000200, -7, 86400);
    assert!(rule.eval(&t_old, &[]));
    assert!(!rule.eval(&t_recent, &[]));
}

// Playlist field (0x28): track in / not in another playlist
#[test]
fn eval_playlist_is_in() {
    let track = Track {
        id: 42,
        ..Default::default()
    };
    let target = Playlist {
        id: 1001,
        name: "Favourites".into(),
        is_master: false,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: vec![42, 99],
        is_spl: false,
        spl_pref: None,
        spl_rules: None,
        mhsd5_type: None,
    };
    let playlists = vec![target];

    let is_in_rule = int_rule(0x28, 0x00000001, 1001, 0);
    let not_in_rule = int_rule(0x28, 0x02000001, 1001, 0);
    assert!(is_in_rule.eval(&track, &playlists));
    assert!(!not_in_rule.eval(&track, &playlists));

    let track_absent = Track {
        id: 7,
        ..Default::default()
    };
    assert!(!is_in_rule.eval(&track_absent, &playlists));
    assert!(not_in_rule.eval(&track_absent, &playlists));
}

#[test]
fn eval_playlist_missing_playlist_id() {
    let track = Track {
        id: 1,
        ..Default::default()
    };
    // fromvalue = 9999 — no playlist with that ID
    let rule = int_rule(0x28, 0x00000001, 9999, 0);
    assert!(!rule.eval(&track, &[]));
}

// BinaryAnd field (VIDEO_KIND = 0x3c)
#[test]
fn eval_binary_and() {
    let t = Track {
        media_type: 0b1010,
        ..Default::default()
    };
    assert!(int_rule(0x3c, 0x00000400, 0b0010, 0).eval(&t, &[])); // BINARY_AND
    assert!(!int_rule(0x3c, 0x00000400, 0b0100, 0).eval(&t, &[]));
    assert!(int_rule(0x3c, 0x02000400, 0b0100, 0).eval(&t, &[])); // NOT_BINARY_AND
}

// ---------------------------------------------------------------------------
// ItunesDb::spl_update integration tests
// ---------------------------------------------------------------------------

fn make_db_with_spl(tracks: Vec<Track>, pref: SplPref, rules: SplRules) -> ItunesDb {
    let spl = Playlist {
        id: 100,
        name: "My SPL".into(),
        is_master: false,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: vec![],
        is_spl: true,
        spl_pref: Some(pref),
        spl_rules: Some(rules),
        mhsd5_type: None,
    };
    ItunesDb {
        version: 1,
        tracks,
        playlists: vec![spl],
        mhsd5_playlists: vec![],
        ..Default::default()
    }
}

fn basic_pref(check_rules: bool) -> SplPref {
    SplPref {
        live_update: false,
        check_rules,
        check_limits: false,
        limit_type: LimitType::Songs,
        limit_sort: LimitSort::SongName,
        limit_value: 0,
        match_checked_only: false,
    }
}

#[test]
fn spl_update_no_rules_returns_all_tracks() {
    let tracks = vec![
        Track {
            id: 1,
            ..Default::default()
        },
        Track {
            id: 2,
            ..Default::default()
        },
    ];
    let pref = basic_pref(true);
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    assert_eq!(db.spl_update(spl).len(), 2);
}

#[test]
fn spl_update_check_rules_false_returns_all_tracks() {
    let tracks = vec![
        Track {
            id: 1,
            rating: 20,
            ..Default::default()
        },
        Track {
            id: 2,
            rating: 80,
            ..Default::default()
        },
    ];
    // Rule: rating > 60 — but check_rules=false so it's ignored.
    let pref = basic_pref(false);
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![int_rule(0x19, 0x00000010, 60, 0)],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    assert_eq!(db.spl_update(spl).len(), 2);
}

#[test]
fn spl_update_and_match_filters_correctly() {
    let tracks = vec![
        Track {
            id: 1,
            rating: 80,
            year: 2010,
            ..Default::default()
        }, // matches both
        Track {
            id: 2,
            rating: 80,
            year: 1999,
            ..Default::default()
        }, // only rating
        Track {
            id: 3,
            rating: 20,
            year: 2010,
            ..Default::default()
        }, // only year
    ];
    // rating >= 60 AND year >= 2000
    let pref = basic_pref(true);
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![
            int_rule(0x19, 0x02000040, 60, 0),   // rating IS_NOT_LESS_THAN 60
            int_rule(0x07, 0x02000040, 2000, 0), // year IS_NOT_LESS_THAN 2000
        ],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    let result = db.spl_update(spl);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, 1);
}

#[test]
fn spl_update_or_match_filters_correctly() {
    let tracks = vec![
        Track {
            id: 1,
            rating: 80,
            year: 1990,
            ..Default::default()
        }, // high rating
        Track {
            id: 2,
            rating: 20,
            year: 2010,
            ..Default::default()
        }, // recent year
        Track {
            id: 3,
            rating: 20,
            year: 1990,
            ..Default::default()
        }, // neither
    ];
    let pref = basic_pref(true);
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::Or,
        rules: vec![
            int_rule(0x19, 0x02000040, 60, 0),   // rating >= 60
            int_rule(0x07, 0x02000040, 2000, 0), // year >= 2000
        ],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    let result = db.spl_update(spl);
    let ids: Vec<u32> = result.iter().map(|t| t.id).collect();
    assert!(ids.contains(&1));
    assert!(ids.contains(&2));
    assert!(!ids.contains(&3));
}

#[test]
fn spl_update_match_checked_only_skips_unchecked() {
    let tracks = vec![
        Track {
            id: 1,
            checked: true,
            ..Default::default()
        },
        Track {
            id: 2,
            checked: false,
            ..Default::default()
        },
    ];
    let pref = SplPref {
        match_checked_only: true,
        check_rules: false,
        ..basic_pref(false)
    };
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    let result = db.spl_update(spl);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, 1);
}

#[test]
fn spl_update_limit_songs() {
    let tracks = vec![
        Track {
            id: 1,
            rating: 100,
            ..Default::default()
        },
        Track {
            id: 2,
            rating: 80,
            ..Default::default()
        },
        Track {
            id: 3,
            rating: 60,
            ..Default::default()
        },
    ];
    let pref = SplPref {
        check_rules: false,
        check_limits: true,
        limit_type: LimitType::Songs,
        limit_sort: LimitSort::HighestRating,
        limit_value: 2,
        ..basic_pref(false)
    };
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    let result = db.spl_update(spl);
    assert_eq!(result.len(), 2);
    // Should be the two highest-rated: id=1 and id=2
    let ids: Vec<u32> = result.iter().map(|t| t.id).collect();
    assert!(ids.contains(&1));
    assert!(ids.contains(&2));
}

#[test]
fn spl_update_limit_minutes() {
    // 3 tracks of 2 minutes each; limit = 5 minutes → only 2 fit (4 min <= 5 min)
    let tracks = vec![
        Track {
            id: 1,
            duration_ms: 120_000,
            ..Default::default()
        },
        Track {
            id: 2,
            duration_ms: 120_000,
            ..Default::default()
        },
        Track {
            id: 3,
            duration_ms: 120_000,
            ..Default::default()
        },
    ];
    let pref = SplPref {
        check_rules: false,
        check_limits: true,
        limit_type: LimitType::Minutes,
        limit_sort: LimitSort::SongName,
        limit_value: 5,
        ..basic_pref(false)
    };
    let rules = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![],
    };
    let db = make_db_with_spl(tracks, pref, rules);
    let spl = &db.playlists[0];
    let result = db.spl_update(spl);
    assert_eq!(result.len(), 2);
}

#[test]
fn spl_update_not_spl_returns_empty() {
    let db = ItunesDb {
        version: 1,
        tracks: vec![Track {
            id: 1,
            ..Default::default()
        }],
        playlists: vec![Playlist {
            id: 1,
            name: "Regular".into(),
            is_master: false,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids: vec![1],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        }],
        mhsd5_playlists: vec![],
        ..Default::default()
    };
    let spl = &db.playlists[0];
    assert!(db.spl_update(spl).is_empty());
}

// ---------------------------------------------------------------------------
// SplRule::action_type — mirrors itdb_splr_get_action_type()
// ---------------------------------------------------------------------------

#[test]
fn action_type_string_field_string_action() {
    let r = str_rule(0x02, 0x01000002, ""); // SONG_NAME CONTAINS
    assert_eq!(r.action_type(), SplActionType::String);
}

#[test]
fn action_type_string_field_invalid_action() {
    // SONG_NAME with IS_INT is invalid per itdb_splr_get_action_type
    let r = str_rule(0x02, 0x00000001, "");
    assert_eq!(r.action_type(), SplActionType::Invalid);
}

#[test]
fn action_type_int_field_single() {
    let r = int_rule(0x19, 0x00000010, 80, 0); // RATING IS_GREATER_THAN
    assert_eq!(r.action_type(), SplActionType::Int);
}

#[test]
fn action_type_int_field_range() {
    let r = int_rule(0x07, 0x00000100, 2005, 2020); // YEAR IS_IN_THE_RANGE
    assert_eq!(r.action_type(), SplActionType::RangeInt);
}

#[test]
fn action_type_boolean_field() {
    let r = int_rule(0x1f, 0x00000001, 0, 0); // COMPILATION IS_INT
    assert_eq!(r.action_type(), SplActionType::None);
}

#[test]
fn action_type_date_field_single() {
    let r = int_rule(0x10, 0x00000001, 0, 0); // DATE_ADDED IS_INT
    assert_eq!(r.action_type(), SplActionType::Date);
}

#[test]
fn action_type_date_field_in_the_last() {
    let r = date_rule_in_the_last(0x10, 0x00000200, -7, 86400);
    assert_eq!(r.action_type(), SplActionType::InTheLast);
}

#[test]
fn action_type_date_field_range() {
    let r = int_rule(0x10, 0x00000100, 0, 0); // DATE_ADDED IS_IN_THE_RANGE
    assert_eq!(r.action_type(), SplActionType::RangeDate);
}

#[test]
fn action_type_binary_and_field() {
    let r = int_rule(0x3c, 0x00000400, 2, 0); // VIDEO_KIND BINARY_AND
    assert_eq!(r.action_type(), SplActionType::BinaryAnd);
}

#[test]
fn action_type_playlist_field() {
    let r = int_rule(0x28, 0x00000001, 1001, 0); // PLAYLIST IS_INT
    assert_eq!(r.action_type(), SplActionType::Playlist);
}

// ---------------------------------------------------------------------------
// SplRule::validate — mirrors itdb_splr_validate()
// ---------------------------------------------------------------------------

fn numeric_rule(field: u32, action: u32, from: u64, to: u64) -> SplRule {
    SplRule {
        field: SplField(field),
        action: SplAction(action),
        value: SplRuleValue::Numeric {
            fromvalue: from,
            fromdate: 99,
            fromunits: 99,
            tovalue: to,
            todate: 99,
            tounits: 99,
            unk052: 0,
            unk056: 0,
            unk060: 0,
            unk064: 0,
            unk068: 0,
        },
    }
}

#[test]
fn validate_int_single_copies_to_and_resets_dates() {
    // RATING IS_INT: tovalue should become fromvalue; dates reset to 0, units to 1.
    let mut r = numeric_rule(0x19, 0x00000001, 80, 0);
    assert!(r.validate());
    let SplRuleValue::Numeric {
        fromvalue,
        fromdate,
        fromunits,
        tovalue,
        todate,
        tounits,
        ..
    } = r.value
    else {
        panic!("expected Numeric");
    };
    assert_eq!(fromvalue, 80);
    assert_eq!(tovalue, 80);
    assert_eq!(fromdate, 0);
    assert_eq!(fromunits, 1);
    assert_eq!(todate, 0);
    assert_eq!(tounits, 1);
}

#[test]
fn validate_range_int_resets_dates_only() {
    // YEAR IS_IN_THE_RANGE: from/to kept, dates reset.
    let mut r = numeric_rule(0x07, 0x00000100, 2005, 2020);
    assert!(r.validate());
    let SplRuleValue::Numeric {
        fromvalue,
        tovalue,
        fromdate,
        fromunits,
        todate,
        tounits,
        ..
    } = r.value
    else {
        panic!("expected Numeric");
    };
    assert_eq!(fromvalue, 2005);
    assert_eq!(tovalue, 2020);
    assert_eq!(fromdate, 0);
    assert_eq!(fromunits, 1);
    assert_eq!(todate, 0);
    assert_eq!(tounits, 1);
}

#[test]
fn validate_in_the_last_sets_date_identifier() {
    const DATE_ID: u64 = 0x2dae_2dae_2dae_2dae;
    let mut r = date_rule_in_the_last(0x10, 0x00000200, -7, 86400);
    assert!(r.validate());
    let SplRuleValue::Numeric {
        fromvalue,
        tovalue,
        tounits,
        ..
    } = r.value
    else {
        panic!("expected Numeric");
    };
    assert_eq!(fromvalue, DATE_ID);
    assert_eq!(tovalue, DATE_ID);
    assert_eq!(tounits, 1);
}

#[test]
fn validate_string_rule_is_noop_on_string_variant() {
    // SONG_NAME CONTAINS — value is already String; validate returns true without panic.
    let mut r = str_rule(0x02, 0x01000002, "Jazz");
    assert!(r.validate());
    let SplRuleValue::String(ref s) = r.value else {
        panic!("expected String");
    };
    assert_eq!(s, "Jazz");
}

#[test]
fn validate_invalid_action_type_returns_false() {
    // SONG_NAME with IS_INT is an invalid combination.
    let mut r = numeric_rule(0x02, 0x00000001, 0, 0);
    assert!(!r.validate());
}

// ---------------------------------------------------------------------------
// Playlist::shuffle
// ---------------------------------------------------------------------------

#[test]
fn playlist_shuffle_reorders_track_ids() {
    let mut pl = Playlist {
        id: 1,
        name: "All".into(),
        is_master: false,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: (1u32..=10).collect(),
        is_spl: false,
        spl_pref: None,
        spl_rules: None,
        mhsd5_type: None,
    };
    let original: Vec<u32> = pl.track_ids.clone();
    pl.shuffle();
    // Same elements, different order (with LCG seed this is deterministic).
    let mut sorted = pl.track_ids.clone();
    sorted.sort();
    assert_eq!(sorted, original);
    assert_ne!(
        pl.track_ids, original,
        "shuffle must change order for 10 elements"
    );
}

#[test]
fn playlist_shuffle_single_element_is_noop() {
    let mut pl = Playlist {
        id: 1,
        name: "Solo".into(),
        is_master: false,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: vec![42],
        is_spl: false,
        spl_pref: None,
        spl_rules: None,
        mhsd5_type: None,
    };
    pl.shuffle();
    assert_eq!(pl.track_ids, vec![42]);
}

// ---------------------------------------------------------------------------
// ItunesDb::spl_update_all and spl_update_live
// ---------------------------------------------------------------------------

fn make_two_spl_db() -> ItunesDb {
    // SPL A — live_update=true, matches tracks with rating > 50.
    let pref_a = SplPref {
        live_update: true,
        check_rules: true,
        check_limits: false,
        limit_type: LimitType::Songs,
        limit_sort: LimitSort::SongName,
        limit_value: 0,
        match_checked_only: false,
    };
    let rules_a = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![int_rule(0x19, 0x00000010, 50, 0)], // RATING > 50
    };
    let spl_a = Playlist {
        id: 10,
        name: "Hot".into(),
        is_master: false,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: vec![],
        is_spl: true,
        spl_pref: Some(pref_a),
        spl_rules: Some(rules_a),
        mhsd5_type: None,
    };

    // SPL B — live_update=false, matches tracks with rating <= 20 (IS_NOT_GREATER_THAN 20).
    let pref_b = SplPref {
        live_update: false,
        check_rules: true,
        check_limits: false,
        limit_type: LimitType::Songs,
        limit_sort: LimitSort::SongName,
        limit_value: 0,
        match_checked_only: false,
    };
    let rules_b = SplRules {
        unk004: 0,
        match_operator: SplMatch::And,
        rules: vec![int_rule(0x19, 0x02000010, 20, 0)], // RATING IS_NOT_GREATER_THAN 20
    };
    let spl_b = Playlist {
        id: 20,
        name: "Low".into(),
        is_master: false,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: vec![],
        is_spl: true,
        spl_pref: Some(pref_b),
        spl_rules: Some(rules_b),
        mhsd5_type: None,
    };

    ItunesDb {
        version: 1,
        tracks: vec![
            Track {
                id: 1,
                rating: 80,
                ..Default::default()
            },
            Track {
                id: 2,
                rating: 20,
                ..Default::default()
            },
            Track {
                id: 3,
                rating: 60,
                ..Default::default()
            },
        ],
        playlists: vec![spl_a, spl_b],
        mhsd5_playlists: vec![],
        ..Default::default()
    }
}

#[test]
fn spl_update_all_covers_all_spl_playlists() {
    let db = make_two_spl_db();
    let all = db.spl_update_all();
    assert_eq!(all.len(), 2, "both SPLs should be in the result");

    let hot_ids: Vec<u32> = all[&10].iter().map(|t| t.id).collect();
    assert!(
        hot_ids.contains(&1),
        "track id=1 (rating 80) should match RATING>50"
    );
    assert!(
        hot_ids.contains(&3),
        "track id=3 (rating 60) should match RATING>50"
    );
    assert!(
        !hot_ids.contains(&2),
        "track id=2 (rating 20) should not match"
    );

    let low_ids: Vec<u32> = all[&20].iter().map(|t| t.id).collect();
    assert!(
        low_ids.contains(&2),
        "track id=2 (rating 20) should match RATING<=20"
    );
    assert!(!low_ids.contains(&1));
    assert!(!low_ids.contains(&3));
}

#[test]
fn spl_update_live_covers_only_live_update_playlists() {
    let db = make_two_spl_db();
    let live = db.spl_update_live();
    // Only SPL A has live_update=true.
    assert_eq!(live.len(), 1);
    assert!(
        live.contains_key(&10),
        "only SPL A (live_update=true) should appear"
    );
    assert!(
        !live.contains_key(&20),
        "SPL B (live_update=false) must be excluded"
    );
}

#[test]
fn spl_update_all_excludes_regular_playlists() {
    let db = ItunesDb {
        version: 1,
        tracks: vec![Track {
            id: 1,
            ..Default::default()
        }],
        playlists: vec![Playlist {
            id: 1,
            name: "Regular".into(),
            is_master: false,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids: vec![1],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        }],
        mhsd5_playlists: vec![],
        ..Default::default()
    };
    assert!(db.spl_update_all().is_empty());
}
