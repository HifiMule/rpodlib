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

//! Play Counts file parsing and track merging.
//!
//! Ports the `playcounts_read`, `itunesstats_read`, `playcounts_plist_read`,
//! and the merge logic from `get_mhit()` in `gtkpod-libgpod/src/itdb_itunesdb.c`.
//!
//! Three file formats are supported:
//! - `"Play Counts"` — binary `mhdp` file, positional merge by track order.
//! - `"iTunesStats"` — Shuffle-specific binary file (two sub-formats), positional.
//! - `"PlayCounts.plist"` — XML plist, keyed by track DBID.

use crate::{itunesdb::Track, plist::Value, Error, ErrorKind, Result};
use std::collections::HashMap;
use std::path::Path;

/// Seconds between the Mac OS classic epoch (1904-01-01) and Unix epoch.
const MAC_EPOCH_DIFF: i64 = 2_082_844_800;

fn mac_to_unix(t: u32, timezone_shift: i32) -> i64 {
    if t == 0 {
        0
    } else {
        t as i64 - MAC_EPOCH_DIFF - i64::from(timezone_shift)
    }
}

fn pc_err(msg: impl Into<String>) -> Error {
    Error::parse(ErrorKind::PlayCounts, msg)
}

// ---------------------------------------------------------------------------
// PlayCount struct
// ---------------------------------------------------------------------------

/// Data read from a Play Counts / iTunesStats / PlayCounts.plist file for one
/// track slot.  Zero values indicate absent data.
#[derive(Debug, Clone, Default)]
pub struct PlayCount {
    pub playcount: u32,
    pub time_played: i64,
    pub bookmark_time: u32,
    /// `None` means no rating should be merged, including libgpod's `-1`
    /// sentinel and a zero-valued plist rating.
    pub rating: Option<i32>,
    /// Skip count for Play Counts/plist records; the raw `skipped` field for
    /// iTunesStats records. Libgpod does not merge the latter into a track.
    pub skip_count: u32,
    /// Parsed last-skipped timestamp. Libgpod does not apply it during merge.
    pub last_skipped: i64,
}

/// Which on-device play-count file supplied the merged data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayCountsSource {
    /// Binary `"Play Counts"` file (`mhdp`/`pdhm`).
    PlayCounts,
    /// Shuffle-specific binary `"iTunesStats"` file.
    ItunesStats,
    /// XML `"PlayCounts.plist"` file keyed by track DBID.
    PlayCountsPlist,
}

// ---------------------------------------------------------------------------
// Play Counts binary (mhdp) parser
// ---------------------------------------------------------------------------

/// Parse a binary "Play Counts" file (`mhdp` format) into a positional list.
///
/// The file may be little-endian (`mhdp`) or big-endian (`pdhm`), matching
/// `playcounts_read()` in the C code.  Entries are in the same order as the
/// tracks in the iTunesDB.
///
/// Returns an error only for fatal format violations; a zero-length list is
/// returned when the file is too small or otherwise empty.
pub fn parse_play_counts(data: &[u8]) -> Result<Vec<PlayCount>> {
    parse_play_counts_with_timezone(data, 0)
}

fn parse_play_counts_with_timezone(data: &[u8], timezone_shift: i32) -> Result<Vec<PlayCount>> {
    if data.len() < 4 {
        return Ok(Vec::new());
    }

    // Detect endianness from the magic bytes.
    let reversed = if &data[..4] == b"mhdp" {
        false
    } else if &data[..4] == b"pdhm" {
        true
    } else {
        return Err(pc_err("not a Play Counts file: missing mhdp/pdhm header"));
    };

    let read_u32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(if reversed {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    };

    // The C code guards on filestat.st_size >= 0x60; return empty for tiny files.
    if data.len() < 0x60 {
        return Ok(Vec::new());
    }

    let header_length = read_u32(4).unwrap_or(0) as usize;
    if header_length < 0x60 {
        return Err(pc_err(format!(
            "Play Counts header too short: {header_length:#x} < 0x60"
        )));
    }

    let entry_length = read_u32(8).unwrap_or(0) as usize;
    if entry_length < 0x0c {
        return Err(pc_err(format!(
            "Play Counts entry too short: {entry_length:#x} < 0x0c"
        )));
    }

    let entry_num = read_u32(12).unwrap_or(0) as usize;

    if entry_num != 0 {
        let end = entry_num
            .checked_mul(entry_length)
            .and_then(|length| header_length.checked_add(length))
            .ok_or_else(|| pc_err("Play Counts record extent overflows"))?;
        if end > data.len() {
            return Err(pc_err("Play Counts record extends beyond end of file"));
        }
    }

    let mut result = Vec::with_capacity(entry_num);

    for i in 0..entry_num {
        let seek = header_length + i * entry_length;
        let playcount = read_u32(seek).unwrap_or(0);
        let mac_time = read_u32(seek + 4).unwrap_or(0);
        let time_played = mac_to_unix(mac_time, timezone_shift);
        let bookmark_time = read_u32(seek + 8).unwrap_or(0);
        let rating = if entry_length >= 0x10 {
            read_u32(seek + 12).and_then(|v| (v != u32::MAX).then_some(v as i32))
        } else {
            None
        };
        // unk16 at seek+16 (entry_length >= 0x14) — not exposed.
        let (skip_count, last_skipped) = if entry_length >= 0x1c {
            let sc = read_u32(seek + 20).unwrap_or(0);
            let mac_skip = read_u32(seek + 24).unwrap_or(0);
            (sc, mac_to_unix(mac_skip, timezone_shift))
        } else {
            (0, 0)
        };
        result.push(PlayCount {
            playcount,
            time_played,
            bookmark_time,
            rating,
            skip_count,
            last_skipped,
        });
    }

    Ok(result)
}

// ---------------------------------------------------------------------------
// iTunesStats binary parser (Shuffle-specific)
// ---------------------------------------------------------------------------

/// Parse an "iTunesStats" file (Shuffle-specific) into a positional list.
///
/// Two sub-formats exist:
/// - Old format (Shuffle 2G): 24-bit counts, entry header at offset 0.
/// - New format (all other Shuffles): 32-bit counts, entry header at offset 0.
///
/// Tries the new format first, then the old format. When device information
/// is available, prefer [`parse_itunesstats_for_format`].
pub fn parse_itunesstats(data: &[u8]) -> Result<Vec<PlayCount>> {
    if data.len() < 6 {
        return Ok(Vec::new());
    }
    parse_itunesstats_for_format(data, ItunesStatsFormat::New)
        .or_else(|_| parse_itunesstats_for_format(data, ItunesStatsFormat::Old))
}

/// The iTunesStats layout selected by the device's shadow database version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItunesStatsFormat {
    /// Shadow database version 1: 24-bit fields.
    Old,
    /// Other shadow database versions: 32-bit fields.
    New,
}

/// Parse the specified iTunesStats layout, rejecting incomplete records.
pub fn parse_itunesstats_for_format(
    data: &[u8],
    format: ItunesStatsFormat,
) -> Result<Vec<PlayCount>> {
    if data.len() < 6 {
        return Ok(Vec::new());
    }
    let read_u32_le = |off: usize| -> Option<u32> {
        let b: [u8; 4] = data.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_le_bytes(b))
    };
    let read_u24_le = |off: usize| -> Option<u32> {
        let b = data.get(off..off.checked_add(3)?)?;
        Some(b[0] as u32 | ((b[1] as u32) << 8) | ((b[2] as u32) << 16))
    };
    let (entry_num, mut seek, minimum) = match format {
        ItunesStatsFormat::Old => (read_u24_le(0).unwrap_or(0) as usize, 6usize, 18usize),
        ItunesStatsFormat::New => (read_u32_le(0).unwrap_or(0) as usize, 8usize, 32usize),
    };
    if entry_num > data.len().saturating_sub(seek) / minimum {
        return Err(pc_err("iTunesStats records exceed file length"));
    }
    let mut result = Vec::with_capacity(entry_num);
    for _ in 0..entry_num {
        let entry_length = match format {
            ItunesStatsFormat::Old => read_u24_le(seek),
            ItunesStatsFormat::New => read_u32_le(seek),
        }
        .ok_or_else(|| pc_err("truncated iTunesStats record header"))?
            as usize;
        if entry_length < minimum
            || seek
                .checked_add(entry_length)
                .is_none_or(|end| end > data.len())
        {
            return Err(pc_err("invalid or truncated iTunesStats record"));
        }
        let (bookmark_time, playcount, time_played, skip_count, last_skipped) = match format {
            ItunesStatsFormat::Old => (
                read_u24_le(seek + 3).unwrap(),
                read_u24_le(seek + 12).unwrap(),
                0,
                read_u24_le(seek + 15).unwrap(),
                0,
            ),
            ItunesStatsFormat::New => (
                read_u32_le(seek + 4).unwrap(),
                read_u32_le(seek + 8).unwrap(),
                i64::from(read_u32_le(seek + 12).unwrap()),
                read_u32_le(seek + 16).unwrap(),
                i64::from(read_u32_le(seek + 20).unwrap()),
            ),
        };
        result.push(PlayCount {
            playcount,
            time_played,
            bookmark_time,
            rating: None,
            skip_count,
            last_skipped,
        });
        seek += entry_length;
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// PlayCounts.plist parser
// ---------------------------------------------------------------------------

/// Parse a "PlayCounts.plist" XML file into a map from track DBID to counts.
///
/// The plist contains a "tracks" array of dictionaries; each has a
/// "persistentID" integer key (the `dbid`) and optional "playCount",
/// "playMacOSDate", "skipCount", "skipMacOSDate", "userRating",
/// "bookmarkTimeInMS" integer fields.
///
/// Returns an error only for fatal parse or format failures.
pub fn parse_playcounts_plist(data: &[u8]) -> Result<HashMap<u64, PlayCount>> {
    parse_playcounts_plist_with_timezone(data, 0)
}

fn parse_playcounts_plist_with_timezone(
    data: &[u8],
    timezone_shift: i32,
) -> Result<HashMap<u64, PlayCount>> {
    let xml =
        std::str::from_utf8(data).map_err(|_| pc_err("PlayCounts.plist is not valid UTF-8"))?;
    let root = crate::plist::parse_xml(xml)
        .map_err(|_| pc_err("failed to parse PlayCounts.plist as XML plist"))?;

    let Value::Dictionary(root_dict) = root else {
        return Err(pc_err("PlayCounts.plist root is not a dictionary"));
    };

    let tracks_val = root_dict
        .get("tracks")
        .ok_or_else(|| pc_err("PlayCounts.plist: missing 'tracks' key"))?;
    let Value::Array(tracks) = tracks_val else {
        return Err(pc_err("PlayCounts.plist: 'tracks' is not an array"));
    };

    let mut map = HashMap::new();

    for entry in tracks {
        let Value::Dictionary(d) = entry else {
            continue;
        };

        let dbid = match d.get("persistentID") {
            Some(Value::Integer(v)) => *v as u64,
            _ => continue,
        };

        let get_i64 = |key: &str| -> i64 {
            match d.get(key) {
                Some(Value::Integer(v)) => *v,
                _ => 0,
            }
        };

        let playcount = get_i64("playCount") as u32;
        let mac_time = get_i64("playMacOSDate") as u32;
        let time_played = mac_to_unix(mac_time, timezone_shift);
        let bookmark_time = get_i64("bookmarkTimeInMS") as u32;
        let skip_count = get_i64("skipCount") as u32;
        let mac_skip = get_i64("skipMacOSDate") as u32;
        let last_skipped = mac_to_unix(mac_skip, timezone_shift);
        let raw_rating = get_i64("userRating") as i32;
        let rating = if raw_rating == 0 || raw_rating == -1 {
            None
        } else {
            Some(raw_rating)
        };

        map.insert(
            dbid,
            PlayCount {
                playcount,
                time_played,
                bookmark_time,
                rating,
                skip_count,
                last_skipped,
            },
        );
    }

    Ok(map)
}

// ---------------------------------------------------------------------------
// Merge functions
// ---------------------------------------------------------------------------

/// Positionally merge a Play Counts list into tracks.
///
/// Entry `i` in `playcounts` corresponds to track `i` in `tracks`, matching
/// the positional merge in `get_mhit()`. Excess entries are silently ignored.
/// Use [`merge_itunesstats`] for iTunesStats records.
///
/// For each merged track:
/// - `play_count` is incremented by the entry's `playcount`.
/// - `recent_playcount` is set to the entry's `playcount`.
/// - `time_played` is updated when the entry's `time_played` is non-zero.
/// - `bookmark_time_ms` is updated when the entry's `bookmark_time` is non-zero.
/// - `rating` is overwritten (and the old value saved to `app_rating`) when
///   the entry carries a rating.
/// - `skip_count` and `recent_skipcount` are updated similarly.
/// - `last_skipped` is retained from the track, as in libgpod.
/// - `mark_unplayed` is cleared to `true` when `playcount` is non-zero.
pub fn merge_playcounts(tracks: &mut [Track], playcounts: Vec<PlayCount>) {
    for (track, pc) in tracks.iter_mut().zip(playcounts) {
        apply_playcount(track, &pc, true);
    }
}

/// Merge positional iTunesStats records, preserving their raw `skipped`
/// values without adding them to track skip counts, as libgpod does.
pub fn merge_itunesstats(tracks: &mut [Track], playcounts: Vec<PlayCount>) {
    for (track, pc) in tracks.iter_mut().zip(playcounts) {
        apply_playcount(track, &pc, false);
    }
}

/// Merge a PlayCounts.plist map into tracks by matching `track.dbid`.
///
/// Tracks whose `dbid` is not in the map are left unchanged.
pub fn merge_playcounts_by_dbid(tracks: &mut [Track], pmap: HashMap<u64, PlayCount>) {
    for track in tracks.iter_mut() {
        if let Some(pc) = pmap.get(&track.dbid) {
            apply_playcount(track, pc, true);
        }
    }
}

/// Discover and merge the first usable play-count file in an iTunes directory.
///
/// Mirrors libgpod's `playcounts_init()` priority order:
/// `"Play Counts"`, then `"iTunesStats"`, then `"PlayCounts.plist"`.  Path
/// lookup uses libgpod-style case repair through [`crate::paths::resolve_path`].
///
/// If a higher-priority file exists but is too small to be meaningful, it is
/// treated as an empty file and lower-priority fallbacks are not consulted,
/// matching the C `if/else if` chain.
pub fn merge_playcounts_from_dir(
    tracks: &mut [Track],
    itunes_dir: impl AsRef<Path>,
) -> Result<Option<PlayCountsSource>> {
    merge_playcounts_from_dir_with_timezone(tracks, itunes_dir, 0)
}

/// Merge play counts with the device's timezone offset in seconds east of UTC.
/// The offset affects nonzero Mac dates, but not iTunesStats timestamps.
pub fn merge_playcounts_from_dir_with_timezone(
    tracks: &mut [Track],
    itunes_dir: impl AsRef<Path>,
    timezone_shift: i32,
) -> Result<Option<PlayCountsSource>> {
    merge_playcounts_from_dir_for_device(tracks, itunes_dir, timezone_shift, None)
}

pub(crate) fn merge_playcounts_from_dir_for_device(
    tracks: &mut [Track],
    itunes_dir: impl AsRef<Path>,
    timezone_shift: i32,
    stats_format: Option<ItunesStatsFormat>,
) -> Result<Option<PlayCountsSource>> {
    let itunes_dir = itunes_dir.as_ref();

    if let Some(path) = crate::paths::resolve_path(itunes_dir, ["Play Counts"]) {
        if std::fs::metadata(&path)?.len() < 0x60 {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        let playcounts = parse_play_counts_with_timezone(&data, timezone_shift)?;
        merge_playcounts(tracks, playcounts);
        return Ok(Some(PlayCountsSource::PlayCounts));
    }

    if let Some(path) = crate::paths::resolve_path(itunes_dir, ["iTunesStats"]) {
        if std::fs::metadata(&path)?.len() < 0x06 {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        let playcounts = match stats_format {
            Some(format) => parse_itunesstats_for_format(&data, format)?,
            None => parse_itunesstats(&data)?,
        };
        merge_itunesstats(tracks, playcounts);
        return Ok(Some(PlayCountsSource::ItunesStats));
    }

    if let Some(path) = crate::paths::resolve_path(itunes_dir, ["PlayCounts.plist"]) {
        if std::fs::metadata(&path)?.len() == 0 {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        let playcounts = parse_playcounts_plist_with_timezone(&data, timezone_shift)?;
        merge_playcounts_by_dbid(tracks, playcounts);
        return Ok(Some(PlayCountsSource::PlayCountsPlist));
    }

    Ok(None)
}

pub(crate) fn itunesstats_format_for_mountpoint(
    mountpoint: &Path,
    flat: Option<&crate::device::FlatSysInfo>,
) -> ItunesStatsFormat {
    let extended = crate::paths::get_device_dir(mountpoint)
        .and_then(|dir| crate::paths::resolve_path(dir, ["SysInfoExtended"]))
        .and_then(|path| crate::sysinfo::SysInfoProperties::from_file(path).ok());
    let info = crate::ipod_info::resolve_ipod_info(
        extended.as_ref().and_then(|props| props.serial_number()),
        flat.and_then(|info| info.get("ModelNumStr")),
    );
    let capabilities = match extended.as_ref() {
        Some(props) => crate::device::DeviceCapabilities::with_sysinfo(info.generation, props),
        None => crate::device::DeviceCapabilities::new(info.generation),
    };
    if capabilities.shadow_db_version() == crate::device::ShadowDbVersion::V1 {
        ItunesStatsFormat::Old
    } else {
        ItunesStatsFormat::New
    }
}

fn apply_playcount(track: &mut Track, pc: &PlayCount, merge_skip_count: bool) {
    if let Some(r) = pc.rating {
        if track.rating != r as u32 {
            track.app_rating = track.rating as u8;
            track.rating = r as u32;
        }
    }
    if pc.time_played != 0 {
        track.time_played = pc.time_played;
    }
    if pc.bookmark_time != 0 {
        track.bookmark_time_ms = pc.bookmark_time;
    }
    track.play_count = track.play_count.wrapping_add(pc.playcount);
    if pc.playcount != 0 {
        track.mark_unplayed = true;
    }
    track.recent_playcount = pc.playcount;
    let skip_count = if merge_skip_count { pc.skip_count } else { 0 };
    track.skip_count = track.skip_count.wrapping_add(skip_count);
    track.recent_skipcount = skip_count;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "rpodlib-playcounts-{}-{unique}-{counter}",
                std::process::id()
            ));
            std::fs::create_dir(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn build_play_counts(playcount: u32) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(b"mhdp");
        data.extend_from_slice(&0x60u32.to_le_bytes());
        data.extend_from_slice(&0x1cu32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        data.resize(0x60, 0);
        data.extend_from_slice(&playcount.to_le_bytes());
        data.extend_from_slice(&(MAC_EPOCH_DIFF as u32).to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data
    }

    fn build_itunesstats(playcount: u32) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&32u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&playcount.to_le_bytes());
        data.extend_from_slice(&(MAC_EPOCH_DIFF as u32).to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&[0; 8]);
        data
    }

    #[test]
    fn parse_play_counts_rejects_bad_magic() {
        assert!(parse_play_counts(b"xxxx\x60\x00\x00\x00").is_err());
    }

    #[test]
    fn parse_play_counts_empty_when_short() {
        assert_eq!(parse_play_counts(b"mhdp").unwrap().len(), 0);
    }

    #[test]
    fn play_counts_rejects_truncated_and_impossible_record_extents() {
        for big_endian in [false, true] {
            let mut data = vec![0u8; 0x60 + 0x1c];
            data[..4].copy_from_slice(if big_endian { b"pdhm" } else { b"mhdp" });
            let put = |data: &mut [u8], offset: usize, value: u32| {
                data[offset..offset + 4].copy_from_slice(&if big_endian {
                    value.to_be_bytes()
                } else {
                    value.to_le_bytes()
                });
            };
            put(&mut data, 4, 0x60);
            put(&mut data, 8, 0x1c);
            put(&mut data, 12, 2);
            assert!(parse_play_counts(&data).is_err());
            put(&mut data, 12, u32::MAX);
            assert!(parse_play_counts(&data).is_err());
            put(&mut data, 12, 1);
            put(&mut data, 4, u32::MAX);
            assert!(parse_play_counts(&data).is_err());
            put(&mut data, 12, 0);
            assert!(parse_play_counts(&data).unwrap().is_empty());
        }
    }

    #[test]
    fn truncated_play_counts_do_not_partially_merge() {
        let dir = TempDir::new();
        let mut data = build_play_counts(7);
        data[12..16].copy_from_slice(&2u32.to_le_bytes());
        std::fs::write(dir.path().join("Play Counts"), data).unwrap();
        let mut tracks = [Track {
            play_count: 10,
            recent_playcount: 3,
            ..Default::default()
        }];
        assert!(merge_playcounts_from_dir(&mut tracks, dir.path()).is_err());
        assert_eq!((tracks[0].play_count, tracks[0].recent_playcount), (10, 3));
    }

    #[test]
    fn missing_dates_do_not_overwrite_existing_track_dates() {
        let mut binary = build_play_counts(2);
        binary[0x64..0x68].fill(0);
        let binary_counts = parse_play_counts(&binary).unwrap();
        let plist = br#"<plist><dict><key>tracks</key><array><dict><key>persistentID</key><integer>42</integer><key>playCount</key><integer>2</integer></dict></array></dict></plist>"#;
        let plist_counts = parse_playcounts_plist(plist).unwrap();
        for pc in [&binary_counts[0], &plist_counts[&42]] {
            assert_eq!((pc.time_played, pc.last_skipped), (0, 0));
            let mut tracks = [Track {
                time_played: 100,
                last_skipped: 200,
                ..Default::default()
            }];
            merge_playcounts(&mut tracks, vec![pc.clone()]);
            assert_eq!((tracks[0].time_played, tracks[0].last_skipped), (100, 200));
        }
    }

    #[test]
    fn itunesstats_timestamps_are_raw_unix_values() {
        let mut data = build_itunesstats(2);
        data[20..24].copy_from_slice(&1234u32.to_le_bytes());
        data[28..32].copy_from_slice(&5678u32.to_le_bytes());
        let counts = parse_itunesstats(&data).unwrap();
        assert_eq!(
            (counts[0].time_played, counts[0].last_skipped),
            (1234, 5678)
        );
        data[20..24].fill(0);
        data[28..32].fill(0);
        let counts = parse_itunesstats(&data).unwrap();
        assert_eq!((counts[0].time_played, counts[0].last_skipped), (0, 0));
    }

    #[test]
    fn itunesstats_explicit_formats_and_variable_record_lengths() {
        let mut old = vec![0u8; 6 + 18];
        old[0] = 1;
        old[6] = 18;
        old[18] = 7;
        let parsed = parse_itunesstats_for_format(&old, ItunesStatsFormat::Old).unwrap();
        assert_eq!(parsed[0].playcount, 7);
        assert!(parse_itunesstats_for_format(&old, ItunesStatsFormat::New).is_err());

        let mut new = vec![0u8; 8 + 64 + 32];
        new[0..4].copy_from_slice(&2u32.to_le_bytes());
        new[8..12].copy_from_slice(&64u32.to_le_bytes());
        new[16..20].copy_from_slice(&3u32.to_le_bytes());
        new[72..76].copy_from_slice(&32u32.to_le_bytes());
        new[80..84].copy_from_slice(&5u32.to_le_bytes());
        let parsed = parse_itunesstats(&new).unwrap();
        assert_eq!(
            parsed.iter().map(|pc| pc.playcount).collect::<Vec<_>>(),
            vec![3, 5]
        );
        new.pop();
        assert!(parse_itunesstats_for_format(&new, ItunesStatsFormat::New).is_err());
        new[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_itunesstats_for_format(&new, ItunesStatsFormat::New).is_err());
    }

    #[test]
    fn playcount_merge_keeps_existing_last_skipped_and_wraps_counters() {
        let mut tracks = [Track {
            play_count: u32::MAX,
            skip_count: u32::MAX,
            last_skipped: 123,
            ..Default::default()
        }];
        let counts = vec![PlayCount {
            playcount: 2,
            skip_count: 3,
            last_skipped: 456,
            ..Default::default()
        }];
        merge_playcounts(&mut tracks, counts);
        assert_eq!((tracks[0].play_count, tracks[0].recent_playcount), (1, 2));
        assert_eq!((tracks[0].skip_count, tracks[0].recent_skipcount), (2, 3));
        assert_eq!(tracks[0].last_skipped, 123);
    }

    #[test]
    fn rating_sentinel_does_not_replace_track_rating() {
        for big_endian in [false, true] {
            let mut data = vec![0u8; 0x60 + 0x10];
            data[..4].copy_from_slice(if big_endian { b"pdhm" } else { b"mhdp" });
            let put = |data: &mut [u8], offset: usize, value: u32| {
                data[offset..offset + 4].copy_from_slice(&if big_endian {
                    value.to_be_bytes()
                } else {
                    value.to_le_bytes()
                });
            };
            put(&mut data, 4, 0x60);
            put(&mut data, 8, 0x10);
            put(&mut data, 12, 1);
            put(&mut data, 0x6c, u32::MAX);
            let counts = parse_play_counts(&data).unwrap();
            assert_eq!(counts[0].rating, None);
            let mut track = [Track {
                rating: 80,
                app_rating: 40,
                ..Default::default()
            }];
            merge_playcounts(&mut track, counts);
            assert_eq!((track[0].rating, track[0].app_rating), (80, 40));
            put(&mut data, 0x6c, 0);
            merge_playcounts(&mut track, parse_play_counts(&data).unwrap());
            assert_eq!((track[0].rating, track[0].app_rating), (0, 80));
        }
        for value in ["-1", "0"] {
            let xml = format!("<plist><dict><key>tracks</key><array><dict><key>persistentID</key><integer>42</integer><key>userRating</key><integer>{value}</integer></dict></array></dict></plist>");
            let counts = parse_playcounts_plist(xml.as_bytes()).unwrap();
            assert_eq!(counts[&42].rating, None);
            let mut track = [Track {
                dbid: 42,
                rating: 80,
                app_rating: 40,
                ..Default::default()
            }];
            merge_playcounts_by_dbid(&mut track, counts);
            assert_eq!((track[0].rating, track[0].app_rating), (80, 40));
        }
    }

    #[test]
    fn wide_ratings_preserve_libgpod_comparison_and_backup() {
        let mut data = build_play_counts(0);
        data[0x6c..0x70].copy_from_slice(&256u32.to_le_bytes());
        let mut tracks = [Track {
            rating: 0,
            app_rating: 40,
            ..Default::default()
        }];
        let parsed = parse_play_counts(&data).unwrap();
        assert_eq!(parsed[0].rating, Some(256));
        merge_playcounts(&mut tracks, parsed);
        assert_eq!((tracks[0].rating, tracks[0].app_rating), (256, 0));
        tracks[0].app_rating = 91;
        merge_playcounts(&mut tracks, parse_play_counts(&data).unwrap());
        assert_eq!((tracks[0].rating, tracks[0].app_rating), (256, 91));
        data[0x6c..0x70].copy_from_slice(&0xffff_fffeu32.to_le_bytes());
        let parsed = parse_play_counts(&data).unwrap();
        assert_eq!(parsed[0].rating, Some(-2));
        merge_playcounts(&mut tracks, parsed);
        assert_eq!((tracks[0].rating, tracks[0].app_rating), (0xffff_fffe, 0));

        let xml = br#"<plist><dict><key>tracks</key><array><dict><key>persistentID</key><integer>42</integer><key>userRating</key><integer>256</integer></dict></array></dict></plist>"#;
        let counts = parse_playcounts_plist(xml).unwrap();
        assert_eq!(counts[&42].rating, Some(256));
        tracks[0].dbid = 42;
        merge_playcounts_by_dbid(&mut tracks, counts);
        assert_eq!((tracks[0].rating, tracks[0].app_rating), (256, 254));
    }

    #[test]
    fn itunesstats_merge_does_not_apply_raw_skipped_fields() {
        let dir = TempDir::new();
        for format in [ItunesStatsFormat::Old, ItunesStatsFormat::New] {
            let data = match format {
                ItunesStatsFormat::Old => {
                    let mut data = vec![0u8; 24];
                    data[0] = 1;
                    data[6] = 18;
                    data[18] = 2;
                    data[21] = 5;
                    data
                }
                ItunesStatsFormat::New => {
                    let mut data = build_itunesstats(2);
                    data[24..28].copy_from_slice(&5u32.to_le_bytes());
                    data[28..32].copy_from_slice(&456u32.to_le_bytes());
                    data
                }
            };
            let parsed = parse_itunesstats_for_format(&data, format).unwrap();
            assert_eq!(parsed[0].skip_count, 5);
            std::fs::write(dir.path().join("iTunesStats"), data).unwrap();
            let mut tracks = [Track {
                play_count: 10,
                skip_count: 20,
                recent_skipcount: 9,
                last_skipped: 123,
                ..Default::default()
            }];
            merge_playcounts_from_dir_for_device(&mut tracks, dir.path(), 0, Some(format)).unwrap();
            assert_eq!((tracks[0].play_count, tracks[0].recent_playcount), (12, 2));
            assert_eq!(
                (
                    tracks[0].skip_count,
                    tracks[0].recent_skipcount,
                    tracks[0].last_skipped
                ),
                (20, 0, 123)
            );
        }
    }

    #[test]
    fn itunesstats_device_format_uses_extended_shadow_version() {
        let dir = TempDir::new();
        let device = dir.path().join("iPod_Control/Device");
        let itunes = dir.path().join("iPod_Control/iTunes");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&itunes).unwrap();
        let extended = device.join("SysInfoExtended");
        std::fs::write(
            &extended,
            b"<plist><dict><key>ShadowDBVersion</key><integer>1</integer></dict></plist>",
        )
        .unwrap();
        let format = itunesstats_format_for_mountpoint(dir.path(), None);
        assert_eq!(format, ItunesStatsFormat::Old);
        let mut old = vec![0u8; 24];
        old[0] = 1;
        old[6] = 18;
        old[18] = 7;
        std::fs::write(itunes.join("iTunesStats"), old).unwrap();
        let mut tracks = [Track::new()];
        merge_playcounts_from_dir_for_device(&mut tracks, &itunes, 0, Some(format)).unwrap();
        assert_eq!(tracks[0].recent_playcount, 7);
        std::fs::write(
            &extended,
            b"<plist><dict><key>ShadowDBVersion</key><integer>2</integer></dict></plist>",
        )
        .unwrap();
        let format = itunesstats_format_for_mountpoint(dir.path(), None);
        assert_eq!(format, ItunesStatsFormat::New);
        assert!(
            merge_playcounts_from_dir_for_device(&mut tracks, &itunes, 0, Some(format)).is_err()
        );
        assert_eq!(tracks[0].recent_playcount, 7);
    }

    #[test]
    fn timezone_applies_to_mac_dates_but_not_stats_or_zero() {
        let mut data = build_play_counts(1);
        data[0x64..0x68].copy_from_slice(&(MAC_EPOCH_DIFF as u32 + 5000).to_le_bytes());
        data[0x78..0x7c].copy_from_slice(&(MAC_EPOCH_DIFF as u32).to_le_bytes());
        let parsed = parse_play_counts_with_timezone(&data, 3600).unwrap();
        assert_eq!(
            (parsed[0].time_played, parsed[0].last_skipped),
            (1400, -3600)
        );
        let plist = format!("<plist><dict><key>tracks</key><array><dict><key>persistentID</key><integer>42</integer><key>playMacOSDate</key><integer>{}</integer><key>skipMacOSDate</key><integer>0</integer></dict></array></dict></plist>", MAC_EPOCH_DIFF + 5000);
        let parsed = parse_playcounts_plist_with_timezone(plist.as_bytes(), -3600).unwrap();
        assert_eq!(
            (parsed[&42].time_played, parsed[&42].last_skipped),
            (8600, 0)
        );

        let dir = TempDir::new();
        let mut stats = build_itunesstats(1);
        stats[20..24].copy_from_slice(&1234u32.to_le_bytes());
        std::fs::write(dir.path().join("iTunesStats"), stats).unwrap();
        let mut tracks = [Track::default()];
        merge_playcounts_from_dir_with_timezone(&mut tracks, dir.path(), 3600).unwrap();
        assert_eq!(tracks[0].time_played, 1234);
    }

    #[test]
    fn merge_playcounts_positional() {
        let pc = vec![
            PlayCount {
                playcount: 3,
                time_played: 1_000,
                bookmark_time: 0,
                rating: None,
                skip_count: 0,
                last_skipped: 0,
            },
            PlayCount {
                playcount: 0,
                ..Default::default()
            },
        ];
        let mut tracks = vec![
            Track {
                id: 1,
                play_count: 5,
                ..Default::default()
            },
            Track {
                id: 2,
                play_count: 2,
                ..Default::default()
            },
        ];
        merge_playcounts(&mut tracks, pc);
        assert_eq!(tracks[0].play_count, 8);
        assert_eq!(tracks[0].recent_playcount, 3);
        assert_eq!(tracks[0].time_played, 1_000);
        assert_eq!(tracks[1].play_count, 2); // playcount 0 → unchanged
        assert_eq!(tracks[1].recent_playcount, 0);
    }

    #[test]
    fn merge_playcounts_updates_rating() {
        let pc = vec![PlayCount {
            rating: Some(80),
            ..Default::default()
        }];
        let mut tracks = vec![Track {
            id: 1,
            rating: 60,
            ..Default::default()
        }];
        merge_playcounts(&mut tracks, pc);
        assert_eq!(tracks[0].rating, 80);
        assert_eq!(tracks[0].app_rating, 60);
    }

    #[test]
    fn merge_playcounts_by_dbid_matches_by_dbid() {
        let mut map = HashMap::new();
        map.insert(
            0xABCD_u64,
            PlayCount {
                playcount: 7,
                ..Default::default()
            },
        );
        let mut tracks = vec![
            Track {
                id: 1,
                dbid: 0xABCD,
                ..Default::default()
            },
            Track {
                id: 2,
                dbid: 0x1234,
                ..Default::default()
            },
        ];
        merge_playcounts_by_dbid(&mut tracks, map);
        assert_eq!(tracks[0].recent_playcount, 7);
        assert_eq!(tracks[1].recent_playcount, 0);
    }

    #[test]
    fn merge_playcounts_from_dir_prefers_play_counts_with_case_repair() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("play counts"), build_play_counts(2)).unwrap();
        std::fs::write(dir.path().join("iTunesStats"), build_itunesstats(9)).unwrap();

        let mut tracks = vec![Track {
            id: 1,
            play_count: 10,
            ..Default::default()
        }];

        let source = merge_playcounts_from_dir(&mut tracks, dir.path()).unwrap();

        assert_eq!(source, Some(PlayCountsSource::PlayCounts));
        assert_eq!(tracks[0].play_count, 12);
        assert_eq!(tracks[0].recent_playcount, 2);
    }

    #[test]
    fn merge_playcounts_from_dir_tiny_play_counts_blocks_fallback() {
        let dir = TempDir::new();
        std::fs::write(dir.path().join("Play Counts"), b"tiny").unwrap();
        std::fs::write(dir.path().join("iTunesStats"), build_itunesstats(9)).unwrap();

        let mut tracks = vec![Track {
            id: 1,
            play_count: 10,
            ..Default::default()
        }];

        let source = merge_playcounts_from_dir(&mut tracks, dir.path()).unwrap();

        assert_eq!(source, None);
        assert_eq!(tracks[0].play_count, 10);
        assert_eq!(tracks[0].recent_playcount, 0);
    }

    #[test]
    fn merge_playcounts_from_dir_uses_plist_by_dbid() {
        let dir = TempDir::new();
        let plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>tracks</key>
  <array>
    <dict>
      <key>persistentID</key><integer>85</integer>
      <key>playCount</key><integer>4</integer>
      <key>bookmarkTimeInMS</key><integer>1234</integer>
    </dict>
  </array>
</dict>
</plist>
"#;
        std::fs::write(dir.path().join("PlayCounts.plist"), plist).unwrap();

        let mut tracks = vec![
            Track {
                id: 1,
                dbid: 85,
                ..Default::default()
            },
            Track {
                id: 2,
                dbid: 99,
                ..Default::default()
            },
        ];

        let source = merge_playcounts_from_dir(&mut tracks, dir.path()).unwrap();

        assert_eq!(source, Some(PlayCountsSource::PlayCountsPlist));
        assert_eq!(tracks[0].recent_playcount, 4);
        assert_eq!(tracks[0].bookmark_time_ms, 1234);
        assert_eq!(tracks[1].recent_playcount, 0);
    }
}
