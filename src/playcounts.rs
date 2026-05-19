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

fn mac_to_unix(t: u32) -> i64 {
    t as i64 - MAC_EPOCH_DIFF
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
    /// `None` means the file did not include a rating entry for this slot.
    pub rating: Option<u8>,
    pub skip_count: u32,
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

    let mut result = Vec::with_capacity(entry_num);

    for i in 0..entry_num {
        let seek = header_length + i * entry_length;
        if data.len() < seek + entry_length {
            break;
        }
        let playcount = read_u32(seek).unwrap_or(0);
        let mac_time = read_u32(seek + 4).unwrap_or(0);
        let time_played = mac_to_unix(mac_time);
        let bookmark_time = read_u32(seek + 8).unwrap_or(0);
        let rating = if entry_length >= 0x10 {
            read_u32(seek + 12).map(|v| v as u8)
        } else {
            None
        };
        // unk16 at seek+16 (entry_length >= 0x14) — not exposed.
        let (skip_count, last_skipped) = if entry_length >= 0x1c {
            let sc = read_u32(seek + 20).unwrap_or(0);
            let mac_skip = read_u32(seek + 24).unwrap_or(0);
            (sc, mac_to_unix(mac_skip))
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
/// Detection heuristic: if the first 3 bytes read as a 24-bit LE value are ≥ 1
/// and the entry count from the 32-bit LE read at offset 0 gives a plausible
/// file size, use the new format; otherwise try old.  In practice callers
/// should use this function only when the filename is "iTunesStats".
pub fn parse_itunesstats(data: &[u8]) -> Result<Vec<PlayCount>> {
    if data.len() < 6 {
        return Ok(Vec::new());
    }

    // Attempt the new 32-bit format first (most common).
    // New format: entry_num at offset 0 (u32 LE), seek = 8, each entry has
    // entry_length (u32 LE) at seek+0.
    let read_u32_le = |off: usize| -> Option<u32> {
        let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_le_bytes(b))
    };
    let read_u24_le = |off: usize| -> Option<u32> {
        let b = data.get(off..off + 3)?;
        Some(b[0] as u32 | ((b[1] as u32) << 8) | ((b[2] as u32) << 16))
    };

    // Try new (32-bit) format: entry_num at 0, fixed seek start of 8.
    let new_entry_num = read_u32_le(0).unwrap_or(0) as usize;
    let mut plausible_new = false;
    if new_entry_num > 0 && data.len() >= 8 {
        let first_entry_len = read_u32_le(8).unwrap_or(0) as usize;
        if first_entry_len >= 32 && data.len() >= 8 + new_entry_num * first_entry_len {
            plausible_new = true;
        }
    }

    if plausible_new {
        // New iTunesStats format.
        let entry_num = new_entry_num;
        let mut result = Vec::with_capacity(entry_num);
        let mut seek = 8usize;
        for _ in 0..entry_num {
            if data.len() < seek + 4 {
                break;
            }
            let entry_length = read_u32_le(seek).unwrap_or(0) as usize;
            if entry_length < 32 || data.len() < seek + entry_length {
                break;
            }
            let bookmark_time = read_u32_le(seek + 4).unwrap_or(0);
            let playcount = read_u32_le(seek + 8).unwrap_or(0);
            let mac_time = read_u32_le(seek + 12).unwrap_or(0);
            let time_played = mac_to_unix(mac_time);
            let skip_count = read_u32_le(seek + 16).unwrap_or(0);
            let mac_skip = read_u32_le(seek + 20).unwrap_or(0);
            let last_skipped = mac_to_unix(mac_skip);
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
        return Ok(result);
    }

    // Old (24-bit Shuffle 2G) format.
    // entry_num at offset 0 as u24 LE; seek starts at 6.
    let entry_num = read_u24_le(0).unwrap_or(0) as usize;
    let mut result = Vec::with_capacity(entry_num);
    let mut seek = 6usize;
    for _ in 0..entry_num {
        if data.len() < seek + 3 {
            break;
        }
        let entry_length = read_u24_le(seek).unwrap_or(0) as usize;
        if entry_length < 18 || data.len() < seek + entry_length {
            break;
        }
        let bookmark_time = read_u24_le(seek + 3).unwrap_or(0);
        let playcount = read_u24_le(seek + 12).unwrap_or(0);
        let skip_count = read_u24_le(seek + 15).unwrap_or(0);
        result.push(PlayCount {
            playcount,
            time_played: 0, // old format has no time_played field
            bookmark_time,
            rating: None,
            skip_count,
            last_skipped: 0,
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
        let time_played = mac_to_unix(mac_time);
        let bookmark_time = get_i64("bookmarkTimeInMS") as u32;
        let skip_count = get_i64("skipCount") as u32;
        let mac_skip = get_i64("skipMacOSDate") as u32;
        let last_skipped = mac_to_unix(mac_skip);
        let raw_rating = get_i64("userRating") as u8;
        let rating = if raw_rating == 0 {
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

/// Positionally merge a Play Counts or iTunesStats list into tracks.
///
/// Entry `i` in `playcounts` corresponds to track `i` in `tracks`, matching
/// the positional merge in `get_mhit()`.  Excess entries are silently ignored.
///
/// For each merged track:
/// - `play_count` is incremented by the entry's `playcount`.
/// - `recent_playcount` is set to the entry's `playcount`.
/// - `time_played` is updated when the entry's `time_played` is non-zero.
/// - `bookmark_time_ms` is updated when the entry's `bookmark_time` is non-zero.
/// - `rating` is overwritten (and the old value saved to `app_rating`) when
///   the entry carries a rating.
/// - `skip_count` and `recent_skipcount` are updated similarly.
/// - `mark_unplayed` is cleared to `true` when `playcount` is non-zero.
pub fn merge_playcounts(tracks: &mut [Track], playcounts: Vec<PlayCount>) {
    for (track, pc) in tracks.iter_mut().zip(playcounts) {
        apply_playcount(track, &pc);
    }
}

/// Merge a PlayCounts.plist map into tracks by matching `track.dbid`.
///
/// Tracks whose `dbid` is not in the map are left unchanged.
pub fn merge_playcounts_by_dbid(tracks: &mut [Track], pmap: HashMap<u64, PlayCount>) {
    for track in tracks.iter_mut() {
        if let Some(pc) = pmap.get(&track.dbid) {
            apply_playcount(track, pc);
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
    let itunes_dir = itunes_dir.as_ref();

    if let Some(path) = crate::paths::resolve_path(itunes_dir, ["Play Counts"]) {
        if std::fs::metadata(&path)?.len() < 0x60 {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        let playcounts = parse_play_counts(&data)?;
        merge_playcounts(tracks, playcounts);
        return Ok(Some(PlayCountsSource::PlayCounts));
    }

    if let Some(path) = crate::paths::resolve_path(itunes_dir, ["iTunesStats"]) {
        if std::fs::metadata(&path)?.len() < 0x06 {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        let playcounts = parse_itunesstats(&data)?;
        merge_playcounts(tracks, playcounts);
        return Ok(Some(PlayCountsSource::ItunesStats));
    }

    if let Some(path) = crate::paths::resolve_path(itunes_dir, ["PlayCounts.plist"]) {
        if std::fs::metadata(&path)?.len() == 0 {
            return Ok(None);
        }
        let data = std::fs::read(path)?;
        let playcounts = parse_playcounts_plist(&data)?;
        merge_playcounts_by_dbid(tracks, playcounts);
        return Ok(Some(PlayCountsSource::PlayCountsPlist));
    }

    Ok(None)
}

fn apply_playcount(track: &mut Track, pc: &PlayCount) {
    if let Some(r) = pc.rating {
        if track.rating != r {
            track.app_rating = track.rating;
            track.rating = r;
        }
    }
    if pc.time_played != 0 {
        track.time_played = pc.time_played;
    }
    if pc.bookmark_time != 0 {
        track.bookmark_time_ms = pc.bookmark_time;
    }
    track.play_count += pc.playcount;
    if pc.playcount != 0 {
        track.mark_unplayed = true;
    }
    track.recent_playcount = pc.playcount;
    track.skip_count += pc.skip_count;
    track.recent_skipcount = pc.skip_count;
    if pc.last_skipped != 0 {
        track.last_skipped = pc.last_skipped;
    }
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
