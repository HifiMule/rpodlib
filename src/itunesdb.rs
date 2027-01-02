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

//! iTunesDB binary parser and serializer.
//!
//! Ports the read path from `gtkpod-libgpod/src/itdb_itunesdb.c`.
//! Handles the `mhbd` → `mhsd` → `mhlt`/`mhlp` → `mhit`/`mhyp`/`mhip` chain.
//!
//! Artwork thumbnail item helpers and hash primitives live in `image` and `hash`.
//! Full ArtworkDB parse/write and hash72/hashAB device signing are still separate slices.

mod artwork_cache;
mod thumbnail_batch;
mod thumbnail_stream;
pub use artwork_cache::{ArtworkCache, ThumbnailMemoryUsage};
pub use thumbnail_batch::{TrackThumbnailRequest, TrackThumbnailResult};

use crate::paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_itunes_dir, get_itunesdb_path, get_music_dir,
    musicdirs_number_by_mountpoint, resolve_path,
};
use crate::{chapterdata::ChapterData, Error, ErrorKind, Result};
use std::cmp::Reverse;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Seconds between the Mac OS classic epoch (1904-01-01) and Unix epoch.
const MAC_EPOCH_DIFF: i64 = 2_082_844_800;
/// Manual playlist order. Matches `ITDB_PSO_MANUAL` in `itdb.h`.
const PLAYLIST_SORT_MANUAL: u32 = 1;

fn create_device_write_stage(itunes: &Path, next_stage: &AtomicU64) -> Result<PathBuf> {
    loop {
        let stage = itunes.join(format!(
            "{}{}-{}",
            crate::sqlite::DEVICE_WRITE_STAGE_PREFIX,
            std::process::id(),
            next_stage.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&stage) {
            Ok(()) => return Ok(stage),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

fn mac_to_unix(t: u32, timezone_shift: i32) -> i64 {
    if t == 0 {
        0
    } else {
        t as i64 - MAC_EPOCH_DIFF - i64::from(timezone_shift)
    }
}

pub(crate) fn unix_to_mac(t: i64, timezone_shift: i32) -> u32 {
    if t == 0 {
        0
    } else {
        t.wrapping_add(MAC_EPOCH_DIFF)
            .wrapping_add(i64::from(timezone_shift)) as u32
    }
}

fn itunes_err(msg: impl Into<String>) -> Error {
    Error::parse(ErrorKind::ItunesDb, msg)
}

/// Convert an iTunesDB filetype string to the iTunesSD filetype code.
///
/// Mirrors `convert_filetype()` in `itdb_itunesdb.c`.
/// Returns `0x01` (MP3/default), `0x02` (AAC/MP4/M4A), or `0x04` (WAV).
fn itunessd_filetype_code(filetype: Option<&str>) -> u32 {
    let ft = filetype.unwrap_or("");
    if ["AAC", "MP4", "M4A", "aac", "mp4", "m4a"]
        .iter()
        .any(|s| ft.contains(s))
    {
        0x02
    } else if ft.contains("WAV") || ft.contains("wav") {
        0x04
    } else {
        0x01
    }
}

// MHOD type IDs — matches the `MHOD_ID` enum in itdb_itunesdb.c.
const MHOD_TITLE: u32 = 1;
const MHOD_PATH: u32 = 2;
const MHOD_ALBUM: u32 = 3;
const MHOD_ARTIST: u32 = 4;
const MHOD_GENRE: u32 = 5;
const MHOD_FILETYPE: u32 = 6;
const MHOD_COMMENT: u32 = 8;
const MHOD_CATEGORY: u32 = 9;
const MHOD_COMPOSER: u32 = 12;
const MHOD_GROUPING: u32 = 13;
const MHOD_DESCRIPTION: u32 = 14;
const MHOD_PODCASTURL: u32 = 15;
const MHOD_PODCASTRSS: u32 = 16;
const MHOD_SUBTITLE: u32 = 18;
const MHOD_TVSHOW: u32 = 19;
const MHOD_TVEPISODE: u32 = 20;
const MHOD_TVNETWORK: u32 = 21;
const MHOD_ALBUMARTIST: u32 = 22;
const MHOD_SORT_ARTIST: u32 = 23;
const MHOD_KEYWORDS: u32 = 24;
const MHOD_SORT_TITLE: u32 = 27;
const MHOD_SORT_ALBUM: u32 = 28;
const MHOD_SORT_ALBUMARTIST: u32 = 29;
const MHOD_SORT_COMPOSER: u32 = 30;
const MHOD_SORT_TVSHOW: u32 = 31;
/// Position-in-playlist MHOD, attached to each mhip entry.
const MHOD_PLAYLIST_POS: u32 = 100;
/// Chapter data MHOD (QuickTime atom payload).  Strings inside are UTF-16 BE.
const MHOD_CHAPTERDATA: u32 = 17;
/// Smart-playlist preferences MHOD.
const MHOD_SPLPREF: u32 = 50;
/// Smart-playlist rules MHOD; payload starts with a big-endian `SLst` block.
const MHOD_SPLRULES: u32 = 51;
/// The tracks of the main playlist in one sorting order.
const MHOD_LIBRARY_INDEX: u32 = 52;
/// Where each letter starts in the order before it.
const MHOD_LIBRARY_JUMPS: u32 = 53;

// ---------------------------------------------------------------------------
// Binary reader
// ---------------------------------------------------------------------------

/// Byte-level reader for the iTunes binary format.
///
/// Standard iPods use little-endian integers and four-CC magic bytes in normal
/// byte order (`b"mhbd"`).  Old mobile phones write a big-endian file with
/// reversed magic bytes (`b"dbhm"`).  The `reversed` flag switches between the
/// two modes uniformly, matching `fcontents_set_reversed` in the C code.
struct Reader<'a> {
    data: &'a [u8],
    reversed: bool,
    timezone_shift: i32,
}

impl<'a> Reader<'a> {
    /// Auto-detect endianness from the first four bytes and construct a reader.
    /// Returns `None` if the magic is not recognized as an iTunesDB.
    fn from_bytes(data: &'a [u8]) -> Option<Self> {
        Self::from_magic(data, b"mhbd")
    }

    fn from_magic(data: &'a [u8], magic: &[u8; 4]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let reversed_magic = [magic[3], magic[2], magic[1], magic[0]];
        if &data[..4] == magic {
            Some(Self {
                data,
                reversed: false,
                timezone_shift: 0,
            })
        } else if data[..4] == reversed_magic {
            Some(Self {
                data,
                reversed: true,
                timezone_shift: 0,
            })
        } else {
            None
        }
    }

    /// Returns `true` if `magic` (in canonical LE order) is present at `off`.
    /// When `reversed`, the on-disk bytes are in the opposite order.
    fn check_magic(&self, off: usize, magic: &[u8; 4]) -> bool {
        let Some(s) = self.data.get(off..off + 4) else {
            return false;
        };
        if self.reversed {
            s == [magic[3], magic[2], magic[1], magic[0]]
        } else {
            s == magic
        }
    }

    fn u8_at(&self, off: usize) -> Option<u8> {
        self.data.get(off).copied()
    }

    fn u16_at(&self, off: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(off..off + 2)?.try_into().ok()?;
        Some(if self.reversed {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32_at(&self, off: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(off..off + 4)?.try_into().ok()?;
        Some(if self.reversed {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    fn i32_at(&self, off: usize) -> Option<i32> {
        self.u32_at(off).map(|v| v as i32)
    }

    fn u64_at(&self, off: usize) -> Option<u64> {
        let b: [u8; 8] = self.data.get(off..off + 8)?.try_into().ok()?;
        Some(if self.reversed {
            u64::from_be_bytes(b)
        } else {
            u64::from_le_bytes(b)
        })
    }

    fn f32_at(&self, off: usize) -> Option<f32> {
        let b: [u8; 4] = self.data.get(off..off + 4)?.try_into().ok()?;
        Some(if self.reversed {
            f32::from_be_bytes(b)
        } else {
            f32::from_le_bytes(b)
        })
    }

    // Chapter-data atoms are always big-endian regardless of file endianness.
    fn u32_be_at(&self, off: usize) -> Option<u32> {
        let b: [u8; 4] = self.data.get(off..off + 4)?.try_into().ok()?;
        Some(u32::from_be_bytes(b))
    }

    fn u16_be_at(&self, off: usize) -> Option<u16> {
        let b: [u8; 2] = self.data.get(off..off + 2)?.try_into().ok()?;
        Some(u16::from_be_bytes(b))
    }

    fn u64_be_at(&self, off: usize) -> Option<u64> {
        let b: [u8; 8] = self.data.get(off..off + 8)?.try_into().ok()?;
        Some(u64::from_be_bytes(b))
    }

    fn i64_be_at(&self, off: usize) -> Option<i64> {
        self.u64_be_at(off).map(|v| v as i64)
    }

    // Check a QuickTime-style four-byte atom type stored in raw (non-endian) byte order.
    fn raw_magic_at(&self, off: usize, magic: &[u8; 4]) -> bool {
        self.data.get(off..off + 4).is_some_and(|s| s == magic)
    }
}

// ---------------------------------------------------------------------------
// Binary writer
// ---------------------------------------------------------------------------

struct Writer {
    buf: Vec<u8>,
    timezone_shift: i32,
}

impl Writer {
    fn new() -> Self {
        Writer {
            buf: Vec::new(),
            timezone_shift: 0,
        }
    }
    fn pos(&self) -> usize {
        self.buf.len()
    }
    fn put_u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn put_u16_le(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u32_le(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u32_be(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn put_i32_le(&mut self, v: i32) {
        self.put_u32_le(v as u32);
    }
    fn put_u64_le(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u64_be(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn put_i64_be(&mut self, v: i64) {
        self.put_u64_be(v as u64);
    }
    fn put_f32_le(&mut self, v: f32) {
        self.put_u32_le(v.to_bits());
    }
    fn put_zeros(&mut self, n: usize) {
        self.buf.extend(std::iter::repeat_n(0u8, n));
    }
    fn put_bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    fn put_header(&mut self, tag: &[u8; 4]) {
        self.buf.extend_from_slice(tag);
    }
    fn put_u16_be(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }
    fn put_u24_be(&mut self, v: u32) {
        self.buf.push(((v >> 16) & 0xff) as u8);
        self.buf.push(((v >> 8) & 0xff) as u8);
        self.buf.push((v & 0xff) as u8);
    }
    /// Seek-back fill: write v at a previously-reserved position.
    fn fill_u32_le_at(&mut self, pos: usize, v: u32) {
        self.buf[pos..pos + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn fill_u32_be_at(&mut self, pos: usize, v: u32) {
        self.buf[pos..pos + 4].copy_from_slice(&v.to_be_bytes());
    }
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A single track entry from the iTunesDB.
///
/// Field names and semantics mirror `Itdb_Track` in `itdb.h`.  Timestamps are
/// Unix epoch seconds; a value of 0 or negative may indicate an absent or
/// pre-Unix-epoch timestamp.
#[derive(Debug, Clone, Default)]
pub struct Track {
    /// iPod-internal track ID (foreign key used by playlists).
    pub id: u32,

    // String fields (from mhod entries following the mhit header).
    pub title: Option<String>,
    /// Path on the iPod filesystem (special colon-separated format).
    pub ipod_path: Option<String>,
    pub album: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub composer: Option<String>,
    pub genre: Option<String>,
    pub filetype: Option<String>,
    pub comment: Option<String>,
    pub category: Option<String>,
    pub grouping: Option<String>,
    pub description: Option<String>,
    pub podcasturl: Option<String>,
    pub podcastrss: Option<String>,
    pub subtitle: Option<String>,
    pub tvshow: Option<String>,
    pub tvepisode: Option<String>,
    pub tvnetwork: Option<String>,
    pub keywords: Option<String>,
    pub sort_artist: Option<String>,
    pub sort_title: Option<String>,
    pub sort_album: Option<String>,
    pub sort_album_artist: Option<String>,
    pub sort_composer: Option<String>,
    pub sort_tvshow: Option<String>,

    // Format type fields (from mhit fixed header bytes 28-29).
    /// VBR flag for MP3: 0x01 = VBR, 0x00 = CBR. Stored at mhit offset 0x1C.
    pub type1: u8,
    /// Format flag: 0x01 = MP3, 0x00 = AAC. Stored at mhit offset 0x1D.
    pub type2: u8,
    /// Low 16 bits of packed sample rate field (mhit offset 0x3C bits [15:0]).
    pub sample_rate_low: u16,

    // Numeric fields (from the fixed-size mhit header).
    /// File size in bytes.
    pub size: u32,
    /// Track duration in milliseconds.
    pub duration_ms: u32,
    pub track_number: u32,
    pub track_count: u32,
    /// Disc number within a multi-disc release.
    pub disc_number: u32,
    /// Total disc count within a multi-disc release.
    pub disc_count: u32,
    pub year: u32,
    pub bitrate: u32,
    pub sample_rate: u16,
    pub volume: i32,
    pub start_time_ms: u32,
    pub stop_time_ms: u32,
    pub sound_check: u32,
    pub play_count: u32,
    pub play_count2: u32,
    pub time_modified: i64,
    pub time_played: i64,
    pub time_added: i64,
    pub bookmark_time_ms: u32,
    pub dbid: u64,
    /// `true` when the track is checked (enabled) in iTunes.
    /// Stored as 0=checked, 1=unchecked in the binary format.
    pub checked: bool,
    /// In-memory rating, matching libgpod's 32-bit field. The iTunesDB record
    /// stores only the low byte.
    pub rating: u32,
    pub app_rating: u8,
    pub bpm: u16,
    pub artwork_count: u16,
    /// Unknown field at binary offset 126.  Always 0xffff for MP3/AAC,
    /// 0x0001 for Audible, 0x0000 for WAV and unrecognised formats.
    pub unk126: u16,
    pub artwork_size: u32,
    /// ArtworkDB record ID associated with this track, or zero when unknown.
    /// This is populated from ArtworkDB rather than the iTunesDB track header.
    pub artwork_id: u32,
    /// Source image waiting to be generated at the next artwork write.
    pub pending_artwork: Option<crate::artwork::Thumb>,
    /// Source timestamp captured by the thumbnail setters. Clear it when
    /// assigning a new source directly to `pending_artwork`.
    pub pending_artwork_timestamp: Option<crate::artwork::PendingPhotoTimestamp>,
    pub sample_rate2: f32,
    pub time_released: i64,
    /// Unknown field at binary offset 144.  Values: 0x000c (MP3), 0x0033 (AAC),
    /// 0x0029 (Audible), 0x0000 (WAV/other).
    pub unk144: u16,
    pub explicit_flag: u16,
    pub compilation: bool,
    pub visible: bool,
    pub drm_user_id: u32,
    /// Four-character file type code (e.g. `M4A `, `MP3 `).
    pub filetype_marker: u32,

    // Extended fields (available when mhit header_len >= 0xf4).
    pub skip_count: u32,
    pub last_skipped: i64,
    pub has_artwork: u8,
    pub skip_when_shuffling: bool,
    pub remember_playback_position: bool,
    pub dbid2: u64,
    pub lyrics_flag: bool,
    pub is_movie: bool,
    pub mark_unplayed: bool,
    /// Pre-gap sample count for gapless playback (iTunes 6+).
    pub pregap: u32,
    /// Total PCM sample count in the file, used for gapless playback.
    pub samplecount: u64,
    /// Post-gap sample count for gapless playback.
    pub postgap: u32,
    pub media_type: u32,
    pub season_number: u32,
    pub episode_number: u32,

    // Gapless fields (available when mhit header_len >= 0x148).
    /// Encoder delay/padding value written by iTunes for gapless playback.
    pub gapless_data: u32,
    /// Non-zero if this track is part of a gapless sequence.
    pub gapless_track_flag: u16,
    /// Non-zero if the entire album should play gaplessly.
    pub gapless_album_flag: u16,

    // Sparse-artwork link (available when mhit header_len >= 0x184).
    /// Links this track to its `mhii` artwork record on fat-nano / iPod Classic.
    pub mhii_link: u32,

    /// Chapter navigation data, present on audiobooks and enhanced podcasts.
    pub chapterdata: Option<ChapterData>,

    // Play Counts file merge results — zero until merged via playcounts module.
    /// Plays added from the most-recent "Play Counts" / "iTunesStats" file.
    pub recent_playcount: u32,
    /// Skips added from the most-recent "Play Counts" / "iTunesStats" file.
    pub recent_skipcount: u32,
    /// Whether this track's media file is already present on the iPod.
    ///
    /// Tracks parsed from an iTunesDB are marked transferred, matching
    /// libgpod's import path. Newly constructed tracks default to false until
    /// caller-side sync/transfer code marks them complete.
    pub transferred: bool,
}

/// A playlist entry from the iTunesDB.
#[derive(Debug, Clone)]
pub struct Playlist {
    pub id: u64,
    pub name: String,
    /// `true` for the master playlist (contains all tracks, not visible on device).
    pub is_master: bool,
    /// `true` for the Podcasts special playlist.
    pub is_podcast: bool,
    pub sort_order: u32,
    pub timestamp: i64,
    /// Track IDs in playlist order (sorted by ascending `track_pos` from mhip/mhod).
    pub track_ids: Vec<u32>,
    /// Set when either MHOD_SPLPREF (50) or MHOD_SPLRULES (51) is present.
    pub is_spl: bool,
    /// Smart-playlist preferences, present when MHOD type 50 is in the mhyp.
    pub spl_pref: Option<SplPref>,
    /// Smart-playlist rules block, present when MHOD type 51 is in the mhyp.
    pub spl_rules: Option<SplRules>,
    /// `mhsd` type-5 playlist subtype from the extended `mhyp` header.
    ///
    /// Libgpod stores these playlists separately from the normal playlist
    /// list. `None` means the playlist came from the normal type-2/type-3
    /// playlist section.
    pub mhsd5_type: Option<u16>,
}

// ---------------------------------------------------------------------------
// Smart playlist types — mirrors Itdb_SPLPref / Itdb_SPLRule / Itdb_SPLRules
// ---------------------------------------------------------------------------

/// Whether a smart playlist requires all rules to match or any rule to match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplMatch {
    And = 0,
    Or = 1,
}

impl SplMatch {
    fn from_u32(v: u32) -> Self {
        if v == 0 {
            SplMatch::And
        } else {
            SplMatch::Or
        }
    }

    pub(crate) fn as_u32(self) -> u32 {
        match self {
            SplMatch::And => 0,
            SplMatch::Or => 1,
        }
    }
}

/// Unit used when a smart playlist limits the number of tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitType {
    Minutes,
    Mb,
    Songs,
    Hours,
    Gb,
    Unknown(u8),
}

impl LimitType {
    fn from_u8(v: u8) -> Self {
        match v {
            0x01 => Self::Minutes,
            0x02 => Self::Mb,
            0x03 => Self::Songs,
            0x04 => Self::Hours,
            0x05 => Self::Gb,
            _ => Self::Unknown(v),
        }
    }

    pub(crate) fn as_u8(self) -> u8 {
        match self {
            Self::Minutes => 0x01,
            Self::Mb => 0x02,
            Self::Songs => 0x03,
            Self::Hours => 0x04,
            Self::Gb => 0x05,
            Self::Unknown(v) => v,
        }
    }
}

/// Sort order for the limit selection in a smart playlist.
///
/// The "Least*" and "Lowest*" variants have the same raw value as their
/// "Most*"/"Highest*" counterparts with the high bit set, matching the
/// `limitsort_opposite` flag described in `itdb.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSort {
    Random,
    SongName,
    Album,
    Artist,
    Genre,
    MostRecentlyAdded,
    LeastRecentlyAdded,
    MostOftenPlayed,
    LeastOftenPlayed,
    MostRecentlyPlayed,
    LeastRecentlyPlayed,
    HighestRating,
    LowestRating,
    Unknown(u32),
}

impl LimitSort {
    fn from_u32(v: u32) -> Self {
        match v {
            0x02 => Self::Random,
            0x03 => Self::SongName,
            0x04 => Self::Album,
            0x05 => Self::Artist,
            0x07 => Self::Genre,
            0x10 => Self::MostRecentlyAdded,
            0x80000010 => Self::LeastRecentlyAdded,
            0x14 => Self::MostOftenPlayed,
            0x80000014 => Self::LeastOftenPlayed,
            0x15 => Self::MostRecentlyPlayed,
            0x80000015 => Self::LeastRecentlyPlayed,
            0x17 => Self::HighestRating,
            0x80000017 => Self::LowestRating,
            _ => Self::Unknown(v),
        }
    }

    pub(crate) fn as_u32(self) -> u32 {
        match self {
            Self::Random => 0x02,
            Self::SongName => 0x03,
            Self::Album => 0x04,
            Self::Artist => 0x05,
            Self::Genre => 0x07,
            Self::MostRecentlyAdded => 0x10,
            Self::LeastRecentlyAdded => 0x80000010,
            Self::MostOftenPlayed => 0x14,
            Self::LeastOftenPlayed => 0x80000014,
            Self::MostRecentlyPlayed => 0x15,
            Self::LeastRecentlyPlayed => 0x80000015,
            Self::HighestRating => 0x17,
            Self::LowestRating => 0x80000017,
            Self::Unknown(v) => v,
        }
    }
}

/// Field identifier for a smart-playlist rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplField(pub u32);

/// Action code for a smart-playlist rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplAction(pub u32);

impl SplAction {
    /// Return `true` when this action code is known to libgpod.
    ///
    /// Mirrors `itdb_spl_action_known()` in `itdb_playlist.c`.  "Known" here
    /// only means libgpod recognises the action code; a known action may still
    /// be invalid for a particular field type.  Use [`SplRule::action_type`]
    /// for field/action compatibility.
    pub fn is_known(self) -> bool {
        matches!(
            self.0,
            ACTION_IS_INT
                | ACTION_IS_GREATER_THAN
                | ACTION_IS_LESS_THAN
                | ACTION_IS_IN_THE_RANGE
                | ACTION_IS_IN_THE_LAST
                | ACTION_BINARY_AND
                | ACTION_BINARY_UNKNOWN1
                | ACTION_IS_STRING
                | ACTION_CONTAINS
                | ACTION_STARTS_WITH
                | ACTION_ENDS_WITH
                | ACTION_IS_NOT_INT
                | ACTION_IS_NOT_GREATER_THAN
                | ACTION_IS_NOT_LESS_THAN
                | ACTION_IS_NOT_IN_THE_RANGE
                | ACTION_IS_NOT_IN_THE_LAST
                | ACTION_NOT_BINARY_AND
                | ACTION_BINARY_UNKNOWN2
                | ACTION_IS_NOT
                | ACTION_DOES_NOT_CONTAIN
                | ACTION_DOES_NOT_START_WITH
                | ACTION_DOES_NOT_END_WITH
        )
    }
}

/// Logical category of a smart-playlist field, derived from its field identifier.
///
/// Mirrors `ItdbSPLFieldType` and `itdb_splr_get_field_type()` in `itdb_playlist.c`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplFieldType {
    String,
    Int,
    Boolean,
    Date,
    Playlist,
    BinaryAnd,
    Unknown,
}

impl SplField {
    /// Derive the logical field type, matching `itdb_splr_get_field_type()`.
    pub fn field_type(self) -> SplFieldType {
        match self.0 {
            // String fields
            0x02 | 0x03 | 0x04 | 0x08 | 0x09 | 0x0e | 0x12 | 0x27 | 0x36 | 0x37 | 0x3e | 0x47
            | 0x4e | 0x4f | 0x50 | 0x51 | 0x52 | 0x53 => SplFieldType::String,
            // Int fields
            0x05 | 0x06 | 0x07 | 0x0b | 0x0c | 0x0d | 0x16 | 0x18 | 0x19 | 0x23 | 0x39 | 0x3f
            | 0x44 | 0x5a => SplFieldType::Int,
            // Boolean fields
            0x1f | 0x29 => SplFieldType::Boolean,
            // Date fields
            0x0a | 0x10 | 0x17 | 0x45 => SplFieldType::Date,
            // Playlist
            0x28 => SplFieldType::Playlist,
            // Binary AND (video kind)
            0x3c => SplFieldType::BinaryAnd,
            _ => SplFieldType::Unknown,
        }
    }
}

/// Value payload for a smart-playlist rule.
///
/// String rules carry the comparison text; all other rules carry from/to
/// numeric/date ranges.  Date `fromvalue`/`tovalue` with action types
/// `IS_INT` through `IS_LESS_THAN` and `IS_IN_THE_RANGE` are Mac-to-Unix
/// converted when parsed, matching the C parser behaviour.
#[derive(Debug, Clone)]
pub enum SplRuleValue {
    String(String),
    Numeric {
        fromvalue: u64,
        fromdate: i64,
        fromunits: u64,
        tovalue: u64,
        todate: i64,
        tounits: u64,
        unk052: u32,
        unk056: u32,
        unk060: u32,
        unk064: u32,
        unk068: u32,
    },
}

/// The resolved action-type category for a smart playlist rule.
///
/// Mirrors `ItdbSPLActionType` in `itdb.h` and the return values of
/// `itdb_splr_get_action_type()` in `itdb_playlist.c`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplActionType {
    String,
    Int,
    Date,
    RangeInt,
    RangeDate,
    InTheLast,
    Playlist,
    None,
    BinaryAnd,
    Invalid,
    Unknown,
}

/// A single rule within a smart playlist.
#[derive(Debug, Clone)]
pub struct SplRule {
    pub field: SplField,
    pub action: SplAction,
    pub value: SplRuleValue,
}

/// Smart-playlist limit and live-update preferences.  Mirrors `Itdb_SPLPref`.
#[derive(Debug, Clone)]
pub struct SplPref {
    /// Automatically re-evaluate rules when tracks are added/removed.
    pub live_update: bool,
    /// Match the rules when `true`.
    pub check_rules: bool,
    /// Apply the track limit when `true`.
    pub check_limits: bool,
    pub limit_type: LimitType,
    pub limit_sort: LimitSort,
    pub limit_value: u32,
    pub match_checked_only: bool,
}

/// The full set of rules for a smart playlist.  Mirrors `Itdb_SPLRules`.
#[derive(Debug, Clone)]
pub struct SplRules {
    pub unk004: u32,
    pub match_operator: SplMatch,
    pub rules: Vec<SplRule>,
}

// ---------------------------------------------------------------------------
// Smart playlist rule evaluation — mirrors itdb_splr_eval() in itdb_playlist.c
// ---------------------------------------------------------------------------

// SplAction constants (ItdbSPLAction from itdb.h).
const ACTION_IS_INT: u32 = 0x00000001;
const ACTION_IS_GREATER_THAN: u32 = 0x00000010;
const ACTION_IS_LESS_THAN: u32 = 0x00000040;
const ACTION_IS_IN_THE_RANGE: u32 = 0x00000100;
const ACTION_IS_IN_THE_LAST: u32 = 0x00000200;
const ACTION_BINARY_AND: u32 = 0x00000400;
const ACTION_BINARY_UNKNOWN1: u32 = 0x00000800;
const ACTION_IS_STRING: u32 = 0x01000001;
const ACTION_CONTAINS: u32 = 0x01000002;
const ACTION_STARTS_WITH: u32 = 0x01000004;
const ACTION_ENDS_WITH: u32 = 0x01000008;
const ACTION_IS_NOT_INT: u32 = 0x02000001;
const ACTION_IS_NOT_GREATER_THAN: u32 = 0x02000010;
const ACTION_IS_NOT_LESS_THAN: u32 = 0x02000040;
const ACTION_IS_NOT_IN_THE_RANGE: u32 = 0x02000100;
const ACTION_IS_NOT_IN_THE_LAST: u32 = 0x02000200;
const ACTION_NOT_BINARY_AND: u32 = 0x02000400;
const ACTION_BINARY_UNKNOWN2: u32 = 0x02000800;
const ACTION_IS_NOT: u32 = 0x03000001;
const ACTION_DOES_NOT_CONTAIN: u32 = 0x03000002;
const ACTION_DOES_NOT_START_WITH: u32 = 0x03000004;
const ACTION_DOES_NOT_END_WITH: u32 = 0x03000008;

// SplField constants (ItdbSPLField from itdb.h).
const FIELD_SONG_NAME: u32 = 0x02;
const FIELD_ALBUM: u32 = 0x03;
const FIELD_ARTIST: u32 = 0x04;
const FIELD_BITRATE: u32 = 0x05;
const FIELD_SAMPLE_RATE: u32 = 0x06;
const FIELD_YEAR: u32 = 0x07;
const FIELD_GENRE: u32 = 0x08;
const FIELD_KIND: u32 = 0x09;
const FIELD_DATE_MODIFIED: u32 = 0x0a;
const FIELD_TRACKNUMBER: u32 = 0x0b;
const FIELD_SIZE: u32 = 0x0c;
const FIELD_TIME: u32 = 0x0d;
const FIELD_COMMENT: u32 = 0x0e;
const FIELD_DATE_ADDED: u32 = 0x10;
const FIELD_COMPOSER: u32 = 0x12;
const FIELD_PLAYCOUNT: u32 = 0x16;
const FIELD_LAST_PLAYED: u32 = 0x17;
const FIELD_DISC_NUMBER: u32 = 0x18;
const FIELD_RATING: u32 = 0x19;
const FIELD_COMPILATION: u32 = 0x1f;
const FIELD_BPM: u32 = 0x23;
const FIELD_GROUPING: u32 = 0x27;
const FIELD_PLAYLIST: u32 = 0x28;
const FIELD_TVSHOW: u32 = 0x3e;
const FIELD_SEASON_NR: u32 = 0x3f;
const FIELD_SKIPCOUNT: u32 = 0x44;
const FIELD_LAST_SKIPPED: u32 = 0x45;
const FIELD_ALBUMARTIST: u32 = 0x47;
const FIELD_VIDEO_KIND: u32 = 0x3c;

/// Magic sentinel used by IS_IN_THE_LAST / IS_NOT_IN_THE_LAST rule values.
/// Matches `ITDB_SPL_DATE_IDENTIFIER` in `itdb.h`.
const DATE_IDENTIFIER: u64 = 0x2dae_2dae_2dae_2dae;

/// Track media-type bit for audiobook tracks.
///
/// Matches `ITDB_MEDIATYPE_AUDIOBOOK` in `itdb.h`.
pub const MEDIA_TYPE_AUDIOBOOK: u32 = 1 << 3;

/// Track media-type bit for podcast tracks.
///
/// Matches `ITDB_MEDIATYPE_PODCAST` in `itdb.h`.
pub const MEDIA_TYPE_PODCAST: u32 = 1 << 2;

impl SplRule {
    /// Create libgpod's default new smart-playlist rule:
    /// Artist contains `<empty string>`.
    ///
    /// Mirrors `itdb_splr_new()` in `itdb_playlist.c`.
    pub fn new_default() -> Self {
        Self {
            field: SplField(FIELD_ARTIST),
            action: SplAction(ACTION_CONTAINS),
            value: SplRuleValue::String(String::new()),
        }
    }

    /// Derive the resolved action-type category for this rule.
    ///
    /// Mirrors `itdb_splr_get_action_type()` in `itdb_playlist.c`.
    pub fn action_type(&self) -> SplActionType {
        let action = self.action.0;
        // String action codes
        let is_string_action = matches!(
            action,
            ACTION_IS_STRING
                | ACTION_IS_NOT
                | ACTION_CONTAINS
                | ACTION_DOES_NOT_CONTAIN
                | ACTION_STARTS_WITH
                | ACTION_DOES_NOT_START_WITH
                | ACTION_ENDS_WITH
                | ACTION_DOES_NOT_END_WITH
        );
        let is_int_single = matches!(
            action,
            ACTION_IS_INT
                | ACTION_IS_NOT_INT
                | ACTION_IS_GREATER_THAN
                | ACTION_IS_NOT_GREATER_THAN
                | ACTION_IS_LESS_THAN
                | ACTION_IS_NOT_LESS_THAN
        );
        let is_int_range = matches!(action, ACTION_IS_IN_THE_RANGE | ACTION_IS_NOT_IN_THE_RANGE);
        let is_in_the_last = matches!(action, ACTION_IS_IN_THE_LAST | ACTION_IS_NOT_IN_THE_LAST);
        let is_binary = matches!(action, ACTION_BINARY_AND | ACTION_NOT_BINARY_AND);

        match self.field.field_type() {
            SplFieldType::String => {
                if is_string_action {
                    SplActionType::String
                } else if is_int_single || is_int_range || is_in_the_last || is_binary {
                    SplActionType::Invalid
                } else {
                    SplActionType::Unknown
                }
            }
            SplFieldType::Int => {
                if is_int_single {
                    SplActionType::Int
                } else if is_int_range {
                    SplActionType::RangeInt
                } else if is_string_action || is_in_the_last || is_binary {
                    SplActionType::Invalid
                } else {
                    SplActionType::Unknown
                }
            }
            SplFieldType::Boolean => SplActionType::None,
            SplFieldType::Date => {
                if is_int_single {
                    SplActionType::Date
                } else if is_in_the_last {
                    SplActionType::InTheLast
                } else if is_int_range {
                    SplActionType::RangeDate
                } else if is_string_action || is_binary {
                    SplActionType::Invalid
                } else {
                    SplActionType::Unknown
                }
            }
            SplFieldType::BinaryAnd => {
                if is_binary {
                    SplActionType::BinaryAnd
                } else {
                    // BINARY_UNKNOWN1/2 and all other actions → Unknown or Invalid
                    SplActionType::Unknown
                }
            }
            SplFieldType::Playlist => {
                if matches!(action, ACTION_IS_INT | ACTION_IS_NOT_INT) {
                    SplActionType::Playlist
                } else {
                    SplActionType::Invalid
                }
            }
            SplFieldType::Unknown => SplActionType::Unknown,
        }
    }

    /// Normalise the rule's value fields to match the canonical form for
    /// its action type.
    ///
    /// Mirrors `itdb_splr_validate()` in `itdb_playlist.c`.  Returns `false`
    /// when `action_type()` is `Invalid` or `Unknown` (no-op for those cases,
    /// matching the C `g_return_if_fail`), `true` otherwise.
    pub fn validate(&mut self) -> bool {
        match self.action_type() {
            SplActionType::Invalid | SplActionType::Unknown => return false,
            SplActionType::String | SplActionType::None => {
                // Zero all numeric sub-fields; keep String variant as-is.
                if let SplRuleValue::Numeric {
                    ref mut fromvalue,
                    ref mut fromdate,
                    ref mut fromunits,
                    ref mut tovalue,
                    ref mut todate,
                    ref mut tounits,
                    unk052: _,
                    unk056: _,
                    unk060: _,
                    unk064: _,
                    unk068: _,
                } = self.value
                {
                    *fromvalue = 0;
                    *fromdate = 0;
                    *fromunits = 0;
                    *tovalue = 0;
                    *todate = 0;
                    *tounits = 0;
                }
                // String variant needs no change.
            }
            SplActionType::Int
            | SplActionType::Playlist
            | SplActionType::Date
            | SplActionType::BinaryAnd => {
                if let SplRuleValue::Numeric {
                    ref fromvalue,
                    ref mut fromdate,
                    ref mut fromunits,
                    ref mut tovalue,
                    ref mut todate,
                    ref mut tounits,
                    unk052: _,
                    unk056: _,
                    unk060: _,
                    unk064: _,
                    unk068: _,
                } = self.value
                {
                    // tovalue mirrors fromvalue; date/unit fields reset to canonical defaults.
                    *tovalue = *fromvalue;
                    *fromdate = 0;
                    *fromunits = 1;
                    *todate = 0;
                    *tounits = 1;
                }
            }
            SplActionType::RangeInt | SplActionType::RangeDate => {
                if let SplRuleValue::Numeric {
                    ref mut fromdate,
                    ref mut fromunits,
                    ref mut todate,
                    ref mut tounits,
                    ..
                } = self.value
                {
                    *fromdate = 0;
                    *fromunits = 1;
                    *todate = 0;
                    *tounits = 1;
                }
            }
            SplActionType::InTheLast => {
                if let SplRuleValue::Numeric {
                    ref mut fromvalue,
                    ref mut tovalue,
                    ref mut tounits,
                    ..
                } = self.value
                {
                    *fromvalue = DATE_IDENTIFIER;
                    *tovalue = DATE_IDENTIFIER;
                    *tounits = 1;
                }
            }
        }
        true
    }

    /// Evaluate this rule against `track`.  `playlists` is the full playlist
    /// list from the owning `ItunesDb` — needed only for `FIELD_PLAYLIST` rules.
    ///
    /// Returns `false` for unknown / unhandled field types, matching
    /// `itdb_splr_eval`'s `g_return_val_if_reached(FALSE)` path.
    ///
    /// Mirrors `itdb_splr_eval()` in `itdb_playlist.c`.
    pub fn eval(&self, track: &Track, playlists: &[Playlist]) -> bool {
        let field = self.field.0;
        let action = self.action.0;

        match self.field.field_type() {
            SplFieldType::String => {
                let strcomp = match field {
                    FIELD_SONG_NAME   => track.title.as_deref(),
                    FIELD_ALBUM       => track.album.as_deref(),
                    FIELD_ARTIST      => track.artist.as_deref(),
                    FIELD_GENRE       => track.genre.as_deref(),
                    FIELD_KIND        => track.filetype.as_deref(),
                    FIELD_COMMENT     => track.comment.as_deref(),
                    FIELD_COMPOSER    => track.composer.as_deref(),
                    FIELD_GROUPING    => track.grouping.as_deref(),
                    FIELD_ALBUMARTIST => track.album_artist.as_deref(),
                    FIELD_TVSHOW      => track.tvshow.as_deref(),
                    0x36 /* DESCRIPTION */ => track.description.as_deref(),
                    0x37 /* CATEGORY */    => track.category.as_deref(),
                    0x4e /* SORT_SONG_NAME */    => track.sort_title.as_deref(),
                    0x4f /* SORT_ALBUM */         => track.sort_album.as_deref(),
                    0x50 /* SORT_ARTIST */        => track.sort_artist.as_deref(),
                    0x51 /* SORT_ALBUMARTIST */   => track.sort_album_artist.as_deref(),
                    0x52 /* SORT_COMPOSER */      => track.sort_composer.as_deref(),
                    0x53 /* SORT_TVSHOW */        => track.sort_tvshow.as_deref(),
                    _ => return false,
                };
                let track_str = match strcomp {
                    Some(s) => s,
                    None => return false,
                };
                let rule_str = match &self.value {
                    SplRuleValue::String(s) => s.as_str(),
                    _ => return false,
                };
                // Case-insensitive Unicode comparison, matching g_utf8_casefold.
                let t = track_str.to_lowercase();
                let r = rule_str.to_lowercase();
                match action {
                    ACTION_IS_STRING => t == r,
                    ACTION_IS_NOT => t != r,
                    ACTION_CONTAINS => t.contains(r.as_str()),
                    ACTION_DOES_NOT_CONTAIN => !t.contains(r.as_str()),
                    ACTION_STARTS_WITH => t.starts_with(r.as_str()),
                    ACTION_DOES_NOT_START_WITH => !t.starts_with(r.as_str()),
                    ACTION_ENDS_WITH => t.ends_with(r.as_str()),
                    ACTION_DOES_NOT_END_WITH => !t.ends_with(r.as_str()),
                    _ => false,
                }
            }
            SplFieldType::Int => {
                let intcomp: u64 = match field {
                    FIELD_BITRATE     => track.bitrate as u64,
                    FIELD_SAMPLE_RATE => track.sample_rate as u64,
                    FIELD_YEAR        => track.year as u64,
                    FIELD_TRACKNUMBER => track.track_number as u64,
                    FIELD_SIZE        => track.size as u64,
                    FIELD_PLAYCOUNT   => track.play_count as u64,
                    FIELD_DISC_NUMBER => track.disc_number as u64,
                    FIELD_BPM         => track.bpm as u64,
                    FIELD_RATING      => track.rating as u64,
                    FIELD_TIME        => track.duration_ms as u64,
                    FIELD_SEASON_NR   => track.season_number as u64,
                    FIELD_SKIPCOUNT   => track.skip_count as u64,
                    0x39 /* PODCAST */   => 0, // not exposed in Track
                    0x5a /* ALBUM_RATING */ => 0,
                    _ => return false,
                };
                let (from, to) = match &self.value {
                    SplRuleValue::Numeric {
                        fromvalue, tovalue, ..
                    } => (*fromvalue, *tovalue),
                    _ => return false,
                };
                match action {
                    ACTION_IS_INT => intcomp == from,
                    ACTION_IS_NOT_INT => intcomp != from,
                    ACTION_IS_GREATER_THAN => intcomp > from,
                    ACTION_IS_LESS_THAN => intcomp < from,
                    ACTION_IS_NOT_GREATER_THAN => intcomp <= from,
                    ACTION_IS_NOT_LESS_THAN => intcomp >= from,
                    ACTION_IS_IN_THE_RANGE => {
                        (intcomp <= from && intcomp >= to) || (intcomp >= from && intcomp <= to)
                    }
                    ACTION_IS_NOT_IN_THE_RANGE => {
                        (intcomp < from && intcomp < to) || (intcomp > from && intcomp > to)
                    }
                    _ => false,
                }
            }
            SplFieldType::Boolean => {
                let boolcomp = match field {
                    FIELD_COMPILATION => track.compilation,
                    0x29 /* PURCHASE */ => false, // not exposed in Track
                    _ => return false,
                };
                match action {
                    ACTION_IS_INT => boolcomp,
                    ACTION_IS_NOT_INT => !boolcomp,
                    _ => false,
                }
            }
            SplFieldType::Date => {
                let datecomp: u64 = match field {
                    FIELD_DATE_MODIFIED => track.time_modified as u64,
                    FIELD_DATE_ADDED => track.time_added as u64,
                    FIELD_LAST_PLAYED => track.time_played as u64,
                    FIELD_LAST_SKIPPED => track.last_skipped as u64,
                    _ => return false,
                };
                let (from, to, fromdate, fromunits) = match &self.value {
                    SplRuleValue::Numeric {
                        fromvalue,
                        tovalue,
                        fromdate,
                        fromunits,
                        ..
                    } => (*fromvalue, *tovalue, *fromdate, *fromunits),
                    _ => return false,
                };
                match action {
                    ACTION_IS_INT => datecomp == from,
                    ACTION_IS_NOT_INT => datecomp != from,
                    ACTION_IS_GREATER_THAN => datecomp > from,
                    ACTION_IS_LESS_THAN => datecomp < from,
                    ACTION_IS_NOT_GREATER_THAN => datecomp <= from,
                    ACTION_IS_NOT_LESS_THAN => datecomp >= from,
                    ACTION_IS_IN_THE_LAST => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        // C: t = time(NULL) + fromdate * fromunits; return datecomp > t
                        let threshold = (now as i64)
                            .wrapping_add(fromdate.wrapping_mul(fromunits as i64))
                            as u64;
                        datecomp > threshold
                    }
                    ACTION_IS_NOT_IN_THE_LAST => {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let threshold = (now as i64)
                            .wrapping_add(fromdate.wrapping_mul(fromunits as i64))
                            as u64;
                        datecomp <= threshold
                    }
                    ACTION_IS_IN_THE_RANGE => {
                        (datecomp <= from && datecomp >= to) || (datecomp >= from && datecomp <= to)
                    }
                    ACTION_IS_NOT_IN_THE_RANGE => {
                        (datecomp < from && datecomp < to) || (datecomp > from && datecomp > to)
                    }
                    _ => false,
                }
            }
            SplFieldType::Playlist => {
                if field != FIELD_PLAYLIST {
                    return false;
                }
                let playlist_id = match &self.value {
                    SplRuleValue::Numeric { fromvalue, .. } => *fromvalue,
                    _ => return false,
                };
                let target = match playlists.iter().find(|p| p.id == playlist_id) {
                    Some(p) => p,
                    None => return false,
                };
                let in_playlist = target.track_ids.contains(&track.id);
                match action {
                    ACTION_IS_INT => in_playlist,
                    ACTION_IS_NOT_INT => !in_playlist,
                    _ => false,
                }
            }
            SplFieldType::BinaryAnd => {
                let intcomp: u64 = match field {
                    FIELD_VIDEO_KIND => track.media_type as u64,
                    _ => return false,
                };
                let from = match &self.value {
                    SplRuleValue::Numeric { fromvalue, .. } => *fromvalue,
                    _ => return false,
                };
                match action {
                    ACTION_BINARY_AND => (intcomp & from) != 0,
                    ACTION_NOT_BINARY_AND => (intcomp & from) == 0,
                    _ => false,
                }
            }
            SplFieldType::Unknown => false,
        }
    }
}

/// Criteria for ordering tracks within a playlist.
///
/// Mirrors the `comp*` comparator functions used by `itdb_spl_update` in
/// `itdb_playlist.c`.  String fields treat `None` as `""`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    Title,
    Album,
    Artist,
    Genre,
    /// Most-recently-added first (highest `time_added` first).
    MostRecentlyAdded,
    /// Least-recently-added first (lowest `time_added` first).
    LeastRecentlyAdded,
    /// Most-often-played first (highest `play_count` first).
    MostOftenPlayed,
    /// Least-often-played first (lowest `play_count` first).
    LeastOftenPlayed,
    /// Most-recently-played first (highest `time_played` first).
    MostRecentlyPlayed,
    /// Least-recently-played first (lowest `time_played` first).
    LeastRecentlyPlayed,
    /// Highest-rated first.
    HighestRating,
    /// Lowest-rated first.
    LowestRating,
}

impl SortOrder {
    fn compare(self, a: &Track, b: &Track) -> std::cmp::Ordering {
        fn str_key(s: &Option<String>) -> &str {
            s.as_deref().unwrap_or("")
        }
        match self {
            SortOrder::Title => str_key(&a.title).cmp(str_key(&b.title)),
            SortOrder::Album => str_key(&a.album).cmp(str_key(&b.album)),
            SortOrder::Artist => str_key(&a.artist).cmp(str_key(&b.artist)),
            SortOrder::Genre => str_key(&a.genre).cmp(str_key(&b.genre)),
            SortOrder::MostRecentlyAdded => b.time_added.cmp(&a.time_added),
            SortOrder::LeastRecentlyAdded => a.time_added.cmp(&b.time_added),
            SortOrder::MostOftenPlayed => b.play_count.cmp(&a.play_count),
            SortOrder::LeastOftenPlayed => a.play_count.cmp(&b.play_count),
            SortOrder::MostRecentlyPlayed => b.time_played.cmp(&a.time_played),
            SortOrder::LeastRecentlyPlayed => a.time_played.cmp(&b.time_played),
            SortOrder::HighestRating => b.rating.cmp(&a.rating),
            SortOrder::LowestRating => a.rating.cmp(&b.rating),
        }
    }
}

/// Parsed contents of one iTunesDB binary file.
#[derive(Debug, Default, Clone)]
pub struct ItunesDb {
    pub version: u32,
    pub id: u64,
    /// Timezone offset in seconds from UTC.
    pub tz_offset: i32,
    /// Library persistent ID (from mhbd offset `0x48`).
    ///
    /// Mirrors `Itdb_iTunesDB_Private::pid`.  Set to a random value by
    /// [`ItunesDb::new`] and written back by the (future) write path.
    pub pid: u64,
    /// Language code (from mhbd offset `0x46`), e.g. `0x656e` = `en`.
    ///
    /// Mirrors `Itdb_iTunesDB_Private::lang`.
    pub lang: u16,
    /// OS type (from mhbd offset `0x20`): `1` = macOS, `2` = Windows.
    ///
    /// Mirrors `Itdb_iTunesDB_Private::platform`.
    pub platform: u16,
    /// Genius CUID string parsed from `mhsd` type 9, if present.
    ///
    /// Mirrors `Itdb_iTunesDB_Private::genius_cuid`.
    pub genius_cuid: Option<String>,
    /// Unknown 64-bit ID at mhbd offset 0x24. Written into both the mhbd header
    /// and each mhit record at offset 0x128. Mirrors `Itdb_iTunesDB_Private::id_0x24`.
    pub id_0x24: u64,
    pub tracks: Vec<Track>,
    pub playlists: Vec<Playlist>,
    /// Smart/system playlists from `mhsd` type 5.
    ///
    /// Mirrors libgpod's private `mhsd5_playlists` list and is intentionally
    /// not counted by [`ItunesDb::playlists_number`].
    pub mhsd5_playlists: Vec<Playlist>,
    /// Host filesystem path of the mounted iPod.
    ///
    /// Mirrors `Itdb_Device::mountpoint` (accessed via `itdb_get_mountpoint` /
    /// `itdb_set_mountpoint` in libgpod).  Setting this via
    /// [`set_mountpoint`][Self::set_mountpoint] also resets the cached music
    /// directory count.
    pub mountpoint: Option<PathBuf>,
    /// Flat key/value sysinfo store loaded from `/iPod_Control/Device/SysInfo`.
    ///
    /// Populated by [`parse_from_mountpoint`][Self::parse_from_mountpoint];
    /// `None` when the database was opened without a mountpoint or the
    /// `SysInfo` file is absent. Also refreshed by [`set_mountpoint`][Self::set_mountpoint].
    /// Mirrors `Itdb_Device::sysinfo` in libgpod.
    pub sysinfo: Option<crate::device::FlatSysInfo>,
    /// Runtime-only artwork index and pixel cache. Initialize with Default::default().
    pub artwork_cache: ArtworkCache,
    /// Explicit logical dimensions for UYVY format IDs with known even
    /// physical device canvases. This runtime configuration is not serialized.
    pub uyvy_logical_sizes: std::collections::BTreeMap<i32, (u32, u32)>,
    /// How many bytes of thumbnails one write may compact, or any number when
    /// `None`. The copies need twice that space beside the originals. What is
    /// left is compacted by a later write. This is not serialized.
    pub artwork_compaction_limit: Option<u64>,
    /// Active iPhone sync context held between [`start_sync`][Self::start_sync]
    /// and [`stop_sync`][Self::stop_sync].  `None` on non-iPhone devices or
    /// before the first `start_sync` call.  Mirrors
    /// `Itdb_Device::iphone_sync_context` in libgpod.
    #[cfg(feature = "iphone")]
    pub iphone_sync_context: Option<crate::iphone::IphoneSyncContext>,
    /// Nesting depth for paired `start_sync` / `stop_sync` calls.
    ///
    /// Mirrors `Itdb_Device::iphone_sync_nest_level`.  Incremented by every
    /// `start_sync` after the first successful one; decremented (without
    /// stopping the underlying session) by `stop_sync` until it reaches zero.
    #[cfg(feature = "iphone")]
    pub iphone_sync_nest_level: u32,
}

/// Result of importing an iTunesDB and its optional play-count file.
#[derive(Debug)]
pub struct ItunesDbImport {
    pub database: ItunesDb,
    pub playcounts: PlayCountsImportStatus,
    pub otg: OtgImportStatus,
}

/// Outcome of discovering and importing consecutive On-The-Go files.
#[derive(Debug, Default)]
pub struct OtgImportStatus {
    pub files_read: usize,
    pub playlists_added: usize,
    pub failure: Option<OtgImportFailure>,
}

/// File that stopped the On-The-Go import and its error.
#[derive(Debug)]
pub struct OtgImportFailure {
    pub path: PathBuf,
    pub error: crate::Error,
}

/// Outcome of the ancillary play-count import. A failed import does not
/// invalidate the parsed database, matching libgpod's warning-oriented path.
#[derive(Debug)]
pub enum PlayCountsImportStatus {
    NoUsableSource,
    Merged(crate::playcounts::PlayCountsSource),
    Failed(crate::Error),
}

/// Identifiers assigned once for the binary database and SQLite companion.
/// All vectors follow the database's track order.
#[derive(Debug, Clone)]
pub struct PreparedWriteIds {
    /// Persistent track identifiers, used to validate the original track order.
    pub track_dbids: Vec<u64>,
    /// Album identifiers, one per track in database order.
    pub album_sql_ids: Vec<u64>,
    /// Artist identifiers, one per track in database order.
    pub artist_sql_ids: Vec<u64>,
    /// Composer identifiers, one per track in database order.
    pub composer_sql_ids: Vec<u64>,
}

struct PendingArtworkWrite {
    directory: PathBuf,
    generated: crate::artworkdb::GeneratedArtwork,
    previous_database: Option<Vec<u8>>,
    reclamation: crate::artworkdb::reclaim::ArtworkReclamation,
}

impl PendingArtworkWrite {
    fn filenames(&self) -> impl Iterator<Item = &str> {
        self.generated
            .files
            .iter()
            .map(|file| file.filename.as_str())
            .chain(self.reclamation.filenames())
    }

    fn stage(&self, directory: &Path) -> Result<()> {
        self.stage_with_database_write(directory, |_, file, data| file.write_all(data))
    }

    fn stage_with_database_write(
        &self,
        directory: &Path,
        write_database: impl FnOnce(&Path, &mut std::fs::File, &[u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        std::fs::create_dir(directory)?;
        self.generated
            .install_new_with_database_write(directory, write_database)?;
        self.reclamation.stage(&self.directory, directory)
    }
}

impl ItunesDb {
    fn snapshot_for_write(&self) -> Self {
        Self {
            version: self.version,
            id: self.id,
            tz_offset: self.tz_offset,
            pid: self.pid,
            lang: self.lang,
            platform: self.platform,
            genius_cuid: self.genius_cuid.clone(),
            id_0x24: self.id_0x24,
            tracks: self.tracks.clone(),
            playlists: self.playlists.clone(),
            mhsd5_playlists: self.mhsd5_playlists.clone(),
            mountpoint: self.mountpoint.clone(),
            sysinfo: self.sysinfo.clone(),
            artwork_cache: ArtworkCache::default(),
            uyvy_logical_sizes: self.uyvy_logical_sizes.clone(),
            artwork_compaction_limit: self.artwork_compaction_limit,
            #[cfg(feature = "iphone")]
            iphone_sync_context: None,
            #[cfg(feature = "iphone")]
            iphone_sync_nest_level: 0,
        }
    }

    /// An ArtworkDB that cannot be read or rewritten, as one of another program
    /// may be, is left as it is unless there are new covers for it. The tracks
    /// can be written without it.
    fn prepare_pending_artwork(
        &self,
        mountpoint: &Path,
        caps: &crate::device::DeviceCapabilities<'_>,
        timezone: i32,
    ) -> crate::Result<Option<(Self, PendingArtworkWrite)>> {
        let has_pending = self
            .tracks
            .iter()
            .any(|track| track.pending_artwork.is_some());
        match self.prepare_artwork_update(mountpoint, caps, timezone) {
            Err(crate::Error::Parse { .. }) if !has_pending => Ok(None),
            result => result,
        }
    }

    fn prepare_artwork_update(
        &self,
        mountpoint: &Path,
        caps: &crate::device::DeviceCapabilities<'_>,
        timezone: i32,
    ) -> crate::Result<Option<(Self, PendingArtworkWrite)>> {
        let has_pending = self
            .tracks
            .iter()
            .any(|track| track.pending_artwork.is_some());
        let mut track_id_counts = std::collections::HashMap::new();
        for track in &self.tracks {
            *track_id_counts.entry(track.dbid).or_insert(0usize) += 1;
        }
        if self.tracks.iter().any(|track| {
            track.pending_artwork.is_some()
                && (track.dbid == 0 || track_id_counts.get(&track.dbid) != Some(&1))
        }) {
            return Err(itunes_err(
                "pending artwork requires a unique nonzero persistent track ID",
            ));
        }
        let directory = match crate::paths::get_artwork_dir(mountpoint) {
            Some(directory) => directory,
            None if !has_pending => return Ok(None),
            None => {
                return Err(itunes_err(
                    "artwork directory not found for pending thumbnails",
                ))
            }
        };
        let formats = caps.cover_art_formats();
        let existing_path = crate::paths::get_path(&directory, "ArtworkDB");
        if existing_path.is_none() && !has_pending {
            return Ok(None);
        }
        let existing_bytes = existing_path.as_ref().map(std::fs::read).transpose()?;
        let existing = existing_bytes
            .as_ref()
            .map(|bytes| crate::artworkdb::parse_photo_db(bytes))
            .transpose()?;
        let mut stored_references = Vec::new();
        let mut replacements = Vec::new();
        let mut reclamation = crate::artworkdb::reclaim::ArtworkReclamation::default();
        if let Some(db) = &existing {
            let by_owner: std::collections::HashMap<_, _> = db
                .photos
                .iter()
                .map(|image| (image.dbid, image.id))
                .collect();
            let mut owner_bindings = std::collections::HashSet::new();
            for (index, track) in self.tracks.iter().enumerate() {
                if track.pending_artwork.is_some() {
                    continue;
                }
                // A resolved reference survives a stale flag. Use the flag
                // only for owner lookup on a track without an associated ID.
                let id = track.artwork_reference_id().or_else(|| {
                    if track.has_thumbnails() {
                        by_owner.get(&track.dbid).copied()
                    } else {
                        None
                    }
                });
                if let Some(id) = id.filter(|&id| id != 0) {
                    stored_references.push((index, id));
                    owner_bindings.insert((track.dbid, id));
                }
            }
            replacements.extend(
                db.photos
                    .iter()
                    .filter(|image| !owner_bindings.contains(&(image.dbid, image.id)))
                    .map(|image| image.dbid),
            );
            let live_ids: std::collections::HashSet<_> =
                stored_references.iter().map(|&(_, id)| id).collect();
            reclamation = crate::artworkdb::reclaim::plan(
                &directory,
                db.photos
                    .iter()
                    .filter(|image| live_ids.contains(&image.id))
                    .map(AsRef::as_ref),
                &formats,
                self.artwork_compaction_limit.unwrap_or(u64::MAX),
            )?;
            if !has_pending && replacements.is_empty() && reclamation.retired.is_empty() {
                let mut seen = std::collections::HashSet::new();
                let split_shared = !caps.supports_sparse_artwork()
                    && stored_references.iter().any(|&(_, id)| !seen.insert(id));
                if !split_shared {
                    return Ok(None);
                }
            }
        }
        if formats.is_empty() {
            return Err(itunes_err("device has no supported artwork formats"));
        }
        if has_pending {
            for (&id, &(width, height)) in &self.uyvy_logical_sizes {
                let format = formats
                    .iter()
                    .find(|format| format.format_id == id)
                    .ok_or_else(|| {
                        itunes_err("logical UYVY configuration refers to an unknown device format")
                    })?;
                let physical_width = width
                    .checked_add(width % 2)
                    .and_then(|value| i32::try_from(value).ok());
                let physical_height = height
                    .checked_add(height % 2)
                    .and_then(|value| i32::try_from(value).ok());
                if width == 0
                    || height == 0
                    || !matches!(
                        format.format,
                        crate::sysinfo::ThumbFormat::UyvyLe | crate::sysinfo::ThumbFormat::UyvyBe
                    )
                    || physical_width != Some(format.width)
                    || physical_height != Some(format.height)
                {
                    return Err(itunes_err(
                        "logical UYVY dimensions do not match the device's even physical canvas",
                    ));
                }
            }
        }
        // Pixels can be scaled without GdkPixbuf, which then need not be there.
        let only_pixels = self.tracks.iter().all(|track| {
            matches!(
                track.pending_artwork,
                None | Some(crate::artwork::Thumb::Pixbuf { .. })
            )
        });
        let built_in = only_pixels
            && ["RPODLIB_GDK_PIXBUF_PATH", "RPODLIB_GOBJECT_PATH"]
                .iter()
                .all(|name| std::env::var_os(name).is_none());
        let gdk = if has_pending && !built_in {
            Some(crate::image::GdkThumbnailProcessor::from_environment()?)
        } else {
            None
        };
        let processor = match &gdk {
            Some(gdk) => Some(crate::image::ThumbnailScaler::Gdk(gdk)),
            None => has_pending.then_some(crate::image::ThumbnailScaler::BuiltIn),
        };
        if existing.is_none()
            && self.tracks.iter().any(|track| {
                track.pending_artwork.is_none()
                    && (track.has_artwork == 1 || track.artwork_id != 0 || track.mhii_link != 0)
            })
        {
            return Err(itunes_err("existing track artwork requires an ArtworkDB"));
        }
        let mut next_id = existing
            .as_ref()
            .map(|db| {
                db.photos
                    .iter()
                    .map(|image| image.id)
                    .max()
                    .unwrap_or(63)
                    .max(63)
            })
            .unwrap_or(63);
        let mut snapshot = self.snapshot_for_write();
        let mut additions = Vec::new();
        #[derive(Hash, PartialEq, Eq)]
        enum SparseSource<'a> {
            File(&'a [u8]),
            Memory(&'a [u8]),
            Pixbuf {
                bytes: &'a [u8],
                width: usize,
                height: usize,
                has_alpha: bool,
                rotation: u32,
            },
        }
        let mut sparse_ids = std::collections::HashMap::new();
        for (track, original) in snapshot.tracks.iter_mut().zip(&self.tracks) {
            if let Some(thumb) = track.pending_artwork.take() {
                if track.dbid == 0 {
                    return Err(itunes_err("pending artwork requires a persistent track ID"));
                }
                let key = if caps.supports_sparse_artwork() {
                    let source = match original.pending_artwork.as_ref().unwrap() {
                        crate::artwork::Thumb::File { filename, .. } => {
                            Some(SparseSource::File(filename.as_os_str().as_encoded_bytes()))
                        }
                        crate::artwork::Thumb::Memory { data, .. } => {
                            Some(SparseSource::Memory(data))
                        }
                        crate::artwork::Thumb::Pixbuf { pixels, rotation } => {
                            Some(SparseSource::Pixbuf {
                                bytes: &pixels.image.pixels,
                                width: pixels.image.width,
                                height: pixels.image.height,
                                has_alpha: pixels.image.layout == crate::image::PixelLayout::Rgba,
                                rotation: if *rotation == 0 {
                                    pixels.exif_rotation
                                } else {
                                    *rotation
                                },
                            })
                        }
                        crate::artwork::Thumb::Ipod { .. } => None,
                    };
                    // libgpod hashes the album as a NUL-terminated C string.
                    let album = original
                        .album
                        .as_deref()
                        .unwrap_or("")
                        .split('\0')
                        .next()
                        .unwrap_or("");
                    source.map(|source| (album, source))
                } else {
                    None
                };
                if let Some(id) = key.as_ref().and_then(|key| sparse_ids.get(key)).copied() {
                    track.artwork_id = id;
                    track.mhii_link = id;
                    continue;
                }
                next_id = next_id
                    .checked_add(1)
                    .ok_or_else(|| itunes_err("artwork ID overflow"))?;
                track.artwork_id = next_id;
                track.mhii_link = next_id;
                if let Some(key) = key {
                    sparse_ids.insert(key, next_id);
                }
                additions.push(crate::artwork::Artwork {
                    id: next_id,
                    dbid: track.dbid,
                    creation_date: track.pending_artwork_timestamp.as_ref().map_or(0, |time| {
                        i64::from(unix_to_mac(time.unix_seconds, timezone))
                    }),
                    artwork_size: track
                        .artwork_size
                        .checked_add(u32::from(track.artwork_count))
                        .ok_or_else(|| itunes_err("track artwork size overflow"))?,
                    thumbnail: Some(thumb),
                    ..Default::default()
                });
            }
        }
        let (generated, previous_database) = if existing_path.is_some() {
            let photos = &existing.as_ref().unwrap().photos;
            let mut image_ids = std::collections::HashSet::new();
            let mut image_owners = std::collections::HashSet::new();
            if photos.iter().any(|image| {
                image.id == 0
                    || image.dbid == 0
                    || !image_ids.insert(image.id)
                    || !image_owners.insert(image.dbid)
            }) {
                return Err(itunes_err(
                    "existing ArtworkDB has duplicate or invalid artwork ownership",
                ));
            }
            let mut references: std::collections::HashMap<u32, Vec<usize>> =
                std::collections::HashMap::new();
            for (index, id) in stored_references {
                if !image_ids.contains(&id) {
                    return Err(itunes_err("track references missing artwork"));
                }
                references.entry(id).or_default().push(index);
            }
            let mut occupied: std::collections::HashSet<u64> =
                additions.iter().map(|image| image.dbid).collect();
            let mut reassigned = Vec::new();
            let mut copied_records = Vec::new();
            for image in photos
                .iter()
                .filter(|image| references.contains_key(&image.id))
            {
                let shared = &references[&image.id];
                let valid = |index: &&usize| {
                    let dbid = self.tracks[**index].dbid;
                    dbid != 0 && track_id_counts.get(&dbid) == Some(&1) && !occupied.contains(&dbid)
                };
                let owner = shared
                    .iter()
                    .filter(valid)
                    .find(|&&index| self.tracks[index].dbid == image.dbid)
                    .or_else(|| shared.iter().find(valid))
                    .ok_or_else(|| {
                        itunes_err("shared artwork has no unambiguous surviving owner")
                    })?;
                let dbid = self.tracks[*owner].dbid;
                occupied.insert(dbid);
                if dbid != image.dbid || replacements.contains(&image.dbid) {
                    reassigned.push((image.id, dbid));
                }
                for &index in shared {
                    let id = if caps.supports_sparse_artwork() || index == *owner {
                        image.id
                    } else {
                        let track_dbid = self.tracks[index].dbid;
                        if track_dbid == 0
                            || track_id_counts.get(&track_dbid) != Some(&1)
                            || !occupied.insert(track_dbid)
                        {
                            return Err(itunes_err(
                                "shared artwork has no unambiguous surviving owner",
                            ));
                        }
                        next_id = next_id
                            .checked_add(1)
                            .ok_or_else(|| itunes_err("artwork ID overflow"))?;
                        let mut copy = image.as_ref().clone();
                        copy.id = next_id;
                        copy.dbid = track_dbid;
                        copied_records.push(copy);
                        next_id
                    };
                    snapshot.tracks[index].artwork_id = id;
                    snapshot.tracks[index].mhii_link = id;
                }
            }
            let merged = crate::artworkdb::merge_existing_artwork_replacing(
                &directory,
                &additions,
                &formats,
                processor,
                256_000_000,
                &replacements,
                &reassigned,
                &copied_records,
                &self.uyvy_logical_sizes,
                &reclamation,
            )?;
            if existing_bytes.as_deref() != Some(merged.original_database()) {
                return Err(itunes_err(
                    "ArtworkDB changed while preparing shared artwork",
                ));
            }
            let previous = merged.original_database().to_vec();
            (merged.generated, Some(previous))
        } else {
            (
                crate::artworkdb::generate_artwork_configured(
                    &additions,
                    &formats,
                    processor.ok_or_else(|| {
                        itunes_err("thumbnail processor is required for new artwork")
                    })?,
                    &self.uyvy_logical_sizes,
                )?,
                None,
            )
        };
        Ok(Some((
            snapshot,
            PendingArtworkWrite {
                directory,
                generated,
                previous_database,
                reclamation,
            },
        )))
    }
    /// Create a new empty database with sensible defaults.
    ///
    /// Mirrors `itdb_new()` in `itdb_itunesdb.c`: version `0x13`, random `id`
    /// and `pid`, language `0x656e` (`en`), platform `1` (macOS).  No tracks,
    /// playlists, or mhsd5 playlists are added; callers must build those via
    /// [`add_track`][Self::add_track] and [`add_playlist`][Self::add_playlist].
    pub fn new() -> Self {
        let empty = std::collections::HashSet::new();
        let id = unique_id(&empty);
        // Ensure pid != id by seeding the exclusion set with id.
        let mut taken = std::collections::HashSet::new();
        taken.insert(id);
        let pid = unique_id(&taken);
        ItunesDb {
            version: 0x13,
            id,
            tz_offset: 0,
            pid,
            lang: 0x656e,
            platform: 1,
            genius_cuid: None,
            id_0x24: 0,
            tracks: Vec::new(),
            playlists: Vec::new(),
            mhsd5_playlists: Vec::new(),
            mountpoint: None,
            sysinfo: None,
            artwork_cache: ArtworkCache::default(),
            uyvy_logical_sizes: std::collections::BTreeMap::new(),
            artwork_compaction_limit: None,
            #[cfg(feature = "iphone")]
            iphone_sync_context: None,
            #[cfg(feature = "iphone")]
            iphone_sync_nest_level: 0,
        }
    }

    /// Count tracks in the database.
    ///
    /// Mirrors `itdb_tracks_number()` in `itdb_itunesdb.c`.
    pub fn tracks_number(&self) -> usize {
        self.tracks.len()
    }

    /// Count tracks whose media files have not yet been transferred.
    ///
    /// Mirrors `itdb_tracks_number_nontransferred()` in `itdb_itunesdb.c`.
    pub fn tracks_number_nontransferred(&self) -> usize {
        self.tracks.iter().filter(|t| !t.transferred).count()
    }

    /// Count playlists in the database, including the master playlist.
    ///
    /// Mirrors `itdb_playlists_number()` in `itdb_itunesdb.c`.
    pub fn playlists_number(&self) -> usize {
        self.playlists.len()
    }

    /// Count playlists in the `mhsd` type-5 section.
    ///
    /// Mirrors libgpod's private `mhsd5_playlists` list. These playlists are
    /// not included in [`ItunesDb::playlists_number`].
    pub fn mhsd5_playlists_number(&self) -> usize {
        self.mhsd5_playlists.len()
    }

    /// Parse an iTunesDB (or compressed iTunesCDB) from raw bytes.
    ///
    /// Automatically decompresses the payload when the compression flag at
    /// offset 0xa8 is set, mirroring the auto-detect behaviour of
    /// `itdb_zlib_check_decompress_fimp` + `parse_fimp` in the C code.
    pub fn parse(data: &[u8]) -> Result<Self> {
        Self::parse_with_timezone(data, 0)
    }

    /// Parse bytes using a device timezone offset in seconds east of UTC.
    pub fn parse_with_timezone(data: &[u8], timezone_shift: i32) -> Result<Self> {
        // Compression flag: offset 0xa8 == 1 means the payload is zlib-compressed.
        let decompressed;
        let data = if data.len() > 0xa8 && data[0xa8] == 1 {
            decompressed = crate::zlib::decompress_itunesdb(data)?;
            decompressed.as_slice()
        } else {
            data
        };
        let mut reader =
            Reader::from_bytes(data).ok_or_else(|| itunes_err("missing mhbd magic"))?;
        reader.timezone_shift = timezone_shift;
        parse_mhbd(&reader)
    }

    /// Read an iTunesDB file from disk and parse it.
    pub fn parse_file(path: &Path) -> Result<Self> {
        let data = std::fs::read(path)?;
        Self::parse(&data)
    }

    /// Parse an iTunesDB (or iTunesCDB) from a mounted iPod filesystem.
    ///
    /// Mirrors `itdb_parse()` from `itdb_itunesdb.c`.  Searches the mountpoint
    /// for `iTunesCDB` first (compressed database), then `iTunesDB`.  The
    /// `mountpoint` field of the returned database is set to `mountpoint`.
    ///
    /// ArtworkDB record IDs are associated by persistent track ID and sparse
    /// artwork link when an ArtworkDB is present. Use
    /// [`Self::parse_from_mountpoint_with_status`] to inspect play-count errors.
    pub fn parse_from_mountpoint(mountpoint: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::parse_from_mountpoint_with_status(mountpoint)?.database)
    }

    /// Parse a mounted database and report the outcome of importing play counts.
    /// An ancillary-file failure is returned in the status alongside the database.
    pub fn parse_from_mountpoint_with_status(
        mountpoint: impl AsRef<Path>,
    ) -> Result<ItunesDbImport> {
        let mountpoint = mountpoint.as_ref();
        let db_path = get_itunesdb_path(mountpoint).ok_or_else(|| {
            itunes_err(format!(
                "Couldn't find an iPod database on '{}'",
                mountpoint.display()
            ))
        })?;
        let timezone = crate::tzinfo::timezone_for_mountpoint(mountpoint);
        let mut itdb = Self::parse_with_timezone(&std::fs::read(&db_path)?, timezone)?;
        itdb.mountpoint = Some(mountpoint.to_owned());
        itdb.sysinfo = crate::device::FlatSysInfo::read(mountpoint);
        if let Some(index) = itdb.artwork_cache.load(mountpoint)? {
            itdb.associate_artwork_ids(&index.photos);
        }
        let itunes_dir = get_itunes_dir(mountpoint);
        let playcounts = if let Some(itunes_dir) = itunes_dir.as_ref() {
            let format = crate::playcounts::itunesstats_format_for_mountpoint(
                mountpoint,
                itdb.sysinfo.as_ref(),
            );
            match crate::playcounts::merge_playcounts_from_dir_for_device(
                &mut itdb.tracks,
                itunes_dir,
                timezone,
                Some(format),
            ) {
                Ok(Some(source)) => PlayCountsImportStatus::Merged(source),
                Ok(None) => PlayCountsImportStatus::NoUsableSource,
                Err(error) => PlayCountsImportStatus::Failed(error),
            }
        } else {
            PlayCountsImportStatus::NoUsableSource
        };
        let otg = itunes_dir
            .as_deref()
            .map_or_else(OtgImportStatus::default, |dir| {
                itdb.import_otg_from_dir(dir)
            });
        Ok(ItunesDbImport {
            database: itdb,
            playcounts,
            otg,
        })
    }

    fn artwork_device_info(
        &self,
        mountpoint: &Path,
    ) -> Result<(
        Option<crate::device::FlatSysInfo>,
        crate::IpodGeneration,
        Option<crate::SysInfoProperties>,
    )> {
        let flat = self
            .sysinfo
            .clone()
            .or_else(|| crate::device::FlatSysInfo::read(mountpoint));
        let info = crate::ipod_info::resolve_ipod_info(
            flat.as_ref().and_then(|s| s.get("SerialNumber")),
            flat.as_ref().and_then(|s| s.get("ModelNumStr")),
        );
        let extended_path = crate::paths::get_device_dir(mountpoint)
            .and_then(|dir| crate::resolve_path(&dir, ["SysInfoExtended"]));
        let extended = extended_path
            .as_ref()
            .map(crate::sysinfo::SysInfoProperties::from_file)
            .transpose()?;
        Ok((flat, info.generation, extended))
    }

    /// Parse an iTunesDB (or iTunesCDB) from any [`crate::device_fs::DeviceFs`].
    ///
    /// This is the `DeviceFs` analogue of [`Self::parse_from_mountpoint`].
    /// `mountpoint` is the root device path (e.g. `""` or `/` for AFC on an
    /// iPhone). Searches for `iTunesCDB` first, then `iTunesDB`, under
    /// `iTunes_Control/iTunes/` (with `iPod_Control` fallback). Also reads
    /// the flat `SysInfo` via [`crate::device::FlatSysInfo::read_fs`].
    ///
    /// Play-count merging and artwork association are not performed here;
    /// callers can invoke those separately using the `*_fs` helpers.
    pub fn parse_from_device_fs(
        fs: &dyn crate::device_fs::DeviceFs,
        mountpoint: &str,
    ) -> Result<Self> {
        use crate::paths::get_itunesdb_path_fs;

        let db_path = get_itunesdb_path_fs(fs, mountpoint).ok_or_else(|| {
            itunes_err(format!(
                "Couldn't find an iPod database on device path '{mountpoint}'"
            ))
        })?;
        let data = fs.read(&db_path).map_err(crate::Error::from)?;
        let mut itdb = Self::parse(&data)?;
        itdb.sysinfo = crate::device::FlatSysInfo::read_fs(fs, mountpoint);
        // Store the device-fs root as a pseudo-mountpoint so callers can
        // round-trip with write_to_device_fs.
        itdb.mountpoint = Some(std::path::PathBuf::from(mountpoint));
        Ok(itdb)
    }

    /// Write this database to a [`crate::device_fs::DeviceFs`] as `iTunesDB`
    /// (uncompressed), atomically via a `.tmp` sibling rename.
    ///
    /// This is the `DeviceFs` analogue of [`Self::write_to_mountpoint`] for
    /// the basic (non-compressed, non-SQLite) write path. It writes the
    /// serialized iTunesDB under `iTunes_Control/iTunes/iTunesDB` (or the
    /// first control dir found). Companion SQLite databases, checksums, and
    /// artwork installation are not performed — those require the full
    /// mountpoint writer or a future AFC-native installer.
    pub fn write_to_device_fs(
        &self,
        fs: &dyn crate::device_fs::DeviceFs,
        mountpoint: &str,
    ) -> crate::Result<()> {
        use crate::paths::{get_itunes_dir_fs, resolve_path_fs};

        let itunes_dir = get_itunes_dir_fs(fs, mountpoint).ok_or_else(|| {
            crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("iTunes control directory not found under '{mountpoint}'"),
            ))
        })?;
        let db_path = resolve_path_fs(fs, &itunes_dir, ["iTunesDB"])
            .unwrap_or_else(|| format!("{itunes_dir}/iTunesDB"));
        let data = self.serialize()?;
        // Atomic write: write to .tmp sibling, then rename.
        let tmp_path = format!("{db_path}.tmp");
        fs.write(&tmp_path, &data).map_err(crate::Error::from)?;
        fs.rename(&tmp_path, &db_path).map_err(crate::Error::from)?;
        Ok(())
    }

    /// Write this database as a zlib-compressed `iTunesCDB` to a
    /// [`crate::device_fs::DeviceFs`], atomically.
    pub fn write_compressed_to_device_fs(
        &self,
        fs: &dyn crate::device_fs::DeviceFs,
        mountpoint: &str,
    ) -> crate::Result<()> {
        use crate::paths::{get_itunes_dir_fs, resolve_path_fs};

        let itunes_dir = get_itunes_dir_fs(fs, mountpoint).ok_or_else(|| {
            crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("iTunes control directory not found under '{mountpoint}'"),
            ))
        })?;
        let db_path = resolve_path_fs(fs, &itunes_dir, ["iTunesCDB"])
            .unwrap_or_else(|| format!("{itunes_dir}/iTunesCDB"));
        let data = crate::zlib::compress_itunescdb(&self.serialize()?)?;
        let tmp_path = format!("{db_path}.tmp");
        fs.write(&tmp_path, &data).map_err(crate::Error::from)?;
        fs.rename(&tmp_path, &db_path).map_err(crate::Error::from)?;
        Ok(())
    }

    /// Set an optional database-wide limit for active thumbnail RGB output,
    /// native packed-record and resize working buffers, and retained LRU
    /// pixel buffers and source keys.
    /// None preserves the previous unbudgeted retrieval behavior and 32 MiB LRU.
    /// Changing the limit requires exclusive access and trims the LRU immediately.
    /// The limit is runtime-only; clones inherit it with independent accounting.
    /// It excludes external decoder allocations, metadata and caller-owned snapshots.
    pub fn set_thumbnail_memory_budget(&mut self, limit: Option<std::num::NonZeroUsize>) {
        self.artwork_cache.set_memory_limit(limit);
    }

    /// Atomically sample configured limit, active reservations and retained LRU bytes.
    pub fn thumbnail_memory_usage(&self) -> ThumbnailMemoryUsage {
        self.artwork_cache.memory_usage()
    }

    /// Drop the mounted artwork index, decoded pixels and resized previews.
    /// Use after external changes on filesystems where a same-size rewrite
    /// can preserve all available timestamps. In-flight pixel work can finish
    /// but cannot populate the replacement cache.
    pub fn clear_artwork_cache(&self) {
        self.artwork_cache.clear();
    }

    /// Report whether a track has a pending or stored thumbnail source.
    ///
    /// Mirrors `itdb_track_has_thumbnails()` by checking for an attached
    /// source. Stored artwork is resolved from the mountpoint's ArtworkDB.
    /// This does not read or decode the image pixels.
    pub fn track_has_thumbnails(&self, track_id: u32) -> Result<bool> {
        let Some(track) = self.track_by_id(track_id) else {
            return Ok(false);
        };
        if track.pending_artwork.is_some() {
            return Ok(true);
        }
        Ok(self.with_stored_track_thumbnail(track, |_| ())?.is_some())
    }

    /// Borrow pending artwork or copy the indexed thumbnail from ArtworkDB.
    /// A dangling explicit link never falls back to the owner.
    pub fn track_thumbnail_source(
        &self,
        track_id: u32,
    ) -> Result<Option<std::borrow::Cow<'_, crate::Thumb>>> {
        use std::borrow::Cow;
        let Some(track) = self.track_by_id(track_id) else {
            return Ok(None);
        };
        if let Some(thumb) = &track.pending_artwork {
            return Ok(Some(Cow::Borrowed(thumb)));
        }
        Ok(self
            .with_stored_track_thumbnail(track, crate::Thumb::clone)?
            .map(Cow::Owned))
    }

    fn with_stored_track_thumbnail<T>(
        &self,
        track: &Track,
        use_thumbnail: impl FnOnce(&crate::Thumb) -> T,
    ) -> Result<Option<T>> {
        let id = track.artwork_reference_id().unwrap_or(0);
        // A linked thumbnail can exist even when the iTunesDB flag is stale.
        // Without a link, require the flag before looking up an owner record.
        if id == 0 && (track.dbid == 0 || !track.has_thumbnails()) {
            return Ok(None);
        }
        let Some(root) = self.mountpoint.as_deref() else {
            return Ok(None);
        };
        let Some(index) = self.artwork_cache.load(root)? else {
            return Ok(None);
        };
        Ok(index.thumbnail(id, track.dbid)?.map(use_thumbnail))
    }

    /// Retrieve a track preview by track ID, mirroring itdb_track_get_thumbnail.
    /// Missing tracks and absent artwork return None. Decode and I/O errors
    /// propagate. Positive bounds resize, while zero or -1 keeps native size.
    pub fn track_thumbnail(
        &self,
        track_id: u32,
        width: i32,
        height: i32,
    ) -> Result<Option<crate::image::OwnedThumbnailPixels>> {
        Ok(self
            .track_thumbnail_shared(track_id, width, height)?
            .map(std::sync::Arc::unwrap_or_clone))
    }

    /// Retrieve a full-color track thumbnail, preserving source alpha.
    /// The stored-record path uses the normal cached RGB retrieval; pending
    /// images use the unified thumbnail API directly.
    pub fn track_get_thumbnail(
        &self,
        track_id: u32,
        width: i32,
        height: i32,
    ) -> Result<Option<std::sync::Arc<crate::image::OwnedThumbnailPixels>>> {
        let Some(source) = self.track_thumbnail_source(track_id)? else {
            return Ok(None);
        };
        use crate::{image::GdkThumbnailProcessor, Thumb, ThumbnailPreviewContext};
        let processor = match source.as_ref() {
            Thumb::Ipod { .. } => return self.track_thumbnail_shared(track_id, width, height),
            Thumb::File { .. } | Thumb::Memory { .. } => {
                Some(GdkThumbnailProcessor::from_environment()?)
            }
            Thumb::Pixbuf { .. } if width > 0 && height > 0 => {
                Some(GdkThumbnailProcessor::from_environment()?)
            }
            _ => None,
        };
        source
            .to_pixbuf_at_size(
                ThumbnailPreviewContext {
                    processor: processor.as_ref(),
                    ..Default::default()
                },
                width,
                height,
            )
            .map(Some)
    }

    /// Like [Self::track_thumbnail], but share cached RGB pixels without copying.
    /// The returned snapshot remains valid after eviction, removal or a remount.
    /// Each database retains up to 128 entries and 32 MiB of pixel and source
    /// buffers. Larger results are returned without being retained.
    /// Concurrent callers can decode different records or resize different
    /// targets independently; matching in-flight work shares its result.
    /// A configured database memory budget transfers exact cache hits into a
    /// shared active charge and coalesces matching in-flight requests. Cold
    /// work may evict retained entries or wait for busy capacity; a result
    /// or necessary working peak exceeding the limit fails without decoding.
    pub fn track_thumbnail_shared(
        &self,
        track_id: u32,
        width: i32,
        height: i32,
    ) -> Result<Option<std::sync::Arc<crate::image::OwnedThumbnailPixels>>> {
        self.track_thumbnail_shared_reserved(track_id, width, height, true)
            .0
    }

    fn track_thumbnail_shared_reserved(
        &self,
        track_id: u32,
        width: i32,
        height: i32,
        wait: bool,
    ) -> (
        TrackThumbnailResult,
        Option<artwork_cache::SharedOutputPermit<'_>>,
    ) {
        Self::split_leased(self.track_thumbnail_shared_budgeted(
            track_id,
            width,
            height,
            None,
            wait,
            &|| false,
        ))
    }

    fn split_leased(
        result: Result<Option<artwork_cache::LeasedPixels<'_>>>,
    ) -> (
        TrackThumbnailResult,
        Option<artwork_cache::SharedOutputPermit<'_>>,
    ) {
        match result {
            Ok(Some((pixels, permit))) => (Ok(Some(pixels)), permit),
            Ok(None) => (Ok(None), None),
            Err(error) => (Err(error), None),
        }
    }

    fn track_thumbnail_shared_budgeted(
        &self,
        track_id: u32,
        width: i32,
        height: i32,
        reserve: Option<&mut dyn FnMut(thumbnail_stream::OutputSize) -> Result<usize>>,
        wait: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<artwork_cache::LeasedPixels<'_>>> {
        use thumbnail_stream::OutputSize;
        let Some(source) = self.track_thumbnail_source(track_id)? else {
            return Ok(None);
        };
        if width < -1 || height < -1 {
            return Err(itunes_err("invalid thumbnail bounds"));
        }
        let rgb = match source.as_ref() {
            crate::Thumb::Ipod { .. } => {
                let root = self
                    .mountpoint
                    .as_deref()
                    .ok_or_else(|| itunes_err("thumbnail requires a mountpoint"))?;
                let (_, generation, extended) = self.artwork_device_info(root)?;
                let caps = match extended.as_ref() {
                    Some(props) => {
                        crate::device::DeviceCapabilities::with_sysinfo(generation, props)
                    }
                    None => crate::device::DeviceCapabilities::new(generation),
                };
                let request = source.preview_request(&caps, width, height)?;
                let local_cap = if let Some(reserve) = reserve {
                    let plan = request.memory_plan()?;
                    Some(reserve(OutputSize::Native {
                        output: plan.output,
                        working: plan.working,
                    })?)
                } else {
                    None
                };
                self.artwork_cache
                    .stored_preview(root, request, local_cap, wait, cancelled)?
            }
            thumb => {
                if width > 0
                    && height > 0
                    && i64::from(width) * i64::from(height) > 16 * 1024 * 1024
                {
                    return Err(itunes_err("thumbnail request exceeds pixel limit"));
                }
                let size = if let Some(pixels) = thumb.pixbuf_preview() {
                    let (width, height) = if width > 0 && height > 0 {
                        (width as usize, height as usize)
                    } else {
                        (pixels.width, pixels.height)
                    };
                    OutputSize::Native {
                        output: width
                            .checked_mul(height)
                            .and_then(|area| area.checked_mul(3))
                            .ok_or_else(|| itunes_err("thumbnail byte count overflow"))?,
                        working: 0,
                    }
                } else if width > 0 && height > 0 {
                    OutputSize::AtMost(width as usize * height as usize * 3)
                } else {
                    OutputSize::Unknown
                };
                let local_cap = reserve.map(|reserve| reserve(size)).transpose()?;
                self.artwork_cache
                    .pending_preview(thumb, width, height, size, local_cap, wait, cancelled)?
            }
        };
        Ok(Some(rgb))
    }

    /// Associate ArtworkDB IDs with tracks, using the sparse `mhii_link`
    /// when present and the track's persistent ID otherwise.
    ///
    /// Kept as a short alias; see [`Self::associate_itunesdb_artwork`] for
    /// the full semantics.
    pub fn associate_artwork_ids(&mut self, artwork: &[std::sync::Arc<crate::artwork::Artwork>]) {
        self.associate_itunesdb_artwork(artwork);
    }

    /// Wire parsed ArtworkDB records to this database's tracks.
    ///
    /// Direct port of `mhfd_associate_itunesdb_artwork()` from
    /// `gtkpod-libgpod/src/db-artwork-parser.c`, which runs at the end of
    /// ArtworkDB parsing for `DB_TYPE_ITUNES` databases. In the C model each
    /// track owns an `Itdb_Artwork` copy; this port keeps the established Rust
    /// representation instead, where a track links to ArtworkDB records
    /// through its `artwork_id` / `mhii_link` fields:
    ///
    /// 1. Legacy `dbid` link: for each artwork record, the track whose
    ///    `dbid` equals the record's `dbid` gets `artwork_id = record.id`
    ///    (a duplicate `dbid` resolves to the last track, matching the C
    ///    `g_hash_table_insert` overwrite; records with no matching track
    ///    are ignored, matching the C warning-only path).
    /// 2. Sparse `mhii_link` link: for each track with a nonzero
    ///    `mhii_link`, the link wins over the `dbid` association — if an
    ///    artwork record with that ID exists, `artwork_id = mhii_link`;
    ///    otherwise the track is inconsistent and
    ///    [`Track::remove_thumbnails`] clears it (the C path calls
    ///    `itdb_track_remove_thumbnails`).
    ///
    /// One deliberate deviation: C aborts the whole association with a
    /// critical warning when a track has a resolvable `mhii_link` but no
    /// `dbid`-matched artwork (`g_return_val_if_fail (track->artwork, -1)`);
    /// the caller ignores that failure. The Rust port simply sets
    /// `artwork_id`, which is the only consistent state in the ID-based
    /// model.
    pub fn associate_itunesdb_artwork(&mut self, artwork: &[std::sync::Arc<crate::artwork::Artwork>]) {
        use std::collections::{HashMap, HashSet};
        let mut tracks_by_dbid = HashMap::new();
        for (index, track) in self.tracks.iter().enumerate() {
            tracks_by_dbid.insert(track.dbid, index);
        }
        let mut ids = HashSet::new();
        for image in artwork {
            ids.insert(image.id);
            if let Some(&index) = tracks_by_dbid.get(&image.dbid) {
                self.tracks[index].artwork_id = image.id;
            }
        }
        for track in &mut self.tracks {
            if track.mhii_link != 0 {
                if ids.contains(&track.mhii_link) {
                    track.artwork_id = track.mhii_link;
                } else {
                    track.remove_thumbnails();
                }
            }
        }
    }

    /// Serialize this database to a valid little-endian iTunesDB binary.
    ///
    /// The output is suitable for round-tripping through [`ItunesDb::parse`].
    /// Mirrors `itdb_write_file_internal` from `itdb_itunesdb.c`.
    ///
    /// Checksums and zlib compression are NOT written here; callers that need
    /// hash58 can apply [`crate::hash::write_hash58`] to the returned bytes.
    pub fn serialize(&self) -> crate::Result<Vec<u8>> {
        self.serialize_prepared().map(|(data, _)| data)
    }

    /// Serialize the database and return the SQL identifiers assigned during
    /// this write. Companion records must use these same identifiers.
    pub fn serialize_prepared(&self) -> crate::Result<(Vec<u8>, PreparedWriteIds)> {
        self.serialize_prepared_with_timezone(0)
    }

    /// Serialize with a device timezone offset in seconds east of UTC.
    pub fn serialize_prepared_with_timezone(
        &self,
        timezone_shift: i32,
    ) -> crate::Result<(Vec<u8>, PreparedWriteIds)> {
        use std::collections::HashMap;

        // ----------------------------------------------------------------
        // Media-type constants for EPUB/PDF detection.
        // ----------------------------------------------------------------
        const ITDB_MEDIATYPE_EPUB_BOOK: u32 = 0x0000_4000;
        const ITDB_MEDIATYPE_PDF_BOOK: u32 = 0x0000_8000;

        // ----------------------------------------------------------------
        // Step 1: Compute write-time state (mirrors prepare_itdb_for_write).
        // ----------------------------------------------------------------

        // Reassign sequential track IDs (1-based) without mutating self.
        // new_ids[i] = new ID for self.tracks[i].
        let new_ids: Vec<u32> = (0..self.tracks.len()).map(|i| (i + 1) as u32).collect();

        // Build a map from old track ID → new track ID for playlist lookup.
        let old_to_new: HashMap<u32, u32> = self
            .tracks
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id, new_ids[i]))
            .collect();

        // Album grouping: key = (tvshow, album, album_artist_key, artist_key)
        // where album_artist_key = album_artist if both tracks have it, else artist.
        #[derive(PartialEq, Eq, Hash, Clone)]
        struct AlbumKey {
            tvshow: String,
            album: String,
            album_artist: String,
        }
        fn make_album_key(t: &Track) -> AlbumKey {
            AlbumKey {
                tvshow: t.tvshow.clone().unwrap_or_default(),
                album: t.album.clone().unwrap_or_default(),
                album_artist: t
                    .album_artist
                    .clone()
                    .unwrap_or_else(|| t.artist.clone().unwrap_or_default()),
            }
        }
        fn make_artist_key(t: &Track) -> String {
            t.artist.clone().unwrap_or_default()
        }
        fn make_composer_key(t: &Track) -> String {
            t.composer.clone().unwrap_or_default()
        }

        // Assign album_id per track.
        let mut album_map: HashMap<AlbumKey, u32> = HashMap::new();
        let mut next_album_id: u32 = 1;
        let album_ids: Vec<u32> = self
            .tracks
            .iter()
            .map(|t| {
                let key = make_album_key(t);
                *album_map.entry(key).or_insert_with(|| {
                    let id = next_album_id;
                    next_album_id += 1;
                    id
                })
            })
            .collect();

        // Assign artist_id per track.
        let mut artist_map: HashMap<String, u32> = HashMap::new();
        let mut next_artist_id: u32 = 1;
        let artist_ids: Vec<u32> = self
            .tracks
            .iter()
            .map(|t| {
                let key = make_artist_key(t);
                *artist_map.entry(key).or_insert_with(|| {
                    let id = next_artist_id;
                    next_artist_id += 1;
                    id
                })
            })
            .collect();

        // Assign composer_id per track.
        let mut composer_map: HashMap<String, u32> = HashMap::new();
        let mut next_composer_id: u32 = 1;
        let composer_ids: Vec<u32> = self
            .tracks
            .iter()
            .map(|t| {
                let key = make_composer_key(t);
                *composer_map.entry(key).or_insert_with(|| {
                    let id = next_composer_id;
                    next_composer_id += 1;
                    id
                })
            })
            .collect();

        // How many unique albums and artists?
        let num_albums = next_album_id - 1;
        let num_artists = next_artist_id - 1;

        let mut used: std::collections::HashSet<u64> = self.tracks.iter().map(|t| t.dbid).collect();
        let mut generate_ids = |count: u32| -> Vec<u64> {
            (0..count)
                .map(|_| {
                    let id = unique_id(&used);
                    used.insert(id);
                    id
                })
                .collect()
        };
        let album_sql = generate_ids(num_albums);
        let artist_sql = generate_ids(num_artists);
        let composer_sql = generate_ids(next_composer_id - 1);
        let mut album_reps = vec![usize::MAX; num_albums as usize];
        let mut artist_reps = vec![usize::MAX; num_artists as usize];
        for (index, (&album, &artist)) in album_ids.iter().zip(&artist_ids).enumerate() {
            let album_rep = &mut album_reps[album as usize - 1];
            if *album_rep == usize::MAX {
                *album_rep = index;
            }
            let artist_rep = &mut artist_reps[artist as usize - 1];
            if *artist_rep == usize::MAX {
                *artist_rep = index;
            }
        }
        let prepared = PreparedWriteIds {
            track_dbids: self.tracks.iter().map(|track| track.dbid).collect(),
            album_sql_ids: album_ids
                .iter()
                .map(|id| album_sql[*id as usize - 1])
                .collect(),
            artist_sql_ids: artist_ids
                .iter()
                .map(|id| artist_sql[*id as usize - 1])
                .collect(),
            composer_sql_ids: composer_ids
                .iter()
                .map(|id| composer_sql[*id as usize - 1])
                .collect(),
        };

        // ----------------------------------------------------------------
        // Step 2: Determine mhsd count.
        // ----------------------------------------------------------------
        let mhsd_count: u32 = if self.genius_cuid.is_some() { 9 } else { 8 };

        // ----------------------------------------------------------------
        // Step 3: Write.
        // ----------------------------------------------------------------
        let mut w = Writer::new();
        w.timezone_shift = timezone_shift;

        // ---- mhbd header (244 bytes = 0xF4) ----
        let mhbd_start = w.pos(); // = 0
        w.put_header(b"mhbd"); // +0x00
        w.put_u32_le(244); // +0x04 header_size
        let mhbd_total_pos = w.pos();
        w.put_u32_le(0xFFFF_FFFF); // +0x08 total_size (fill later)
        w.put_u32_le(1); // +0x0C children_type
        w.put_u32_le(0x30); // +0x10 version (hardcoded)
        w.put_u32_le(mhsd_count); // +0x14 mhsd count
        w.put_u64_le(self.id); // +0x18 id
        w.put_u16_le(self.platform); // +0x20 platform
        w.put_zeros(2); // +0x22
        w.put_u64_le(self.id_0x24); // +0x24 id_0x24
        w.put_zeros(4); // +0x2C
                        // hashing scheme (u16) + 10 zero u16s at 0x30-0x44
        w.put_zeros(2 + 10 * 2); // +0x30: 22 bytes = 0x16
        w.put_u16_le(self.lang); // +0x46 lang
        w.put_u64_le(self.pid); // +0x48 pid
        w.put_zeros(8); // +0x50 8 zero bytes
        w.put_zeros(20); // +0x58 hash58 area (20 bytes)
                         // Now at 0x6C
        w.put_i32_le(self.tz_offset); // +0x6C tz_offset
        w.put_zeros(4); // +0x70 checksum type=0 (4 bytes)
        w.put_zeros(46); // +0x74 46 more bytes
                         // Now at 0x70 + 4 + 46 = 0xA0? Let's count:
                         // After mhbd magic (4) + hdr_size(4) + total(4) + children_type(4) = 16 (0x10)
                         // version(4) + mhsd_count(4) = 8 → at 0x18
                         // id(8) → at 0x20
                         // platform(2) → at 0x22
                         // zeros(2) → at 0x24
                         // id_0x24(8) → at 0x2C
                         // zeros(4) → at 0x30
                         // hashing(2) + 10*u16(20) = 22 → at 0x46
                         // lang(2) → at 0x48
                         // pid(8) → at 0x50
                         // zeros(8) → at 0x58
                         // zeros(20) → at 0x6C
                         // tz_offset(4) → at 0x70
                         // zeros(4) → at 0x74
                         // zeros(46) → at 0xA2
                         // We need to reach exactly 244 = 0xF4 bytes total.
                         // Currently at 0xA2. Need 0xF4 - 0xA2 = 0x52 = 82 more zeros.
        w.put_zeros(82); // padding to reach 0xF4
        debug_assert_eq!(w.pos(), mhbd_start + 244);

        // ---- mhsd type 1 (track list) ----
        let mhsd1_start = w.pos();
        w.put_header(b"mhsd");
        w.put_u32_le(96); // hdr_size
        let mhsd1_total_pos = w.pos();
        w.put_u32_le(0xFFFF_FFFF); // total (fill later)
        w.put_u32_le(1); // type = 1
        w.put_zeros(80); // padding to 96 bytes total mhsd header
                         // mhlt header (92 bytes = 0x5C total)
                         // Layout: "mhlt"(4) + hdr_size(4) + track_count(4) + zeros(80) = 92 bytes
                         // NOTE: mhlt has NO total_size field — the count is directly at offset 8.
        w.put_header(b"mhlt");
        w.put_u32_le(92); // hdr_size = 0x5C
        w.put_u32_le(self.tracks.len() as u32); // track_count at offset +8
        w.put_zeros(80); // padding: 4+4+4+80 = 92 bytes

        // Write each mhit + string MHODs.
        for (track_idx, track) in self.tracks.iter().enumerate() {
            let mhit_start = w.pos();
            let new_id = new_ids[track_idx];
            let album_id = album_ids[track_idx];
            let artist_id = artist_ids[track_idx];
            let composer_id = composer_ids[track_idx];

            // mhit fixed header (0x248 = 584 bytes).
            w.put_header(b"mhit"); // +0x00
            w.put_u32_le(0x248); // +0x04 header_size
            let mhit_total_pos = w.pos();
            w.put_u32_le(0xFFFF_FFFF); // +0x08 total_size (fill later)
            let mhit_mhod_count_pos = w.pos();
            w.put_u32_le(0xFFFF_FFFF); // +0x0C mhod_count (fill later)
            w.put_u32_le(new_id); // +0x10 new id
            w.put_u32_le(track.visible as u32); // +0x14 visible
            w.put_u32_le(track.filetype_marker); // +0x18 filetype_marker
            w.put_u8(track.type1); // +0x1C type1
            w.put_u8(track.type2); // +0x1D type2
            w.put_u8(track.compilation as u8); // +0x1E compilation
            w.put_u8(track.rating as u8); // +0x1F rating
            w.put_u32_le(unix_to_mac(track.time_modified, timezone_shift)); // +0x20
            w.put_u32_le(track.size); // +0x24
            w.put_u32_le(track.duration_ms); // +0x28
            w.put_u32_le(track.track_number); // +0x2C
            w.put_u32_le(track.track_count); // +0x30
            w.put_u32_le(track.year); // +0x34
            w.put_u32_le(track.bitrate); // +0x38
                                         // +0x3C: sample_rate packed: (sample_rate << 16) | sample_rate_low
            let sr_packed = ((track.sample_rate as u32) << 16) | (track.sample_rate_low as u32);
            w.put_u32_le(sr_packed); // +0x3C
            w.put_i32_le(track.volume); // +0x40
            w.put_u32_le(track.start_time_ms); // +0x44
            w.put_u32_le(track.stop_time_ms); // +0x48
            w.put_u32_le(track.sound_check); // +0x4C
            w.put_u32_le(track.play_count); // +0x50
            w.put_u32_le(track.play_count2); // +0x54
            w.put_u32_le(unix_to_mac(track.time_played, timezone_shift)); // +0x58
            w.put_u32_le(track.disc_number); // +0x5C
            w.put_u32_le(track.disc_count); // +0x60
            w.put_u32_le(track.drm_user_id); // +0x64
            w.put_u32_le(unix_to_mac(track.time_added, timezone_shift)); // +0x68
            w.put_u32_le(track.bookmark_time_ms); // +0x6C
            w.put_u64_le(track.dbid); // +0x70
                                      // +0x78: checked: 0=checked, 1=unchecked (inverted)
            w.put_u8(if track.checked { 0 } else { 1 }); // +0x78
            w.put_u8(track.app_rating); // +0x79
            w.put_u16_le(track.bpm); // +0x7A
            w.put_u16_le(track.artwork_count); // +0x7C
            w.put_u16_le(track.unk126); // +0x7E
            w.put_u32_le(track.artwork_size); // +0x80
            w.put_u32_le(0); // +0x84 unk132
            w.put_f32_le(track.sample_rate2); // +0x88
            w.put_u32_le(unix_to_mac(track.time_released, timezone_shift)); // +0x8C
            w.put_u16_le(track.unk144); // +0x90
            w.put_u16_le(track.explicit_flag); // +0x92
            w.put_u32_le(0); // +0x94 unk148
            w.put_u32_le(0); // +0x98 unk152
            w.put_u32_le(track.skip_count); // +0x9C
            w.put_u32_le(unix_to_mac(track.last_skipped, timezone_shift)); // +0xA0
            w.put_u8(track.has_artwork); // +0xA4
            w.put_u8(track.skip_when_shuffling as u8); // +0xA5
            w.put_u8(track.remember_playback_position as u8); // +0xA6
            w.put_u8(0); // +0xA7 flag4
            w.put_u64_le(track.dbid2); // +0xA8
            w.put_u8(track.lyrics_flag as u8); // +0xB0
            w.put_u8(track.is_movie as u8); // +0xB1
            w.put_u8(track.mark_unplayed as u8); // +0xB2
            w.put_u8(0); // +0xB3 unk179
            w.put_u32_le(0); // +0xB4 unk180
            w.put_u32_le(track.pregap); // +0xB8
            w.put_u64_le(track.samplecount); // +0xBC
            w.put_u32_le(0); // +0xC4 unk196
            w.put_u32_le(track.postgap); // +0xC8
            w.put_u32_le(0); // +0xCC unk204
            w.put_u32_le(track.media_type); // +0xD0
            w.put_u32_le(track.season_number); // +0xD4
            w.put_u32_le(track.episode_number); // +0xD8
            w.put_u32_le(0); // +0xDC unk220
            w.put_u32_le(0); // +0xE0 unk224
            w.put_u32_le(0); // +0xE4 unk228
            w.put_u32_le(0); // +0xE8 unk232
            w.put_u32_le(0); // +0xEC unk236
            w.put_u32_le(0); // +0xF0 unk240
            w.put_u32_le(0); // +0xF4 unk244
            w.put_u32_le(track.gapless_data); // +0xF8
            w.put_u32_le(0); // +0xFC unk252
            w.put_u16_le(track.gapless_track_flag); // +0x100
            w.put_u16_le(track.gapless_album_flag); // +0x102
                                                    // +0x104: 7 × u32 = 28 zero bytes
            w.put_zeros(28); // +0x104
                             // Now at +0x120
            w.put_u32_le(album_id); // +0x120
            w.put_u64_le(self.id_0x24); // +0x124
            w.put_u32_le(track.size); // +0x12C
            w.put_u32_le(0); // +0x130
                             // +0x134: 0x808080808080LL as LE u64 = bytes [80,80,80,80,80,80,00,00]
            w.put_u64_le(0x0000_8080_8080_8080u64); // +0x134
            w.put_u32_le(0); // +0x13C
            w.put_u32_le(0); // +0x140
            w.put_u32_le(0); // +0x144
                             // +0x148: epub/pdf flag
            let epub_pdf = if (track.media_type & ITDB_MEDIATYPE_EPUB_BOOK) != 0
                || (track.media_type & ITDB_MEDIATYPE_PDF_BOOK) != 0
            {
                0x0001_0001u32
            } else {
                0u32
            };
            w.put_u32_le(epub_pdf); // +0x148
                                    // +0x14C: 5 × u32 = 20 zero bytes
            w.put_zeros(20); // +0x14C
                             // Now at +0x160
            w.put_u32_le(track.mhii_link); // +0x160
            w.put_u32_le(0); // +0x164
            w.put_u32_le(1); // +0x168
            w.put_u32_le(0); // +0x16C
                             // +0x170: 28 × u32 = 112 zero bytes
            w.put_zeros(112); // +0x170
                              // Now at +0x1E0
            w.put_u32_le(artist_id); // +0x1E0
                                     // +0x1E4: 4 × u32 = 16 zero bytes
            w.put_zeros(16); // +0x1E4
                             // Now at +0x1F4
            w.put_u32_le(composer_id); // +0x1F4
                                       // +0x1F8: 20 × u32 = 80 zero bytes, padding to 0x248
            w.put_zeros(80); // +0x1F8
            debug_assert_eq!(w.pos() - mhit_start, 0x248);

            // Write string MHODs.
            let mhod_fields: &[(u32, Option<&str>)] = &[
                (MHOD_TITLE, track.title.as_deref()),
                (MHOD_PATH, track.ipod_path.as_deref()),
                (MHOD_ALBUM, track.album.as_deref()),
                (MHOD_ARTIST, track.artist.as_deref()),
                (MHOD_GENRE, track.genre.as_deref()),
                (MHOD_FILETYPE, track.filetype.as_deref()),
                (MHOD_COMMENT, track.comment.as_deref()),
                (MHOD_CATEGORY, track.category.as_deref()),
                (MHOD_COMPOSER, track.composer.as_deref()),
                (MHOD_GROUPING, track.grouping.as_deref()),
                (MHOD_DESCRIPTION, track.description.as_deref()),
                (MHOD_PODCASTURL, track.podcasturl.as_deref()),
                (MHOD_PODCASTRSS, track.podcastrss.as_deref()),
                (MHOD_SUBTITLE, track.subtitle.as_deref()),
                (MHOD_TVSHOW, track.tvshow.as_deref()),
                (MHOD_TVEPISODE, track.tvepisode.as_deref()),
                (MHOD_TVNETWORK, track.tvnetwork.as_deref()),
                (MHOD_ALBUMARTIST, track.album_artist.as_deref()),
                (MHOD_SORT_ARTIST, track.sort_artist.as_deref()),
                (MHOD_KEYWORDS, track.keywords.as_deref()),
                (MHOD_SORT_TITLE, track.sort_title.as_deref()),
                (MHOD_SORT_ALBUM, track.sort_album.as_deref()),
                (MHOD_SORT_ALBUMARTIST, track.sort_album_artist.as_deref()),
                (MHOD_SORT_COMPOSER, track.sort_composer.as_deref()),
                (MHOD_SORT_TVSHOW, track.sort_tvshow.as_deref()),
            ];
            let mut mhod_count = 0u32;
            for &(mhod_type, opt_str) in mhod_fields {
                if let Some(s) = opt_str {
                    write_string_mhod(&mut w, mhod_type, s);
                    mhod_count += 1;
                }
            }

            // Write MHOD type 17 (chapter data) if present.
            if let Some(cd) = track.chapterdata.as_ref().filter(|cd| !cd.is_empty()) {
                write_mhod_chapterdata(&mut w, cd);
                mhod_count += 1;
            }

            // Fill in mhit total_size and mhod_count.
            let mhit_total = (w.pos() - mhit_start) as u32;
            w.fill_u32_le_at(mhit_total_pos, mhit_total);
            w.fill_u32_le_at(mhit_mhod_count_pos, mhod_count);
        }

        // Fill mhsd1 total.
        let mhsd1_total = (w.pos() - mhsd1_start) as u32;
        w.fill_u32_le_at(mhsd1_total_pos, mhsd1_total);

        // ---- mhsd types 3 and 2: every playlist in both, as libgpod does ----
        // Only type 3 groups podcasts by show. Entries of those groups take ids after the tracks'.
        let mut next_id = self.tracks.len() as u32 + 1;
        let all_playlists: Vec<&Playlist> = self.playlists.iter().collect();
        for mhsd_type in [3, 2] {
            write_playlist_mhsd(
                &mut w,
                mhsd_type,
                &all_playlists,
                &self.tracks,
                &old_to_new,
                &mut next_id,
            )?;
        }

        // ---- mhsd type 5 (mhsd5_playlists) ----
        {
            let pl5: Vec<&Playlist> = self.mhsd5_playlists.iter().collect();
            write_playlist_mhsd(
                &mut w,
                5,
                &pl5,
                &self.tracks,
                &old_to_new,
                &mut next_id,
            )?;
        }

        // ---- mhsd type 4 (album index) ----
        {
            let mhsd4_start = w.pos();
            w.put_header(b"mhsd");
            w.put_u32_le(96);
            let mhsd4_total_pos = w.pos();
            w.put_u32_le(0xFFFF_FFFF);
            w.put_u32_le(4);
            w.put_zeros(80);

            // mhla
            w.put_header(b"mhla");
            w.put_u32_le(92);
            w.put_u32_le(num_albums);
            w.put_zeros(80);

            for album_id in 1..=num_albums {
                let track = &self.tracks[album_reps[album_id as usize - 1]];
                let start = w.pos();
                w.put_header(b"mhia");
                w.put_u32_le(88);
                w.put_u32_le(0);
                w.put_u32_le(0);
                w.put_u32_le(album_id);
                w.put_u64_le(album_sql[album_id as usize - 1]);
                w.put_u32_le(2);
                w.put_zeros(56);
                let mut count = 0;
                for (kind, value) in [
                    (200, track.album.as_deref()),
                    (
                        201,
                        track
                            .album_artist
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .or(track.artist.as_deref()),
                    ),
                    (
                        202,
                        track
                            .sort_album_artist
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .or(track.sort_artist.as_deref()),
                    ),
                ] {
                    if let Some(value) = value.filter(|s| !s.is_empty()) {
                        write_string_mhod(&mut w, kind, value);
                        count += 1;
                    }
                }
                w.fill_u32_le_at(start + 8, (w.pos() - start) as u32);
                w.fill_u32_le_at(start + 12, count);
            }
            let mhsd4_total = (w.pos() - mhsd4_start) as u32;
            w.fill_u32_le_at(mhsd4_total_pos, mhsd4_total);
        }

        // ---- mhsd type 8 (artist index) ----
        {
            let mhsd8_start = w.pos();
            w.put_header(b"mhsd");
            w.put_u32_le(96);
            let mhsd8_total_pos = w.pos();
            w.put_u32_le(0xFFFF_FFFF);
            w.put_u32_le(8);
            w.put_zeros(80);

            // mhli
            w.put_header(b"mhli");
            w.put_u32_le(92);
            w.put_u32_le(num_artists);
            w.put_zeros(80);

            for artist_id in 1..=num_artists {
                let track = &self.tracks[artist_reps[artist_id as usize - 1]];
                let start = w.pos();
                w.put_header(b"mhii");
                w.put_u32_le(80);
                w.put_u32_le(0);
                w.put_u32_le(0);
                w.put_u32_le(artist_id);
                w.put_u64_le(artist_sql[artist_id as usize - 1]);
                w.put_u32_le(2);
                w.put_zeros(48);
                if let Some(artist) = track.artist.as_deref().filter(|s| !s.is_empty()) {
                    write_string_mhod(&mut w, 300, artist);
                    w.fill_u32_le_at(start + 12, 1);
                }
                w.fill_u32_le_at(start + 8, (w.pos() - start) as u32);
            }
            let mhsd8_total = (w.pos() - mhsd8_start) as u32;
            w.fill_u32_le_at(mhsd8_total_pos, mhsd8_total);
        }

        // ---- mhsd type 6 (empty list) ----
        {
            w.put_header(b"mhsd");
            w.put_u32_le(96);
            w.put_u32_le(96 + 92);
            w.put_u32_le(6);
            w.put_zeros(80);
            write_empty_track_list(&mut w);
        }

        // ---- mhsd type 10 (empty list) ----
        {
            w.put_header(b"mhsd");
            w.put_u32_le(96);
            w.put_u32_le(96 + 92);
            w.put_u32_le(10);
            w.put_zeros(80);
            write_empty_track_list(&mut w);
        }

        // ---- mhsd type 9 (genius cuid), if present ----
        if let Some(cuid) = &self.genius_cuid {
            let cuid_bytes = cuid.as_bytes();
            let total = 96 + cuid_bytes.len() as u32;
            w.put_header(b"mhsd");
            w.put_u32_le(96);
            w.put_u32_le(total);
            w.put_u32_le(9);
            w.put_zeros(80);
            w.put_bytes(cuid_bytes);
        }

        // ---- fix_header: fill mhbd total_size ----
        let total_size = w.pos() as u32;
        w.fill_u32_le_at(mhbd_total_pos, total_size);

        Ok((w.buf, prepared))
    }

    /// Serialize this database and write it to `path`.
    ///
    /// Mirrors `itdb_write_file()` from `itdb_itunesdb.c`.  The bytes are
    /// produced by [`ItunesDb::serialize`] and written atomically via a
    /// temporary sibling file that is renamed into place on success.
    pub fn write_file(&self, path: &Path) -> crate::Result<()> {
        let data = self.serialize()?;
        Self::write_serialized_file(path, &data)
    }

    /// Write a zlib-compressed iTunesCDB to `path`.
    ///
    /// This writes the binary format only. Devices that require a checksum or
    /// companion SQLite databases need those steps performed separately.
    pub fn write_compressed_file(&self, path: &Path) -> crate::Result<()> {
        let data = crate::zlib::compress_itunescdb(&self.serialize()?)?;
        Self::write_serialized_file(path, &data)
    }

    /// Serialize in the format selected by the device's capabilities.
    /// The returned bytes do not include a device checksum.
    pub fn serialize_for_device(
        &self,
        capabilities: &crate::device::DeviceCapabilities<'_>,
    ) -> crate::Result<Vec<u8>> {
        let data = self.serialize()?;
        if capabilities.supports_compressed_itunesdb() {
            crate::zlib::compress_itunescdb(&data)
        } else {
            Ok(data)
        }
    }

    fn write_serialized_file(path: &Path, data: &[u8]) -> crate::Result<()> {
        // Write to a temp sibling then rename for atomic replace.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Write this database to the mountpoint stored in `self.mountpoint`.
    ///
    /// Based on `itdb_write()` from `itdb_itunesdb.c`, including pending artwork.
    /// Shuffle devices also receive an iTunesSD companion database. Devices
    /// requiring SQLite companion databases are staged, signed and installed
    /// as a set. iPhone-family devices require the `iphone` feature.
    /// Retained recovery backups from an incomplete device write block new writes.
    ///
    /// Requires `self.mountpoint` to be set; returns an error otherwise.
    /// This shared-reference API leaves pending artwork in memory after a
    /// successful write. Use [`Self::write_to_mountpoint_and_refresh`] or
    /// reload the database before writing it again.
    /// After writing the database, calls [`Self::rename_post_write_files`] to
    /// retire `Play Counts`, `OTGPlaylistInfo`, `iTunesShuffle`, and
    /// `iTunesStats`, mirroring the C post-write cleanup.
    pub fn write_to_mountpoint(&self) -> crate::Result<()> {
        let mountpoint = self.mountpoint.as_deref().ok_or_else(|| {
            itunes_err("ItunesDb::write_to_mountpoint requires a mountpoint to be set")
        })?;
        let itunes_dir = get_itunes_dir(mountpoint).ok_or_else(|| {
            crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "iTunes control directory not found under '{}'",
                    mountpoint.display()
                ),
            ))
        })?;
        crate::sqlite::reject_pending_device_recovery(&itunes_dir)?;
        let (flat, generation, extended) = self.artwork_device_info(mountpoint)?;
        let caps = match extended.as_ref() {
            Some(props) => crate::device::DeviceCapabilities::with_sysinfo(generation, props),
            None => crate::device::DeviceCapabilities::new(generation),
        };
        if caps.supports_sqlite() {
            if caps.is_iphone_family() {
                #[cfg(feature = "iphone")]
                return self.write_iphone_compressed_to_mountpoint(
                    mountpoint,
                    &itunes_dir,
                    &caps,
                    flat.as_ref(),
                    extended.as_ref(),
                );
                #[cfg(not(feature = "iphone"))]
                return Err(itunes_err(
                    "iPhone compressed writes require the iphone feature",
                ));
            }
            return self.write_compressed_to_mountpoint(
                mountpoint,
                &itunes_dir,
                &caps,
                flat.as_ref(),
                extended.as_ref(),
                None,
            );
        }
        let timezone = crate::tzinfo::timezone_for_mountpoint(mountpoint);
        let pending = self.prepare_pending_artwork(mountpoint, &caps, timezone)?;
        let database = pending.as_ref().map_or(self, |(db, _)| db);
        let mut data = database.serialize_prepared_with_timezone(timezone)?.0;
        if caps.supports_compressed_itunesdb() {
            data = crate::zlib::compress_itunescdb(&data)?;
        }
        match caps.checksum_type() {
            crate::device::ChecksumType::None => {}
            crate::device::ChecksumType::Hash58 => {
                let uuid = flat
                    .as_ref()
                    .and_then(|s| s.get_uuid())
                    .or_else(|| extended.as_ref().and_then(|s| s.firewire_id()))
                    .ok_or_else(|| {
                        itunes_err("device FirewireGuid is required for database signing")
                    })?;
                crate::hash::write_hash58(&mut data, uuid)?;
            }
            _ => {
                return Err(itunes_err(
                    "device checksum type is not supported by the mountpoint writer",
                ))
            }
        }
        let shuffle = if caps.is_shuffle() {
            match caps.shadow_db_version() {
                crate::device::ShadowDbVersion::V1 => Some(database.serialize_itunessd(true)?),
                crate::device::ShadowDbVersion::V2 => Some(database.serialize_itunessd(false)?),
                _ => return Err(itunes_err("unsupported Shuffle database version")),
            }
        } else {
            None
        };
        if let Some((_, artwork)) = pending.as_ref() {
            return self.write_uncompressed_artwork_stage(
                mountpoint,
                &itunes_dir,
                artwork,
                &data,
                shuffle.as_deref(),
                |_, file, data| file.write_all(data),
            );
        }
        if let Some(shuffle) = shuffle {
            Self::write_serialized_file(&itunes_dir.join("iTunesSD"), &shuffle)?;
        }
        Self::write_serialized_file(&itunes_dir.join("iTunesDB"), &data)?;
        Self::rename_post_write_files(mountpoint)
    }

    fn write_uncompressed_artwork_stage(
        &self,
        mountpoint: &Path,
        itunes_dir: &Path,
        artwork: &PendingArtworkWrite,
        data: &[u8],
        shuffle: Option<&[u8]>,
        mut write_database: impl FnMut(&Path, &mut std::fs::File, &[u8]) -> std::io::Result<()>,
    ) -> Result<()> {
        static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);
        let staging = create_device_write_stage(itunes_dir, &NEXT_STAGE)?;
        let result = (|| {
            let path = staging.join("iTunesDB");
            write_database(&path, &mut std::fs::File::create(&path)?, data)?;
            if let Some(bytes) = shuffle {
                std::fs::write(staging.join("iTunesSD"), bytes)?;
            }
            let artwork_stage = staging.join("artwork");
            artwork.stage_with_database_write(&artwork_stage, write_database)?;
            let names: Vec<_> = artwork.filenames().collect();
            let installed = crate::sqlite::install_staged_uncompressed_with_artwork(
                &staging,
                itunes_dir,
                shuffle.is_some(),
                crate::sqlite::ArtworkInstall {
                    directory: &artwork.directory,
                    filenames: &names,
                    expected_database: artwork.previous_database.as_deref(),
                    retired: &artwork.reclamation.retired,
                },
            );
            self.clear_artwork_cache();
            installed?;
            Self::rename_post_write_files(mountpoint)
        })();
        if !staging
            .join(crate::sqlite::DEVICE_WRITE_BACKUP_DIR)
            .exists()
        {
            for name in ["iTunesDB", "iTunesSD"] {
                let _ = std::fs::remove_file(staging.join(name));
            }
            let artwork_stage = staging.join("artwork");
            for file in artwork.filenames() {
                if let Some(name) = file.strip_prefix(':') {
                    let _ = std::fs::remove_file(artwork_stage.join(name));
                }
            }
            let _ = std::fs::remove_file(artwork_stage.join("ArtworkDB"));
            let _ = std::fs::remove_dir(&artwork_stage);
            let _ = std::fs::remove_dir(&staging);
        }
        result
    }

    /// Write to the mountpoint and refresh successfully installed artwork IDs
    /// in this in-memory database. If refresh fails after installation, the
    /// error describes a post-write failure and pending artwork is retained.
    pub fn write_to_mountpoint_and_refresh(&mut self) -> crate::Result<()> {
        let pending: Vec<u64> = self
            .tracks
            .iter()
            .filter(|track| track.pending_artwork.is_some())
            .map(|track| track.dbid)
            .collect();
        let removed = self.tracks.iter().any(|track| track.has_artwork == 2);
        let artwork_links = self
            .tracks
            .iter()
            .any(|track| track.artwork_id != 0 || track.mhii_link != 0);
        self.write_to_mountpoint()?;
        if pending.is_empty() && !removed && !artwork_links {
            return Ok(());
        }
        let mountpoint = self
            .mountpoint
            .as_deref()
            .ok_or_else(|| itunes_err("missing mountpoint after write"))?;
        let updated = Self::parse_from_mountpoint(mountpoint).map_err(|error| {
            itunes_err(format!(
                "database was written but artwork refresh failed: {error}"
            ))
        })?;
        let ids: std::collections::HashMap<u64, (u32, u32)> = updated
            .tracks
            .iter()
            .map(|track| (track.dbid, (track.artwork_id, track.mhii_link)))
            .collect();
        if pending
            .iter()
            .any(|dbid| ids.get(dbid).is_none_or(|(id, _)| *id == 0))
        {
            return Err(itunes_err(
                "database was written but installed artwork could not be refreshed",
            ));
        }
        for track in &mut self.tracks {
            if track.pending_artwork.is_some() {
                let (id, link) = ids[&track.dbid];
                track.artwork_id = id;
                track.mhii_link = link;
                track.pending_artwork = None;
                track.pending_artwork_timestamp = None;
            } else if let Some(&(id, link)) = ids.get(&track.dbid) {
                if id != 0 {
                    track.artwork_id = id;
                    track.mhii_link = link;
                }
            }
        }
        let limit = self.artwork_cache.memory_limit();
        self.artwork_cache = updated.artwork_cache;
        self.artwork_cache.set_memory_limit(limit);
        Ok(())
    }

    fn write_compressed_to_mountpoint(
        &self,
        mountpoint: &Path,
        itunes_dir: &Path,
        caps: &crate::device::DeviceCapabilities<'_>,
        flat: Option<&crate::device::FlatSysInfo>,
        extended: Option<&crate::sysinfo::SysInfoProperties>,
        supplied_commands: Option<Vec<String>>,
    ) -> crate::Result<()> {
        static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

        let timezone = crate::tzinfo::timezone_for_mountpoint(mountpoint);
        let pending = self.prepare_pending_artwork(mountpoint, caps, timezone)?;
        let database = pending.as_ref().map_or(self, |(db, _)| db);
        if database
            .tracks
            .iter()
            .any(|track| track.has_artwork == 1 && track.artwork_id == 0)
        {
            return Err(itunes_err(
                "compressed write requires associated ArtworkDB IDs for tracks with artwork",
            ));
        }
        let guid = flat
            .and_then(|s| s.get_uuid())
            .or_else(|| extended.and_then(|s| s.firewire_id()))
            .ok_or_else(|| itunes_err("device FirewireGuid is required for database signing"))?;
        let hash_info = crate::paths::get_device_dir(mountpoint)
            .and_then(|dir| crate::resolve_path(&dir, ["HashInfo"]));
        let commands = match supplied_commands {
            Some(commands) => commands,
            None => crate::sqlite::discover_postprocess_commands(mountpoint)?,
        };
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        let locale = ["LC_ALL", "LC_COLLATE", "LANG"]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| "und".to_owned());
        let collator = crate::sqlite::LibraryCollator::for_host(&locale)?;
        let staging = create_device_write_stage(itunes_dir, &NEXT_STAGE)?;
        let result = (|| {
            crate::sqlite::create_compressed_device_stage(
                &staging,
                database,
                caps.checksum_type(),
                guid,
                hash_info.as_deref(),
                &commands,
                caps.is_iphone_family(),
                |a, b| collator.compare(a, b),
            )?;
            if let Some((_, artwork)) = pending.as_ref() {
                let artwork_stage = staging.join("artwork");
                artwork.stage(&artwork_stage)?;
                let names: Vec<_> = artwork.filenames().collect();
                let installed = crate::sqlite::install_staged_device_write_with_artwork(
                    &staging,
                    itunes_dir,
                    crate::sqlite::ArtworkInstall {
                        directory: &artwork.directory,
                        filenames: &names,
                        expected_database: artwork.previous_database.as_deref(),
                        retired: &artwork.reclamation.retired,
                    },
                );
                self.clear_artwork_cache();
                installed?;
            } else {
                crate::sqlite::install_staged_device_write(&staging, itunes_dir)?;
            }
            Self::rename_post_write_files(mountpoint)
        })();
        // A failed rollback leaves backups in staging for manual recovery.
        if !staging
            .join(crate::sqlite::DEVICE_WRITE_BACKUP_DIR)
            .exists()
        {
            for name in [
                "Dynamic.itdb",
                "Extras.itdb",
                "Genius.itdb",
                "Library.itdb",
                "Locations.itdb",
                "Locations.itdb.cbk",
                "iTunesCDB",
                "iTunesDB",
            ] {
                let _ = std::fs::remove_file(staging.join(name));
            }
            if let Some((_, artwork)) = pending.as_ref() {
                let artwork_stage = staging.join("artwork");
                for file in artwork.filenames() {
                    if let Some(name) = file.strip_prefix(':') {
                        let _ = std::fs::remove_file(artwork_stage.join(name));
                    }
                }
                let _ = std::fs::remove_file(artwork_stage.join("ArtworkDB"));
                let _ = std::fs::remove_dir(artwork_stage);
            }
            let _ = std::fs::remove_dir(&staging);
        }
        result
    }

    #[cfg(feature = "iphone")]
    fn write_iphone_compressed_to_mountpoint(
        &self,
        mountpoint: &Path,
        itunes_dir: &Path,
        caps: &crate::device::DeviceCapabilities<'_>,
        flat: Option<&crate::device::FlatSysInfo>,
        extended: Option<&crate::sysinfo::SysInfoProperties>,
    ) -> crate::Result<()> {
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(itunes_err(
                "synchronous iPhone writes cannot run inside a Tokio runtime",
            ));
        }
        let guid = flat
            .and_then(|s| s.get_uuid())
            .or_else(|| extended.and_then(|s| s.firewire_id()))
            .ok_or_else(|| itunes_err("device FirewireGuid is required for iPhone sync"))?;
        let runtime = tokio::runtime::Runtime::new().map_err(crate::Error::from)?;
        let sync = if self.iphone_sync_context.is_some() {
            None
        } else {
            Some(runtime.block_on(crate::iphone::start_sync(guid))?)
        };
        let result = runtime
            .block_on(crate::iphone::discover_postprocess_commands(guid))
            .and_then(|commands| {
                self.write_compressed_to_mountpoint(
                    mountpoint,
                    itunes_dir,
                    caps,
                    flat,
                    extended,
                    Some(commands),
                )
            });
        let stop_result = match sync {
            Some(sync) => runtime.block_on(crate::iphone::stop_sync(sync)),
            None => Ok(()),
        };
        result.and(stop_result)
    }

    /// Rename and remove post-write ancillary files on a mounted iPod.
    ///
    /// Mirrors `itdb_rename_files()` from `itdb_itunesdb.c`:
    /// - Renames `"Play Counts"` → `"Play Counts.bak"` (case-insensitive
    ///   search via [`crate::resolve_path`]).
    /// - Removes `"OTGPlaylistInfo"`, `"iTunesShuffle"`, and `"iTunesStats"`
    ///   if present.
    ///
    /// Returns `Err` when the iTunes control directory cannot be found or
    /// when any rename/remove fails.  The first error encountered is
    /// returned; subsequent operations are still attempted.
    pub fn rename_post_write_files(mountpoint: &Path) -> crate::Result<()> {
        use crate::resolve_path;

        let itunes_dir = get_itunes_dir(mountpoint).ok_or_else(|| {
            crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "iTunes control directory not found under {}",
                    mountpoint.display()
                ),
            ))
        })?;

        let mut first_err: Option<crate::Error> = None;

        // Rename "Play Counts" → "Play Counts.bak".
        if let Some(plc) = resolve_path(&itunes_dir, ["Play Counts"]) {
            let dest = itunes_dir.join("Play Counts.bak");
            if let Err(e) = std::fs::rename(&plc, &dest) {
                first_err.get_or_insert_with(|| e.into());
            }
        }

        // Remove OTGPlaylistInfo, iTunesShuffle, iTunesStats.
        for name in &["OTGPlaylistInfo", "iTunesShuffle", "iTunesStats"] {
            if let Some(p) = resolve_path(&itunes_dir, [name]) {
                if let Err(e) = std::fs::remove_file(&p) {
                    first_err.get_or_insert_with(|| e.into());
                }
            }
        }

        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    // -----------------------------------------------------------------------
    // iTunesSD (iPod Shuffle) write path
    // -----------------------------------------------------------------------

    /// Build the MPL-ordered track list used by the iTunesSD serializer.
    ///
    /// Mirrors `prepare_itdb_for_write()` track reordering: master-playlist
    /// members appear first (in MPL order), followed by remaining tracks in
    /// their original `self.tracks` order.
    fn itunessd_track_order(&self) -> Vec<&Track> {
        use std::collections::HashSet;
        let id_to_track: std::collections::HashMap<u32, &Track> =
            self.tracks.iter().map(|t| (t.id, t)).collect();
        let mpl_ids: &[u32] = self
            .playlists
            .first()
            .filter(|p| p.is_master)
            .map(|p| p.track_ids.as_slice())
            .unwrap_or(&[]);
        let mpl_id_set: HashSet<u32> = mpl_ids.iter().copied().collect();
        let mut ordered: Vec<&Track> = Vec::with_capacity(self.tracks.len());
        for tid in mpl_ids {
            if let Some(t) = id_to_track.get(tid) {
                ordered.push(*t);
            }
        }
        for track in &self.tracks {
            if !mpl_id_set.contains(&track.id) {
                ordered.push(track);
            }
        }
        ordered
    }

    /// Serialize the database to iPod Shuffle (iTunesSD) binary format.
    ///
    /// `is_2g_shuffle`: write the old 24-bit Shuffle 2G format instead of the
    /// newer bdhs/hths/hphs format.  Callers can derive `is_2g_shuffle` from
    /// `DeviceCapabilities::shadow_db_version() == 1` (matching C's
    /// `ITDB_SHADOW_DB_V1`).
    ///
    /// Mirrors `itdb_shuffle_write_file()` from `itdb_itunesdb.c`.
    pub fn serialize_itunessd(&self, is_2g_shuffle: bool) -> crate::Result<Vec<u8>> {
        let ordered = self.itunessd_track_order();
        if is_2g_shuffle {
            Self::serialize_itunessd_2g(&ordered)
        } else {
            self.serialize_itunessd_new(&ordered)
        }
    }

    /// Old 2G Shuffle binary format (24-bit big-endian integers, flat record list).
    fn serialize_itunessd_2g(ordered: &[&Track]) -> crate::Result<Vec<u8>> {
        let mut w = Writer::new();
        let trackcnt = ordered.len() as u32;
        // File header (6 × 3-byte big-endian values = 18 bytes).
        w.put_u24_be(trackcnt);
        w.put_u24_be(0x010600);
        w.put_u24_be(0x12); // header size
        w.put_u24_be(0);
        w.put_u24_be(0);
        w.put_u24_be(0);
        for track in ordered {
            let path_raw = track.ipod_path.as_deref().unwrap_or("");
            let path_str: String = path_raw
                .chars()
                .take(256)
                .map(|c| if c == ':' { '/' } else { c })
                .collect();
            // UTF-16 LE, padded to exactly 261 code units (522 bytes).
            let path_utf16: Vec<u16> = path_str.encode_utf16().take(261).collect();
            let path_len = path_utf16.len();
            let volume_adj = ((track.volume + 255) as u32 * 201) / 511;
            w.put_u24_be(0x00022e);
            w.put_u24_be(0x5aa501);
            // starttime / stoptime stored in 256 ms increments.
            w.put_u24_be(track.start_time_ms / 256);
            w.put_u24_be(0);
            w.put_u24_be(0);
            w.put_u24_be(track.stop_time_ms / 256);
            w.put_u24_be(0);
            w.put_u24_be(0);
            w.put_u24_be(volume_adj);
            w.put_u24_be(itunessd_filetype_code(track.filetype.as_deref()));
            w.put_u24_be(0x200);
            for cu in &path_utf16 {
                w.put_u16_le(*cu);
            }
            // Pad to 261 UTF-16 code units.
            for _ in path_len..261 {
                w.put_u16_le(0);
            }
            // NOTE: skip_when_shuffling is NOT inverted in the 2G format.
            w.put_u8(track.skip_when_shuffling as u8);
            w.put_u8(track.remember_playback_position as u8);
            w.put_u8(0); // padding
        }
        Ok(w.buf)
    }

    /// Newer bdhs/hths/rths/hphs/lphs iTunesSD format.
    fn serialize_itunessd_new(&self, ordered: &[&Track]) -> crate::Result<Vec<u8>> {
        use std::collections::HashMap;

        // Compute per-track album_id and artist_id, mirroring prepare_itdb_for_write.
        let mut album_ids: HashMap<String, u32> = HashMap::new();
        let mut artist_ids: HashMap<String, u32> = HashMap::new();
        let mut next_album_id = 1u32;
        let mut next_artist_id = 1u32;
        let mut track_album: Vec<u32> = Vec::with_capacity(ordered.len());
        let mut track_artist: Vec<u32> = Vec::with_capacity(ordered.len());
        for track in ordered.iter() {
            let aid = track.album.as_deref().map(|a| {
                *album_ids.entry(a.to_owned()).or_insert_with(|| {
                    let id = next_album_id;
                    next_album_id += 1;
                    id
                })
            });
            let rid = track.artist.as_deref().map(|r| {
                *artist_ids.entry(r.to_owned()).or_insert_with(|| {
                    let id = next_artist_id;
                    next_artist_id += 1;
                    id
                })
            });
            track_album.push(aid.unwrap_or(0));
            track_artist.push(rid.unwrap_or(0));
        }

        // Build dbid → ordered-index map for playlist member lookup (dbid ≠ 0 only).
        let dbid_to_idx: HashMap<u64, usize> = ordered
            .iter()
            .enumerate()
            .filter(|(_, t)| t.dbid != 0)
            .map(|(i, t)| (t.dbid, i))
            .collect();
        // Fallback: track id → ordered-index (for tracks with dbid == 0).
        let id_to_idx: HashMap<u32, usize> =
            ordered.iter().enumerate().map(|(i, t)| (t.id, i)).collect();

        let trackcnt = ordered.len() as u32;
        let mut w = Writer::new();

        // ------------------------------------------------------------------ //
        // bdhs header (mirrors write_bdhs)                                    //
        // ------------------------------------------------------------------ //
        // bdhs is always at position 0; absolute file offsets equal bdhs+offset.
        w.put_header(b"bdhs");
        w.put_u32_le(0x02000003); // version
        w.put_u32_le(0); // total size — filled by fix_header at bdhs+8
        w.put_u32_le(trackcnt); // +12
        w.put_u32_le(0); // +16: playlistcnt — filled later by write_hphs
        w.put_zeros(8); // +20..+28: unknown
        w.put_u8(0); // +28: volume limit (off)
        w.put_u8(1); // +29: voiceover (on)
        w.put_u16_le(0); // +30: unknown
        w.put_u32_le(0); // +32: nonstd_track_cnt — filled later by write_hths
        w.put_u32_le(0); // +36: track_hdr_offset — filled later by write_hths
        w.put_u32_le(0); // +40: playlist_hdr_offset — filled later by write_hphs
        w.put_zeros(20); // +44..+64: unknown (5 × u32)
                         // fix_header: write (pos − bdhs_pos) at bdhs_pos+8; bdhs_pos = 0.
        let bdhs_size = w.pos() as u32; // = 64
        w.fill_u32_le_at(8, bdhs_size);

        // ------------------------------------------------------------------ //
        // hths header + rths records (mirrors write_hths + write_rths)        //
        // ------------------------------------------------------------------ //
        let hths_pos = w.pos();
        w.fill_u32_le_at(36, hths_pos as u32); // bdhs[36] = track_hdr_offset

        w.put_header(b"hths");
        w.put_u32_le(0); // size — filled by fix_short_header at hths_pos+4
        w.put_u32_le(trackcnt);
        w.put_zeros(8); // unknown (2 × u32)
        let track_offsets_pos = w.pos();
        w.put_zeros(trackcnt as usize * 4); // reserved: one u32 offset per track
                                            // fix_short_header for hths.
        let hths_size = (w.pos() - hths_pos) as u32;
        w.fill_u32_le_at(hths_pos + 4, hths_size);

        let mut nonstd_track_cnt = 0u32;
        for (i, track) in ordered.iter().enumerate() {
            let track_pos = w.pos();
            w.fill_u32_le_at(track_offsets_pos + i * 4, track_pos as u32);

            // -- rths record --
            let rths_pos = w.pos();
            let path_raw = track.ipod_path.as_deref().unwrap_or("");
            let path_conv: Vec<u8> = path_raw
                .as_bytes()
                .iter()
                .take(256)
                .map(|&b| if b == b':' { b'/' } else { b })
                .collect();
            let path_len = path_conv.len();

            w.put_header(b"rths");
            w.put_u32_le(0); // size — filled by fix_short_header at rths_pos+4
            w.put_u32_le(track.start_time_ms);
            w.put_u32_le(track.stop_time_ms);
            w.put_i32_le(track.volume);
            w.put_u32_le(itunessd_filetype_code(track.filetype.as_deref()));
            w.put_bytes(&path_conv);
            w.put_zeros(256 - path_len); // pad path field to 256 bytes
            w.put_u32_le(track.bookmark_time_ms);
            // skip_when_shuffling is inverted: 1 = skip (opposite of iTunesDB sense).
            w.put_u8(!track.skip_when_shuffling as u8);
            w.put_u8(track.remember_playback_position as u8);
            w.put_u8(0); // gapless album
            w.put_u8(0); // unknown
            w.put_u32_le(track.pregap);
            w.put_u32_le(track.postgap);
            w.put_u32_le(track.samplecount as u32);
            w.put_u32_le(0); // unknown
            w.put_u32_le(track.gapless_data);
            w.put_u32_le(0); // unknown
            w.put_u32_le(track_album[i]);
            w.put_u16_le(track.track_number as u16);
            w.put_u16_le(track.disc_number as u16);
            w.put_zeros(8); // unknown (2 × u32)
            w.put_u64_le(track.dbid);
            w.put_u32_le(track_artist[i]);
            w.put_zeros(32); // unknown (8 × u32)
                             // fix_short_header for rths.
            let rths_size = (w.pos() - rths_pos) as u32;
            w.fill_u32_le_at(rths_pos + 4, rths_size);

            if (track.media_type & MEDIA_TYPE_AUDIOBOOK) != 0
                || (track.media_type & MEDIA_TYPE_PODCAST) != 0
            {
                nonstd_track_cnt += 1;
            }
        }
        // bdhs[32] = count of non-podcast / non-audiobook tracks.
        w.fill_u32_le_at(32, trackcnt - nonstd_track_cnt);

        // ------------------------------------------------------------------ //
        // hphs header + lphs records (mirrors write_hphs + write_lphs)        //
        // ------------------------------------------------------------------ //
        let hphs_pos = w.pos();
        w.fill_u32_le_at(40, hphs_pos as u32); // bdhs[40] = playlist_hdr_offset

        // Collect non-empty playlists and compute type counts.
        let nonempty: Vec<&Playlist> = self
            .playlists
            .iter()
            .filter(|p| !p.track_ids.is_empty())
            .collect();
        let playlistcnt = nonempty.len() as u16;
        let podcastscnt = nonempty.iter().filter(|p| p.is_podcast).count() as u16;
        let mastercnt = nonempty.iter().filter(|p| p.is_master).count() as u16;
        let audiobookscnt = nonempty
            .iter()
            .filter(|p| self.playlist_is_audiobooks(p))
            .count() as u16;

        w.fill_u32_le_at(16, playlistcnt as u32); // bdhs[16] = playlistcnt

        w.put_header(b"hphs");
        w.put_u32_le(0); // size — filled by fix_short_header at hphs_pos+4
        w.put_u16_le(playlistcnt);
        w.put_u16_le(0); // unknown
        w.put_u16_le(playlistcnt - podcastscnt);
        w.put_u16_le(mastercnt);
        w.put_u16_le(playlistcnt - audiobookscnt);
        w.put_u16_le(0); // unknown
        let pl_offsets_pos = w.pos();
        w.put_zeros(playlistcnt as usize * 4); // reserved: one u32 offset per playlist
                                               // fix_short_header for hphs.
        let hphs_size = (w.pos() - hphs_pos) as u32;
        w.fill_u32_le_at(hphs_pos + 4, hphs_size);

        for (pl_idx, pl) in nonempty.iter().enumerate() {
            let pl_pos = w.pos();
            w.fill_u32_le_at(pl_offsets_pos + pl_idx * 4, pl_pos as u32);

            // -- lphs record --
            let lphs_pos = w.pos();
            let stype: u32 = if pl.is_master {
                1
            } else if pl.is_podcast {
                3
            } else if self.playlist_is_audiobooks(pl) {
                4
            } else {
                2
            };

            // Pre-resolve track indices for this playlist.
            let resolved: Vec<(usize, u32)> = pl
                .track_ids
                .iter()
                .filter_map(|tid| {
                    let track = self.track_by_id(*tid)?;
                    let idx = if track.dbid != 0 {
                        dbid_to_idx.get(&track.dbid).copied()?
                    } else {
                        *id_to_idx.get(&track.id)?
                    };
                    Some((idx, track.media_type))
                })
                .collect();
            let member_count = resolved.len() as u32;
            let nonstd_member_cnt: u32 = resolved
                .iter()
                .filter(|(_, mt)| {
                    (*mt & MEDIA_TYPE_AUDIOBOOK) != 0 || (*mt & MEDIA_TYPE_PODCAST) != 0
                })
                .count() as u32;

            w.put_header(b"lphs");
            w.put_u32_le(0); // size — filled by fix_short_header at lphs_pos+4
            w.put_u32_le(member_count);
            w.put_u32_le(0); // non-std count — filled later at lphs_pos+12
            if stype == 1 {
                w.put_zeros(8); // master playlist: voiceover ID = 0
            } else {
                w.put_u64_le(pl.id);
            }
            w.put_u32_le(stype);
            w.put_zeros(16); // unknown (4 × u32)
            for (idx, _) in &resolved {
                w.put_u32_le(*idx as u32);
            }
            // fix non-std count at lphs+12.
            w.fill_u32_le_at(lphs_pos + 12, member_count - nonstd_member_cnt);
            // fix_short_header for lphs.
            let lphs_size = (w.pos() - lphs_pos) as u32;
            w.fill_u32_le_at(lphs_pos + 4, lphs_size);
        }

        Ok(w.buf)
    }

    /// Write the iTunesSD file atomically to `path`.
    ///
    /// Mirrors the file-write step of `itdb_shuffle_write_file()`.
    pub fn write_itunessd_file(&self, path: &Path, is_2g_shuffle: bool) -> crate::Result<()> {
        let data = self.serialize_itunessd(is_2g_shuffle)?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, &data)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Write the iTunesSD to the mountpoint stored in `self.mountpoint`.
    ///
    /// Mirrors `itdb_shuffle_write()` from `itdb_itunesdb.c`: resolves the
    /// iTunes control directory, writes `iTunesSD` atomically, then calls
    /// [`Self::rename_post_write_files`].
    /// Retained recovery backups from an incomplete device write block new writes.
    ///
    /// Requires `self.mountpoint` to be set; returns an error otherwise.
    pub fn write_shuffle_to_mountpoint(&self, is_2g_shuffle: bool) -> crate::Result<()> {
        let mountpoint = self.mountpoint.as_deref().ok_or_else(|| {
            itunes_err("write_shuffle_to_mountpoint requires a mountpoint to be set")
        })?;
        let itunes_dir = get_itunes_dir(mountpoint).ok_or_else(|| {
            crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "iTunes control directory not found under '{}'",
                    mountpoint.display()
                ),
            ))
        })?;
        crate::sqlite::reject_pending_device_recovery(&itunes_dir)?;
        self.write_itunessd_file(&itunes_dir.join("iTunesSD"), is_2g_shuffle)?;
        Self::rename_post_write_files(mountpoint)
    }

    /// Choose a destination filename for copying a media file to an iPod mount.
    ///
    /// Mirrors `itdb_cp_get_dest_filename()` from `itdb_itunesdb.c`.  When
    /// `track` already has an `ipod_path` that resolves to an existing file,
    /// that path is reused.  Otherwise a fresh `libgpodNNNNNN.ext` filename is
    /// selected below a random `Music/Fnn` directory, using the source file's
    /// suffix lowercased in ASCII.
    pub fn cp_get_dest_filename(
        track: Option<&Track>,
        mountpoint: impl AsRef<Path>,
        filename: impl AsRef<Path>,
    ) -> crate::Result<PathBuf> {
        let mountpoint = mountpoint.as_ref();
        if let Some(existing) = track.and_then(|t| t.filename_on_ipod(mountpoint)) {
            return Ok(existing);
        }

        let music_dir = get_music_dir(mountpoint).ok_or_else(|| {
            itunes_err(format!(
                "No Music directory found below '{}'",
                mountpoint.display()
            ))
        })?;
        let musicdirs_number = musicdirs_number_by_mountpoint(mountpoint);
        if musicdirs_number == 0 {
            return Err(itunes_err(format!(
                "No 'F..' directories found in '{}'",
                music_dir.display()
            )));
        }

        let dir_num = random_below(musicdirs_number as u32) as usize;
        let dir_name = format!("F{dir_num:02}");
        let parent = resolve_path(&music_dir, [&dir_name]).ok_or_else(|| {
            itunes_err(format!(
                "Path not found: '{}'",
                music_dir.join(&dir_name).display()
            ))
        })?;

        let source = filename.as_ref().to_string_lossy();
        let suffix = source
            .rfind('.')
            .map(|pos| ascii_lowercase(&source[pos..]))
            .unwrap_or_default();
        let start = random_below(900_000);

        for attempt in 0..=999_999u32 {
            let candidate = format!("libgpod{:06}{suffix}", start.wrapping_add(attempt));
            if resolve_path(&parent, [&candidate]).is_none() {
                return Ok(parent.join(candidate));
            }
        }

        Err(itunes_err(format!(
            "No unused libgpod destination filename found in '{}'",
            parent.display()
        )))
    }

    /// Copy a media file to the iPod and mark the track as transferred.
    ///
    /// Mirrors `itdb_cp_track_to_ipod()` from `itdb_itunesdb.c`.  The track
    /// must already be registered in this database.  If `track.transferred` is
    /// already `true`, this is a no-op (mirrors the early-return in the C code).
    ///
    /// Requires `self.mountpoint` to be set.  On success the track entry inside
    /// this database is mutated: `transferred`, `size`, `filetype_marker`, and
    /// `ipod_path` are updated by [`Track::finalize_copy`].
    pub fn cp_track_to_ipod(
        &mut self,
        track_id: u32,
        filename: impl AsRef<Path>,
    ) -> crate::Result<()> {
        let filename = filename.as_ref();
        let mountpoint = self
            .mountpoint
            .as_deref()
            .ok_or_else(|| {
                itunes_err("ItunesDb::cp_track_to_ipod requires a mountpoint to be set")
            })?
            .to_owned();

        if self.track_by_id(track_id).is_some_and(|t| t.transferred) {
            return Ok(());
        }

        let track = self
            .track_by_id(track_id)
            .ok_or_else(|| itunes_err(format!("Track ID {track_id} not found")))?;
        let dest = Self::cp_get_dest_filename(Some(track), &mountpoint, filename)?;
        cp_file(filename, &dest)?;

        let track = self.tracks.iter_mut().find(|t| t.id == track_id).unwrap();
        track.finalize_copy(&mountpoint, &dest)
    }

    /// Copy a local media file to the device via a [`crate::device_fs::DeviceFs`]
    /// and mark the track as transferred.
    ///
    /// This is the `DeviceFs` analogue of [`Self::cp_track_to_ipod`] for
    /// iPhone/AFC targets. The source `filename` is a local host path (e.g.
    /// a transcoded file); bytes are pushed to the device through
    /// [`cp_file_fs`]. `mountpoint` is the device root (e.g. `""` or `/` for
    /// AFC). The track's `ipod_path` is stored in colon-separated iPod form
    /// relative to the device root.
    pub fn cp_track_to_ipod_fs(
        &mut self,
        fs: &dyn crate::device_fs::DeviceFs,
        mountpoint: &str,
        track_id: u32,
        filename: impl AsRef<Path>,
    ) -> crate::Result<()> {
        let filename = filename.as_ref();

        if self.track_by_id(track_id).is_some_and(|t| t.transferred) {
            return Ok(());
        }

        let track = self
            .track_by_id(track_id)
            .ok_or_else(|| itunes_err(format!("Track ID {track_id} not found")))?;
        let source_name = filename.to_string_lossy().into_owned();
        let dest = cp_get_dest_filename_fs(fs, Some(track), mountpoint, &source_name)?;
        cp_file_fs(filename, fs, &dest)?;

        // Finalize: compute the colon-separated ipod_path relative to the
        // device root, set transferred/size/filetype_marker.
        let track = self.tracks.iter_mut().find(|t| t.id == track_id).unwrap();
        let metadata = fs.metadata(&dest).map_err(crate::Error::from)?;
        track.transferred = true;
        track.size = metadata.size.min(u64::from(u32::MAX)) as u32;
        track.filetype_marker = filetype_marker_from_path(Path::new(&dest));
        let relative = dest
            .strip_prefix(mountpoint)
            .unwrap_or(&dest);
        let relative = if relative.starts_with('/') {
            relative.to_string()
        } else {
            format!("/{relative}")
        };
        track.ipod_path = Some(crate::paths::filename_fs_to_ipod(&relative));
        Ok(())
    }

    /// Return the first track whose `id` matches, or `None`.
    ///
    /// Mirrors `itdb_track_by_id` in `itdb_track.c`.  O(n) linear scan;
    /// use [`ItunesDb::track_id_map`] when many lookups are needed.
    pub fn track_by_id(&self, id: u32) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    /// Build a `BTreeMap` from track ID → `&Track` for O(log n) lookups.
    ///
    /// Mirrors `itdb_track_id_tree_create` / `itdb_track_id_tree_by_id` in
    /// `itdb_track.c`.  The caller owns the map; it borrows from `self`.
    pub fn track_id_map(&self) -> std::collections::BTreeMap<u32, &Track> {
        self.tracks.iter().map(|t| (t.id, t)).collect()
    }

    /// Return the tracks belonging to `playlist` sorted by `order`.
    ///
    /// Track IDs that do not resolve to a track in `self.tracks` are silently
    /// skipped, matching the behaviour when libgpod encounters a dangling
    /// playlist-member reference.
    ///
    /// Mirrors the sort comparators (`compTitle`, `compAlbum`, …) and
    /// `itdb_spl_update` ordering logic from `itdb_playlist.c`.
    pub fn sorted_playlist_tracks<'a>(
        &'a self,
        playlist: &Playlist,
        order: SortOrder,
    ) -> Vec<&'a Track> {
        let id_map = self.track_id_map();
        let mut tracks: Vec<&Track> = playlist
            .track_ids
            .iter()
            .filter_map(|id| id_map.get(id).copied())
            .collect();
        tracks.sort_by(|a, b| order.compare(a, b));
        tracks
    }

    /// Add `track` to the database at `pos` (or at the end when `pos` is
    /// `None`), applying default field values first.
    ///
    /// Mirrors `itdb_track_add()` in `itdb_track.c`.
    ///
    /// `device_supports_video` should be `true` for iPod Video / Classic
    /// (mirrors `itdb_device_supports_video()`).
    pub fn add_track(&mut self, mut track: Track, pos: Option<usize>, device_supports_video: bool) {
        let existing_dbids: std::collections::HashSet<u64> =
            self.tracks.iter().map(|t| t.dbid).collect();
        track.apply_defaults(device_supports_video, &existing_dbids);
        // Assign a unique non-zero id when the caller left it at zero.
        // This mirrors the 1-based sequential IDs assigned at write time, but
        // gives callers a stable in-memory key for playlist membership before
        // serialization. The serialize path will reassign IDs sequentially, so
        // this value is only meaningful until the DB is written.
        if track.id == 0 {
            let max_id = self.tracks.iter().map(|t| t.id).max().unwrap_or(0);
            track.id = max_id.saturating_add(1).max(1);
        }
        match pos {
            Some(i) => self.tracks.insert(i.min(self.tracks.len()), track),
            None => self.tracks.push(track),
        }
    }

    /// Remove the track with the given `id` from the database and return it.
    /// Returns `None` if no such track exists.
    ///
    /// Mirrors `itdb_track_remove()` in `itdb_track.c`.  Does not remove the
    /// track from any playlist — call `Playlist::remove_track` separately.
    pub fn remove_track(&mut self, id: u32) -> Option<Track> {
        let pos = self.tracks.iter().position(|t| t.id == id)?;
        Some(self.tracks.remove(pos))
    }

    /// Remove the track with the given `id` from the database and return it,
    /// intentionally leaving playlist `track_ids` entries pointing at the now-
    /// absent ID.
    ///
    /// Mirrors `itdb_track_unlink()` in `itdb_track.c`, which removes the track
    /// from `itdb->tracks` but does *not* remove it from any playlist, and sets
    /// `track->itdb = NULL`.  The Rust equivalent returns the `Track` (which no
    /// longer has a parent database) and leaves all playlist membership intact.
    ///
    /// The caller is responsible for cleaning up dangling playlist references
    /// if they are unwanted.  Returns `None` if no track with that ID exists.
    pub fn unlink_track(&mut self, id: u32) -> Option<Track> {
        let pos = self.tracks.iter().position(|t| t.id == id)?;
        Some(self.tracks.remove(pos))
    }

    fn prepare_playlist_for_insert(playlists: &[Playlist], playlist: &mut Playlist) {
        if playlist.id == 0 {
            let existing_ids: std::collections::HashSet<u64> =
                playlists.iter().map(|p| p.id).collect();
            playlist.id = unique_id(&existing_ids);
        }
        if playlist.sort_order == 0 {
            playlist.sort_order = PLAYLIST_SORT_MANUAL;
        }
        if playlist.timestamp == 0 {
            playlist.timestamp = unix_now();
        }
    }

    fn insert_playlist(playlists: &mut Vec<Playlist>, mut playlist: Playlist, pos: Option<usize>) {
        Self::prepare_playlist_for_insert(playlists, &mut playlist);
        match pos {
            Some(i) => playlists.insert(i.min(playlists.len()), playlist),
            None => playlists.push(playlist),
        }
    }

    /// Add `playlist` to the normal playlist list at `pos`, or append when
    /// `pos` is `None`.
    ///
    /// Mirrors `itdb_playlist_add()` in `itdb_playlist.c`: a unique playlist ID
    /// is generated when the incoming ID is zero, and missing sort/timestamp
    /// fields are defaulted.
    pub fn add_playlist(&mut self, playlist: Playlist, pos: Option<usize>) {
        Self::insert_playlist(&mut self.playlists, playlist, pos);
    }

    /// Add `playlist` to the private `mhsd` type-5 playlist list.
    ///
    /// Mirrors `itdb_playlist_add_mhsd5_playlist()` in `itdb_playlist.c`.
    pub fn add_mhsd5_playlist(&mut self, playlist: Playlist, pos: Option<usize>) {
        Self::insert_playlist(&mut self.mhsd5_playlists, playlist, pos);
    }

    /// Move the normal playlist with `id` to `pos`, or append when `pos` is
    /// `None`. Returns `false` when no playlist has that ID.
    ///
    /// Mirrors `itdb_playlist_move()` in `itdb_playlist.c`.
    pub fn move_playlist(&mut self, id: u64, pos: Option<usize>) -> bool {
        let Some(old_pos) = self.playlists.iter().position(|p| p.id == id) else {
            return false;
        };
        let playlist = self.playlists.remove(old_pos);
        match pos {
            Some(i) => self.playlists.insert(i.min(self.playlists.len()), playlist),
            None => self.playlists.push(playlist),
        }
        true
    }

    /// Remove and return the normal playlist with `id`.
    ///
    /// Mirrors `itdb_playlist_remove()` in `itdb_playlist.c`. Rust returns the
    /// removed playlist instead of freeing it.
    pub fn remove_playlist(&mut self, id: u64) -> Option<Playlist> {
        let pos = self.playlists.iter().position(|p| p.id == id)?;
        Some(self.playlists.remove(pos))
    }

    /// Return the first playlist whose `id` matches, or `None`.
    ///
    /// Mirrors `itdb_playlist_by_id()` in `itdb_playlist.c`.
    pub fn playlist_by_id(&self, id: u64) -> Option<&Playlist> {
        self.playlists.iter().find(|p| p.id == id)
    }

    pub(crate) fn playlist_by_id_mut(&mut self, id: u64) -> Option<&mut Playlist> {
        self.playlists.iter_mut().find(|p| p.id == id)
    }

    /// Return the playlist at `idx`, or `None` if it is out of bounds.
    ///
    /// Mirrors `itdb_playlist_by_nr()` in `itdb_playlist.c`.
    pub fn playlist_by_index(&self, idx: usize) -> Option<&Playlist> {
        self.playlists.get(idx)
    }

    /// Return the `mhsd` type-5 playlist at `idx`, or `None` if out of bounds.
    pub fn mhsd5_playlist_by_index(&self, idx: usize) -> Option<&Playlist> {
        self.mhsd5_playlists.get(idx)
    }

    /// Return the first playlist whose name exactly matches `name`.
    ///
    /// Mirrors `itdb_playlist_by_name()` in `itdb_playlist.c`.
    pub fn playlist_by_name(&self, name: &str) -> Option<&Playlist> {
        self.playlists.iter().find(|p| p.name == name)
    }

    /// Return `true` when the normal playlist with `id` is present.
    ///
    /// Mirrors `itdb_playlist_exists()` in `itdb_playlist.c`, using playlist ID
    /// as Rust's stable identity.
    pub fn playlist_exists(&self, id: u64) -> bool {
        self.playlists.iter().any(|p| p.id == id)
    }

    /// Return the master playlist if the first playlist is marked as master.
    ///
    /// Mirrors `itdb_playlist_mpl()` in `itdb_playlist.c`, including the
    /// libgpod invariant that the master playlist lives at index 0.
    pub fn master_playlist(&self) -> Option<&Playlist> {
        self.playlists.first().filter(|p| p.is_master)
    }

    /// Return the first Podcasts playlist, if present.
    ///
    /// Mirrors `itdb_playlist_podcasts()` in `itdb_playlist.c`.
    pub fn podcasts_playlist(&self) -> Option<&Playlist> {
        self.playlists.iter().find(|p| p.is_podcast)
    }

    /// The Audiobooks special playlist: the first non-podcast playlist whose
    /// members are all audiobook tracks, if any. Complements
    /// [`Self::playlist_is_audiobooks`].
    pub fn audiobooks_playlist(&self) -> Option<&Playlist> {
        self.playlists
            .iter()
            .find(|p| !p.is_podcast && self.playlist_is_audiobooks(p))
    }

    /// Add a podcast episode to the database and the Podcasts playlist,
    /// creating the playlist when missing. The track is tagged with
    /// [`MEDIA_TYPE_PODCAST`] and its `id` is returned.
    ///
    /// Mirrors the episode-add half of libgpod's podcast sync path
    /// (`itdb_playlist_podcasts()` + `itdb_playlist_add_track()`).
    pub fn add_podcast_episode(&mut self, mut track: Track, device_supports_video: bool) -> u32 {
        track.media_type |= MEDIA_TYPE_PODCAST;
        self.add_track(track, None, device_supports_video);
        let id = self.tracks.last().expect("track was just added").id;
        if self.podcasts_playlist().is_none() {
            let mut playlist = Playlist::new("Podcasts", false);
            playlist.is_podcast = true;
            self.add_playlist(playlist, None);
        }
        if let Some(playlist) = self.playlists.iter_mut().find(|p| p.is_podcast) {
            if !playlist.track_ids.contains(&id) {
                playlist.add_track(id, None);
            }
        }
        id
    }

    /// Add an audiobook episode to the database and the Audiobooks playlist,
    /// creating the playlist when missing. The track is tagged with
    /// [`MEDIA_TYPE_AUDIOBOOK`] and its `id` is returned.
    pub fn add_audiobook_episode(&mut self, mut track: Track, device_supports_video: bool) -> u32 {
        track.media_type |= MEDIA_TYPE_AUDIOBOOK;
        self.add_track(track, None, device_supports_video);
        let id = self.tracks.last().expect("track was just added").id;
        // `playlist_is_audiobooks` is false for an empty playlist, so also
        // match a previously created but still empty "Audiobooks" playlist.
        let index = self.playlists.iter().position(|p| {
            !p.is_podcast && (p.name == "Audiobooks" || self.playlist_is_audiobooks(p))
        });
        let index = match index {
            Some(index) => index,
            None => {
                self.add_playlist(Playlist::new("Audiobooks", false), None);
                self.playlists.len() - 1
            }
        };
        let playlist = &mut self.playlists[index];
        if !playlist.track_ids.contains(&id) {
            playlist.add_track(id, None);
        }
        id
    }

    /// Return `true` when `track_id` is present in `playlist`.
    ///
    /// Passing `None` uses the master playlist, matching
    /// `itdb_playlist_contains_track()` when its playlist argument is `NULL`.
    pub fn playlist_contains_track(&self, playlist: Option<&Playlist>, track_id: u32) -> bool {
        let playlist = match playlist {
            Some(p) => p,
            None => match self.master_playlist() {
                Some(p) => p,
                None => return false,
            },
        };
        playlist.contains_track(track_id)
    }

    /// Count non-master playlists containing `track_id`.
    ///
    /// Mirrors `itdb_playlist_contain_track_number()` in `itdb_playlist.c`,
    /// which intentionally skips playlist index 0.
    pub fn track_playlist_count(&self, track_id: u32) -> usize {
        self.playlists
            .iter()
            .skip(1)
            .filter(|p| p.contains_track(track_id))
            .count()
    }

    /// Return `true` if every track in `playlist` is an audiobook.
    ///
    /// Mirrors `itdb_playlist_is_audiobooks()` in `itdb_playlist.c`.  Empty
    /// playlists return `false`; dangling track IDs also return `false` because
    /// the C implementation only works with live track pointers.
    pub fn playlist_is_audiobooks(&self, playlist: &Playlist) -> bool {
        if playlist.track_ids.is_empty() {
            return false;
        }
        playlist.track_ids.iter().all(|id| {
            self.track_by_id(*id)
                .is_some_and(|track| track.media_type & MEDIA_TYPE_AUDIOBOOK != 0)
        })
    }

    /// Return the tracks that match the smart playlist `spl`, with limits
    /// applied when `spl.spl_pref.check_limits` is set.
    ///
    /// Rules are evaluated with [`SplRule::eval`].  The sort and limit logic
    /// mirrors `itdb_spl_update()` in `itdb_playlist.c`.
    ///
    /// Returns an empty `Vec` when `spl.is_spl` is `false` or when the smart
    /// playlist has no `spl_pref`.  Tracks that are unchecked
    /// (`checked == false`) are excluded when `match_checked_only` is set.
    pub fn spl_update<'a>(&'a self, spl: &Playlist) -> Vec<&'a Track> {
        if !spl.is_spl {
            return vec![];
        }
        let pref = match &spl.spl_pref {
            Some(p) => p,
            None => return vec![],
        };

        // Phase 1: collect matching tracks.
        let mut sel: Vec<&Track> = self
            .tracks
            .iter()
            .filter(|t| {
                if pref.match_checked_only && !t.checked {
                    return false;
                }
                if !pref.check_rules {
                    return true;
                }
                let rules = match &spl.spl_rules {
                    Some(r) => r,
                    None => return true,
                };
                if rules.rules.is_empty() {
                    return true;
                }
                match rules.match_operator {
                    SplMatch::And => rules.rules.iter().all(|r| r.eval(t, &self.playlists)),
                    SplMatch::Or => rules.rules.iter().any(|r| r.eval(t, &self.playlists)),
                }
            })
            .collect();

        if sel.is_empty() {
            return sel;
        }

        // Phase 2: apply limits.
        if !pref.check_limits {
            return sel;
        }

        // Sort according to limitsort.
        match pref.limit_sort {
            LimitSort::Random => {
                // Fisher-Yates with a simple LCG so we don't pull in rand.
                let n = sel.len();
                let mut state: u64 = 0x123456789abcdef1;
                for i in (1..n).rev() {
                    state = state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    let j = (state >> 33) as usize % (i + 1);
                    sel.swap(i, j);
                }
            }
            LimitSort::SongName => sel.sort_by(|a, b| {
                a.title
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.title.as_deref().unwrap_or(""))
            }),
            LimitSort::Album => sel.sort_by(|a, b| {
                a.album
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.album.as_deref().unwrap_or(""))
            }),
            LimitSort::Artist => sel.sort_by(|a, b| {
                a.artist
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.artist.as_deref().unwrap_or(""))
            }),
            LimitSort::Genre => sel.sort_by(|a, b| {
                a.genre
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.genre.as_deref().unwrap_or(""))
            }),
            LimitSort::MostRecentlyAdded => sel.sort_by_key(|t| Reverse(t.time_added)),
            LimitSort::LeastRecentlyAdded => sel.sort_by_key(|t| t.time_added),
            LimitSort::MostOftenPlayed => sel.sort_by_key(|t| Reverse(t.play_count)),
            LimitSort::LeastOftenPlayed => sel.sort_by_key(|t| t.play_count),
            LimitSort::MostRecentlyPlayed => sel.sort_by_key(|t| Reverse(t.time_played)),
            LimitSort::LeastRecentlyPlayed => sel.sort_by_key(|t| t.time_played),
            LimitSort::HighestRating => sel.sort_by_key(|t| Reverse(t.rating)),
            LimitSort::LowestRating => sel.sort_by_key(|t| t.rating),
            LimitSort::Unknown(_) => {}
        }

        // Take tracks until the running total reaches limit_value.
        let limit = pref.limit_value as f64;
        let mut running = 0.0f64;
        let mut result = Vec::new();
        for t in &sel {
            let val = match pref.limit_type {
                LimitType::Minutes => t.duration_ms as f64 / (60.0 * 1000.0),
                LimitType::Hours => t.duration_ms as f64 / (60.0 * 60.0 * 1000.0),
                LimitType::Mb => t.size as f64 / (1024.0 * 1024.0),
                LimitType::Gb => t.size as f64 / (1024.0 * 1024.0 * 1024.0),
                LimitType::Songs | LimitType::Unknown(_) => 1.0,
            };
            if running + val <= limit {
                running += val;
                result.push(*t);
            }
        }
        result
    }

    /// Re-evaluate every smart playlist in this database and return a map from
    /// playlist `id` to the matching track list.
    ///
    /// Mirrors `itdb_spl_update_all()` in `itdb_playlist.c`.
    pub fn spl_update_all(&self) -> std::collections::HashMap<u64, Vec<&Track>> {
        self.playlists
            .iter()
            .filter(|p| p.is_spl)
            .map(|p| (p.id, self.spl_update(p)))
            .collect()
    }

    /// Re-evaluate every smart playlist and update each playlist's `track_ids`
    /// in-place with the matching track IDs.  Returns the number of smart
    /// playlists updated.
    ///
    /// Mirrors the mutation semantics of `itdb_spl_update_all()` in
    /// `itdb_playlist.c`, which calls `itdb_spl_update()` (a mutating void
    /// function) on each smart playlist.
    pub fn spl_update_all_inplace(&mut self) -> usize {
        let ids: Vec<u64> = self
            .playlists
            .iter()
            .filter(|p| p.is_spl)
            .map(|p| p.id)
            .collect();
        let count = ids.len();
        for id in ids {
            let new_ids: Vec<u32> = {
                let pl = match self.playlists.iter().find(|p| p.id == id) {
                    Some(p) => p,
                    None => continue,
                };
                self.spl_update(pl).iter().map(|t| t.id).collect()
            };
            if let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) {
                pl.track_ids = new_ids;
            }
        }
        count
    }

    /// Re-evaluate the smart playlists that have `live_update` set and return a
    /// map from playlist `id` to the matching track list.
    ///
    /// Mirrors `itdb_spl_update_live()` in `itdb_playlist.c`.
    pub fn spl_update_live(&self) -> std::collections::HashMap<u64, Vec<&Track>> {
        self.playlists
            .iter()
            .filter(|p| p.is_spl && p.spl_pref.as_ref().is_some_and(|pref| pref.live_update))
            .map(|p| (p.id, self.spl_update(p)))
            .collect()
    }

    /// Re-evaluate the smart playlists that have `live_update` set and update
    /// each playlist's `track_ids` in-place.  Returns the number of playlists
    /// updated.
    ///
    /// Mirrors the mutation semantics of `itdb_spl_update_live()` in
    /// `itdb_playlist.c`.
    pub fn spl_update_live_inplace(&mut self) -> usize {
        let ids: Vec<u64> = self
            .playlists
            .iter()
            .filter(|p| p.is_spl && p.spl_pref.as_ref().is_some_and(|pref| pref.live_update))
            .map(|p| p.id)
            .collect();
        let count = ids.len();
        for id in ids {
            let new_ids: Vec<u32> = {
                let pl = match self.playlists.iter().find(|p| p.id == id) {
                    Some(p) => p,
                    None => continue,
                };
                self.spl_update(pl).iter().map(|t| t.id).collect()
            };
            if let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) {
                pl.track_ids = new_ids;
            }
        }
        count
    }

    /// Parse an On-The-Go `OTGPlaylistInfo*` file and append it as a normal
    /// playlist.
    ///
    /// Mirrors `process_OTG_file()` in `itdb_itunesdb.c`.  OTG entries refer
    /// to tracks by zero-based position in `self.tracks`; dangling indexes are
    /// rejected.  Empty OTG files return `Ok(false)` and do not add a playlist.
    /// `None` for `name` uses libgpod's fallback name, `"OTG Playlist"`.
    pub fn add_otg_playlist(&mut self, data: &[u8], name: Option<&str>) -> Result<bool> {
        let track_ids = parse_otg_track_ids(data, &self.tracks)?;
        if track_ids.is_empty() {
            return Ok(false);
        }

        let existing_ids: std::collections::HashSet<u64> =
            self.playlists.iter().map(|p| p.id).collect();
        let playlist = Playlist {
            id: unique_id(&existing_ids),
            name: name.unwrap_or("OTG Playlist").to_owned(),
            is_master: false,
            is_podcast: false,
            sort_order: 1,
            timestamp: unix_now(),
            track_ids,
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        };
        self.playlists.push(playlist);
        Ok(true)
    }

    fn import_otg_from_dir(&mut self, dir: &Path) -> OtgImportStatus {
        let mut status = OtgImportStatus::default();
        let mut index = 1usize;
        let mut filename = "OTGPlaylistInfo".to_owned();
        while let Some(path) = crate::paths::resolve_path(dir, [&filename]) {
            let result = std::fs::read(&path)
                .map_err(crate::Error::from)
                .and_then(|bytes| {
                    self.add_otg_playlist(&bytes, Some(&format!("OTG Playlist {index}")))
                });
            match result {
                Ok(added) => {
                    status.files_read += 1;
                    status.playlists_added += usize::from(added);
                }
                Err(error) => {
                    status.failure = Some(OtgImportFailure { path, error });
                    break;
                }
            }
            filename = format!("OTGPlaylistInfo_{index}");
            index += 1;
        }
        status
    }

    /// Set the host-filesystem mountpoint of this database.
    ///
    /// A supplied mountpoint reloads its SysInfo, including on reassignment
    /// of the same path. Clearing the mountpoint retains the current SysInfo,
    /// matching `itdb_device_set_mountpoint()`.
    pub fn set_mountpoint(&mut self, mp: Option<PathBuf>) {
        self.clear_artwork_cache();
        if let Some(path) = mp.as_deref() {
            self.sysinfo = crate::device::FlatSysInfo::read(path);
        }
        self.mountpoint = mp;
    }

    /// Return a reference to the current mountpoint, or `None`.
    ///
    /// Mirrors `itdb_get_mountpoint()` in `itdb_itunesdb.c`.
    pub fn get_mountpoint(&self) -> Option<&Path> {
        self.mountpoint.as_deref()
    }

    /// Return the number of `Fnn` music directories under the iPod's
    /// `iPod_Control/Music` directory.
    ///
    /// Returns `0` when no mountpoint is set.  Mirrors `itdb_musicdirs_number()`
    /// in libgpod; unlike the C implementation this Rust version does not cache
    /// the result (it re-scans on each call), keeping the struct `Clone`-safe.
    pub fn musicdirs_number(&self) -> usize {
        self.mountpoint
            .as_ref()
            .map(musicdirs_number_by_mountpoint)
            .unwrap_or(0)
    }

    /// Return a deep clone of this database.
    ///
    /// Mirrors `itdb_duplicate()` in `itdb_itunesdb.c`.  The C implementation
    /// is a stub (returns `NULL` with "FIXME: not yet implemented"); this Rust
    /// version provides a real deep clone via [`Clone`].
    pub fn duplicate(&self) -> Self {
        self.clone()
    }

    #[cfg(feature = "iphone")]
    fn sync_extended_sysinfo(&self) -> Option<crate::sysinfo::SysInfoProperties> {
        let directory = crate::paths::get_device_dir(self.mountpoint.as_deref()?)?;
        let path = crate::resolve_path(&directory, ["SysInfoExtended"])?;
        crate::sysinfo::SysInfoProperties::from_file(path).ok()
    }

    /// Mirrors the extended-family-ID priority in `itdb_device_is_iphone_family`.
    #[cfg(feature = "iphone")]
    fn device_is_iphone_family(&self) -> bool {
        if let Some(extended) = self.sync_extended_sysinfo() {
            return crate::device::DeviceCapabilities::with_sysinfo(
                crate::device::IpodGeneration::Unknown,
                &extended,
            )
            .is_iphone_family();
        }
        let model = self.sysinfo.as_ref().and_then(|s| s.get("ModelNumStr"));
        let info = crate::ipod_info::resolve_ipod_info(None, model);
        crate::device::DeviceCapabilities::new(info.generation).is_iphone_family()
    }

    #[cfg(feature = "iphone")]
    fn sync_uuid(&self) -> Option<String> {
        self.sync_extended_sysinfo()
            .and_then(|extended| extended.firewire_id().map(str::to_owned))
            .or_else(|| self.sysinfo.as_ref()?.get_uuid().map(str::to_owned))
    }

    /// Begin an iPhone sync session (or increment the nesting counter on
    /// subsequent calls).
    ///
    /// On non-iPhone devices this is a no-op that always returns `Ok(())`.
    /// On iPhone/iPod touch the first call acquires the iTunes sync lock via
    /// the low-level [`crate::iphone::start_sync`] function.  Subsequent
    /// paired calls increment an internal nesting counter without re-acquiring
    /// the lock.
    ///
    /// Every successful `start_sync` must be paired with a [`stop_sync`][Self::stop_sync].
    /// Mirrors `itdb_start_sync()` in `itdb_itunesdb.c`.
    #[cfg(feature = "iphone")]
    pub fn start_sync(&mut self) -> crate::Result<()> {
        if self.iphone_sync_context.is_some() {
            self.iphone_sync_nest_level += 1;
            return Ok(());
        }
        if self.device_is_iphone_family() {
            let uuid = self
                .sync_uuid()
                .ok_or_else(|| crate::Error::parse(crate::ErrorKind::Io, "no UUID in sysinfo"))?;
            let rt = tokio::runtime::Runtime::new()
                .map_err(|e| crate::Error::parse(crate::ErrorKind::Io, e.to_string()))?;
            let ctx = rt.block_on(crate::iphone::start_sync(&uuid))?;
            self.iphone_sync_context = Some(ctx);
        }
        Ok(())
    }

    /// End an iPhone sync session (or decrement the nesting counter).
    ///
    /// On non-iPhone devices this is a no-op.  The final `stop_sync` (nesting
    /// level reaches zero) releases the iTunes sync lock.  Calling `stop_sync`
    /// when no sync is active returns an error.
    ///
    /// Mirrors `itdb_stop_sync()` in `itdb_itunesdb.c`.
    #[cfg(feature = "iphone")]
    pub fn stop_sync(&mut self) -> crate::Result<()> {
        if self.iphone_sync_nest_level > 0 {
            self.iphone_sync_nest_level -= 1;
            return Ok(());
        }
        if self.device_is_iphone_family() {
            let ctx = self.iphone_sync_context.take().ok_or_else(|| {
                crate::Error::parse(
                    crate::ErrorKind::Io,
                    "trying to unlock an already unlocked device",
                )
            })?;
            let rt = tokio::runtime::Runtime::new()
                .map_err(|e| crate::Error::parse(crate::ErrorKind::Io, e.to_string()))?;
            rt.block_on(crate::iphone::stop_sync(ctx))?;
        }
        Ok(())
    }

    /// Release the iPhone sync lock if one is currently held, without
    /// requiring the device to be an iPhone family device. Returns `Ok(())`
    /// when no sync context is active. Useful for teardown paths (e.g.
    /// [`crate::ipod::IpodDevice::close`]) where the device identity may
    /// not be known.
    #[cfg(feature = "iphone")]
    pub fn stop_sync_if_active(&mut self) -> crate::Result<()> {
        if self.iphone_sync_context.is_some() {
            self.iphone_sync_nest_level = 0;
            let ctx = self.iphone_sync_context.take().unwrap();
            let rt = tokio::runtime::Runtime::new()
                .map_err(|e| crate::Error::parse(crate::ErrorKind::Io, e.to_string()))?;
            rt.block_on(crate::iphone::stop_sync(ctx))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Playlist mutation API — mirrors itdb_playlist.c
// ---------------------------------------------------------------------------

impl Playlist {
    /// Create a new normal or smart playlist.
    ///
    /// Mirrors `itdb_playlist_new()` in `itdb_playlist.c`. New smart playlists
    /// get libgpod's default live-update/check-rules preferences and a single
    /// default rule (`Artist contains ""`). The playlist ID remains zero until
    /// it is inserted into an [`ItunesDb`].
    pub fn new(title: impl Into<String>, smart: bool) -> Self {
        let (spl_pref, spl_rules) = if smart {
            (
                Some(SplPref {
                    live_update: true,
                    check_rules: true,
                    check_limits: false,
                    limit_type: LimitType::Hours,
                    limit_sort: LimitSort::Random,
                    limit_value: 2,
                    match_checked_only: false,
                }),
                Some(SplRules {
                    unk004: 0,
                    match_operator: SplMatch::And,
                    rules: vec![SplRule::new_default()],
                }),
            )
        } else {
            (None, None)
        };

        Self {
            id: 0,
            name: title.into(),
            is_master: false,
            is_podcast: false,
            sort_order: PLAYLIST_SORT_MANUAL,
            timestamp: unix_now(),
            track_ids: Vec::new(),
            is_spl: smart,
            spl_pref,
            spl_rules,
            mhsd5_type: None,
        }
    }

    /// Build a smart playlist matching tracks added within the last `days`
    /// days, optionally limited to the `limit` most recently added songs.
    ///
    /// This is the convenience equivalent of libgpod's hand-built
    /// "Recently Added" SPL: one `IS_IN_THE_LAST` rule on the date-added
    /// field with a song-count limit sorted most-recently-added first.
    pub fn smart_recently_added(title: impl Into<String>, days: u32, limit: Option<u32>) -> Self {
        let mut playlist = Self::new(title, true);
        playlist.spl_rules = Some(SplRules {
            unk004: 0,
            match_operator: SplMatch::And,
            rules: vec![SplRule {
                field: SplField(FIELD_DATE_ADDED),
                action: SplAction(ACTION_IS_IN_THE_LAST),
                value: SplRuleValue::Numeric {
                    // ITDB_SPL_DATE_IDENTIFIER sentinel, as stored on disk.
                    fromvalue: DATE_IDENTIFIER,
                    fromdate: -i64::from(days),
                    fromunits: 86_400, // seconds per day
                    tovalue: DATE_IDENTIFIER,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                },
            }],
        });
        if let Some(pref) = playlist.spl_pref.as_mut() {
            pref.check_limits = limit.is_some();
            pref.limit_type = LimitType::Songs;
            pref.limit_sort = LimitSort::MostRecentlyAdded;
            pref.limit_value = limit.unwrap_or(0);
        }
        playlist
    }

    /// Duplicate this playlist for later insertion into a database.
    ///
    /// Mirrors `itdb_playlist_duplicate()` by deep-cloning the playlist content
    /// but resetting the playlist ID so [`ItunesDb::add_playlist`] can assign a
    /// fresh unique value.
    pub fn duplicate_for_add(&self) -> Self {
        let mut playlist = self.clone();
        playlist.id = 0;
        playlist
    }

    /// Copy smart-playlist preferences and rules from `src`.
    ///
    /// Mirrors `itdb_spl_copy_rules()` in `itdb_playlist.c`. Returns `false`
    /// when either playlist is not marked as a smart playlist; otherwise the
    /// destination's existing smart-playlist data is replaced with deep clones
    /// of the source data.
    pub fn copy_spl_rules_from(&mut self, src: &Playlist) -> bool {
        if !self.is_spl || !src.is_spl {
            return false;
        }
        self.spl_pref = src.spl_pref.clone();
        self.spl_rules = src.spl_rules.clone();
        true
    }

    /// Add a smart-playlist rule at `pos`, or append when `pos` is `None`.
    ///
    /// Mirrors `itdb_splr_add()` in `itdb_playlist.c`. If this playlist does
    /// not yet have a rule block, a default empty `SplRules` block is created.
    pub fn add_spl_rule(&mut self, rule: SplRule, pos: Option<usize>) {
        let rules = self.spl_rules.get_or_insert_with(|| SplRules {
            unk004: 0,
            match_operator: SplMatch::And,
            rules: Vec::new(),
        });
        match pos {
            Some(i) => rules.rules.insert(i.min(rules.rules.len()), rule),
            None => rules.rules.push(rule),
        }
    }

    /// Create and add libgpod's default smart-playlist rule.
    ///
    /// Mirrors `itdb_splr_add_new()` in `itdb_playlist.c`. Returns the inserted
    /// rule's index in the playlist's rule list.
    pub fn add_default_spl_rule(&mut self, pos: Option<usize>) -> usize {
        let len = self.spl_rules.as_ref().map_or(0, |rules| rules.rules.len());
        let idx = pos.map_or(len, |i| i.min(len));
        self.add_spl_rule(SplRule::new_default(), pos);
        idx
    }

    /// Remove and return the smart-playlist rule at `idx`.
    ///
    /// Mirrors `itdb_splr_remove()` in `itdb_playlist.c`, using Rust's stable
    /// vector index instead of a raw rule pointer. Returns `None` when the rule
    /// block is absent or `idx` is out of range.
    pub fn remove_spl_rule(&mut self, idx: usize) -> Option<SplRule> {
        let rules = self.spl_rules.as_mut()?;
        if idx >= rules.rules.len() {
            return None;
        }
        Some(rules.rules.remove(idx))
    }

    /// Return `true` when this playlist contains `track_id`.
    ///
    /// Mirrors the membership test inside `itdb_playlist_contains_track()`.
    pub fn contains_track(&self, track_id: u32) -> bool {
        self.track_ids.contains(&track_id)
    }

    /// Add `track_id` to this playlist at `pos`, or append when `pos` is
    /// `None`.
    ///
    /// Mirrors `itdb_playlist_add_track()` in `itdb_playlist.c`.
    pub fn add_track(&mut self, track_id: u32, pos: Option<usize>) {
        match pos {
            Some(i) => self.track_ids.insert(i.min(self.track_ids.len()), track_id),
            None => self.track_ids.push(track_id),
        }
    }

    /// Remove the first matching `track_id` from this playlist.
    ///
    /// Returns `true` when a track ID was removed.  Mirrors
    /// `itdb_playlist_remove_track()` in `itdb_playlist.c`.
    pub fn remove_track(&mut self, track_id: u32) -> bool {
        let Some(pos) = self.track_ids.iter().position(|id| *id == track_id) else {
            return false;
        };
        self.track_ids.remove(pos);
        true
    }

    /// Return the number of tracks in this playlist.
    ///
    /// Mirrors `itdb_playlist_tracks_number()` in `itdb_playlist.c`.
    pub fn tracks_number(&self) -> usize {
        self.track_ids.len()
    }

    /// Return `true` when this is the master playlist.
    ///
    /// Mirrors `itdb_playlist_is_mpl()` in `itdb_playlist.c`.
    pub fn is_mpl(&self) -> bool {
        self.is_master
    }

    /// Return `true` when this is the Podcasts special playlist.
    ///
    /// Mirrors `itdb_playlist_is_podcasts()` in `itdb_playlist.c`.
    pub fn is_podcasts(&self) -> bool {
        self.is_podcast
    }

    /// Mark this playlist as the master playlist (`ITDB_PL_TYPE_MPL`).
    ///
    /// Mirrors `itdb_playlist_set_mpl()` in `itdb_playlist.c`.
    pub fn set_mpl(&mut self) {
        self.is_master = true;
    }

    /// Mark this playlist as the Podcasts special playlist.
    ///
    /// Mirrors `itdb_playlist_set_podcasts()` in `itdb_playlist.c`.
    pub fn set_podcasts(&mut self) {
        self.is_podcast = true;
    }

    /// Shuffle the playlist's track-id list in-place using Fisher-Yates with an
    /// LCG random number generator.
    ///
    /// Mirrors `itdb_playlist_randomize()` / `randomize_glist()` in
    /// `itdb_playlist.c`.
    pub fn shuffle(&mut self) {
        let n = self.track_ids.len();
        if n < 2 {
            return;
        }
        let mut state: u64 = 0x123456789abcdef1;
        for i in (1..n).rev() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let j = (state >> 33) as usize % (i + 1);
            self.track_ids.swap(i, j);
        }
    }
}

// ---------------------------------------------------------------------------
// Track mutation API — mirrors itdb_track.c
// ---------------------------------------------------------------------------

/// Returns `true` if `filetype` contains any of the `needles` as a substring.
fn filetype_contains(filetype: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| filetype.contains(n))
}

/// Generate a `u64` that is not already in `existing`, using XorShift64 seeded
/// from the current system time.  Mirrors the `do { id = random } while
/// (not_unique)` loop in `itdb_track_set_defaults()`.
fn unique_id(existing: &std::collections::HashSet<u64>) -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0xdead_beef_cafe_babe);
    // XorShift64 — fast, non-zero output guaranteed after the first mix.
    let mut state = seed ^ 0x9e37_79b9_7f4a_7c15;
    loop {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        if state != 0 && !existing.contains(&state) {
            return state;
        }
    }
}

fn random_below(upper: u32) -> u32 {
    if upper == 0 {
        return 0;
    }
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678_9abc_def0);
    let mut state = seed ^ 0xa076_1d64_78bd_642f;
    state ^= state << 13;
    state ^= state >> 7;
    state ^= state << 17;
    (state as u32) % upper
}

fn ascii_lowercase(s: &str) -> String {
    let mut bytes = s.as_bytes().to_vec();
    for b in &mut bytes {
        *b = b.to_ascii_lowercase();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn unix_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Return the current time as a Unix timestamp (seconds since 1970-01-01).
///
/// Mirrors `itdb_time_get_mac_time()` in `itdb_itunesdb.c`.  Since libgpod
/// 0.6 the "mac time" and "host time" representations are identical (both
/// plain Unix seconds), so this is equivalent to `time(NULL)`.
///
/// The `_mac_` in the name is a historical artefact; the return value is a
/// standard Unix timestamp and is directly usable in all libgpod timestamp
/// fields.
pub fn time_get_mac_time() -> i64 {
    unix_now()
}

/// Convert a libgpod timestamp to a host system timestamp.
///
/// Mirrors `itdb_time_mac_to_host()` in `itdb_itunesdb.c`.  This function
/// is a deprecated no-op kept for API compatibility: since libgpod 0.6 the
/// internal and host representations are both plain Unix seconds.
pub fn time_mac_to_host(t: i64) -> i64 {
    t
}

/// Convert a host system timestamp to a libgpod timestamp.
///
/// Mirrors `itdb_time_host_to_mac()` in `itdb_itunesdb.c`.  This function
/// is a deprecated no-op kept for API compatibility: since libgpod 0.6 the
/// internal and host representations are both plain Unix seconds.
pub fn time_host_to_mac(t: i64) -> i64 {
    t
}

/// Copy a media file to its chosen iPod destination.
///
/// Mirrors `itdb_cp()` from `itdb_itunesdb.c`: the destination is created or
/// truncated, bytes are streamed from source to destination, and the destination
/// is removed if any read, write, or flush step fails.
pub fn cp_file(from_file: impl AsRef<Path>, to_file: impl AsRef<Path>) -> crate::Result<()> {
    let from_file = from_file.as_ref();
    let to_file = to_file.as_ref();
    let result = (|| {
        let mut input = std::fs::File::open(from_file)?;
        let mut output = std::fs::File::create(to_file)?;
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            let read = input.read(&mut buf)?;
            if read == 0 {
                break;
            }
            output.write_all(&buf[..read])?;
        }
        output.flush()?;
        Ok::<(), std::io::Error>(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(to_file);
    }

    result.map_err(Into::into)
}

/// Copy a local file to a destination on a [`crate::device_fs::DeviceFs`].
///
/// This is the `DeviceFs` analogue of [`cp_file`] for pushing a local
/// (e.g. transcoded) media file to an iPhone over AFC. The source is read
/// from the local host filesystem; the destination is written via
/// [`crate::device_fs::DeviceFs::write`]. On failure the destination file
/// is removed from the device.
pub fn cp_file_fs(
    from_file: impl AsRef<Path>,
    fs: &dyn crate::device_fs::DeviceFs,
    to_path: &str,
) -> crate::Result<()> {
    let from_file = from_file.as_ref();
    let result = (|| -> std::result::Result<(), crate::Error> {
        let data = std::fs::read(from_file)?;
        fs.write(to_path, &data).map_err(crate::Error::from)?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs.remove_file(to_path);
    }

    result
}

/// DeviceFs analogue of [`ItunesDb::cp_get_dest_filename`].
///
/// When `track` already has an `ipod_path` that resolves to an existing file
/// on the device, that path is reused. Otherwise a fresh
/// `libgpodNNNNNN.ext` filename is selected below a random `Music/Fnn`
/// directory on the device, using the source filename's suffix lowercased.
pub fn cp_get_dest_filename_fs(
    fs: &dyn crate::device_fs::DeviceFs,
    track: Option<&Track>,
    mountpoint: &str,
    filename: &str,
) -> crate::Result<String> {
    use crate::paths::{get_music_dir_fs, get_path_fs, musicdirs_number_fs, resolve_path_fs};

    if let Some(track) = track {
        if let Some(ref ipod_path) = track.ipod_path {
            let fs_path = crate::paths::filename_ipod_to_fs(ipod_path);
            let candidate = resolve_path_fs(fs, mountpoint, [fs_path.as_str()]);
            if let Some(p) = candidate {
                if fs.is_file(&p) {
                    return Ok(p);
                }
            }
        }
    }

    let music_dir = get_music_dir_fs(fs, mountpoint).ok_or_else(|| {
        itunes_err(format!("No Music directory found below '{mountpoint}'"))
    })?;
    let musicdirs_number = musicdirs_number_fs(fs, mountpoint);
    if musicdirs_number == 0 {
        return Err(itunes_err(format!(
            "No 'F..' directories found in '{music_dir}'"
        )));
    }

    let dir_num = random_below(musicdirs_number as u32) as usize;
    let dir_name = format!("F{dir_num:02}");
    let parent = resolve_path_fs(fs, &music_dir, [&dir_name]).ok_or_else(|| {
        itunes_err(format!("Path not found: '{music_dir}/{dir_name}'"))
    })?;

    let suffix = filename
        .rfind('.')
        .map(|pos| ascii_lowercase(&filename[pos..]))
        .unwrap_or_default();
    let start = random_below(900_000);

    for attempt in 0..=999_999u32 {
        let candidate = format!("libgpod{:06}{suffix}", start.wrapping_add(attempt));
        if get_path_fs(fs, &parent, &candidate).is_none() {
            return Ok(format!("{parent}/{candidate}"));
        }
    }

    Err(itunes_err(format!(
        "No unused libgpod destination filename found in '{parent}'"
    )))
}

impl Track {
    /// Create a new empty track with `visible = true` and all other fields
    /// zeroed / `None`.
    ///
    /// Mirrors `itdb_track_new()` in `itdb_track.c`, which allocates a
    /// zero-initialised `Itdb_Track` and sets `track->visible = 1`.
    /// Artwork and chapter sub-objects are handled differently in Rust:
    /// `chapterdata` defaults to `None` and artwork is out of scope.
    pub fn new() -> Self {
        Self {
            visible: true,
            ..Default::default()
        }
    }

    /// Apply default field values that iTunes / libgpod set automatically when
    /// a track is added to a database.
    ///
    /// Mirrors `itdb_track_set_defaults()` in `itdb_track.c`.  Called
    /// automatically by [`ItunesDb::add_track`]; invoke directly when
    /// constructing tracks outside of a database context.
    ///
    /// * `device_supports_video` — pass `true` for iPod Video / Classic.
    /// * `existing_dbids` — set of dbids already in the target database, used
    ///   to guarantee a unique `dbid` assignment.
    pub fn apply_defaults(
        &mut self,
        device_supports_video: bool,
        existing_dbids: &std::collections::HashSet<u64>,
    ) {
        if !self.mark_unplayed {
            self.mark_unplayed = true;
        }

        let ft = self.filetype.as_deref().unwrap_or("");

        if self.unk126 == 0 {
            self.unk126 = if filetype_contains(ft, &["MPEG", "MP3", "mpeg", "mp3"]) {
                0xffff
            } else if filetype_contains(ft, &["AAC", "MP4", "M4A", "aac", "mp4", "m4a"]) {
                if filetype_contains(ft, &["Audible", "audible", "Book", "book"]) {
                    0x0001
                } else {
                    0xffff
                }
            } else {
                0x0000
            };
        }

        if self.unk144 == 0 {
            self.unk144 = if filetype_contains(ft, &["MPEG", "MP3", "mpeg", "mp3"]) {
                0x000c
            } else if filetype_contains(ft, &["AAC", "MP4", "M4A", "aac", "mp4", "m4a"]) {
                if filetype_contains(ft, &["Audible", "audible", "Book", "book"]) {
                    0x0029
                } else {
                    0x0033
                }
            } else {
                0x0000
            };
        }

        if device_supports_video && self.media_type == 0 {
            self.media_type =
                if filetype_contains(ft, &["M4V", "MP4", "MP4V", "m4v", "mp4", "mp4v"])
                    || filetype_contains(ft, &["MOV", "mov"])
                {
                    0x0000_0002 // video
                } else {
                    0x0000_0001 // audio
                };
        }

        self.sample_rate2 = f32::from(self.sample_rate);

        if self.dbid == 0 {
            self.dbid = unique_id(existing_dbids);
        }
        if self.dbid2 == 0 {
            self.dbid2 = self.dbid;
        }
    }

    /// Deep-clone this track, returning a copy that is not associated with any
    /// database.
    ///
    /// Mirrors `itdb_track_duplicate()` in `itdb_track.c`: all string fields and
    /// chapter data are copied.  The clone's `id` is preserved; assign a fresh
    /// ID before inserting via [`ItunesDb::add_track`] to avoid collisions.
    /// Artwork thumbnail metadata is not in scope — `has_artwork` and the size
    /// fields are copied verbatim from `self`.
    pub fn duplicate(&self) -> Self {
        self.clone()
    }

    /// Read the track's iTunesDB artwork flag. To check for an attached
    /// thumbnail source, use [`ItunesDb::track_has_thumbnails`].
    pub fn has_thumbnails(&self) -> bool {
        self.has_artwork == 0x01
    }

    fn artwork_reference_id(&self) -> Option<u32> {
        [self.mhii_link, self.artwork_id]
            .into_iter()
            .find(|&id| id != 0)
    }

    /// Clear all artwork thumbnail metadata on this track.
    ///
    /// Mirrors `itdb_track_remove_thumbnails()` in `itdb_track.c`.
    pub fn remove_thumbnails(&mut self) {
        self.artwork_size = 0;
        self.artwork_count = 0;
        self.artwork_id = 0;
        self.pending_artwork = None;
        self.pending_artwork_timestamp = None;
        self.mhii_link = 0;
        self.has_artwork = 0x02; // 0x02 = "no artwork present"
    }

    /// Associate artwork with this track from a local file path.
    ///
    /// Stats `filename` to obtain its size, then sets `artwork_size`,
    /// `artwork_count = 1`, and `has_artwork = 0x01`.  Returns `true` on
    /// success. If the file metadata cannot be loaded or stored, the track is cleared
    /// via [`Self::remove_thumbnails`] and `false` is returned.
    ///
    /// Mirrors the track-metadata side of `itdb_track_set_thumbnails()` from
    /// `itdb_track.c`. The source is retained for mountpoint writes.
    pub fn set_thumbnails_from_file(&mut self, filename: &str) -> bool {
        let mut artwork = crate::Artwork::new();
        if artwork
            .set_thumbnail_from_file(filename, 0)
            .and_then(|()| self.set_pending_artwork(artwork))
            .is_err()
        {
            self.remove_thumbnails();
            return false;
        }
        true
    }

    /// Associate artwork with this track from raw image bytes.
    ///
    /// Sets `artwork_size` to `data.len()`, `artwork_count = 1`, and
    /// `has_artwork = 0x01`. Returns `false` if the metadata cannot be stored.
    ///
    /// Mirrors the track-metadata side of
    /// `itdb_track_set_thumbnails_from_data()` from `itdb_track.c`.
    /// The source is retained for mountpoint writes.
    pub fn set_thumbnails_from_data(&mut self, data: &[u8]) -> bool {
        let mut artwork = crate::Artwork::new();
        artwork
            .set_thumbnail_from_data(data, 0)
            .and_then(|()| self.set_pending_artwork(artwork))
            .is_ok()
    }

    /// Associate validated full-color pixels with the track for previews and writes.
    pub fn set_thumbnails_from_pixels(
        &mut self,
        pixels: crate::image::OwnedThumbnailPixels,
    ) -> Result<()> {
        let thumb = crate::Thumb::new_from_pixels(pixels)?;
        self.set_pixbuf_thumbnail(thumb)
    }

    /// Associate a pixbuf-backed thumbnail, which several tracks can share without copies.
    /// Writing pixels needs no GdkPixbuf: see [`crate::image`].
    pub fn set_pixbuf_thumbnail(&mut self, thumb: crate::Thumb) -> Result<()> {
        let rotation = thumb.rotation();
        let mut artwork = crate::Artwork::new();
        artwork.set_thumbnail_from_pixbuf(thumb, rotation)?;
        self.set_pending_artwork(artwork)
    }

    fn set_pending_artwork(&mut self, artwork: crate::Artwork) -> Result<()> {
        // ArtworkDB stores one more byte than iTunesDB for a single image.
        if artwork.artwork_size == u32::MAX {
            return Err(itunes_err("track artwork size overflow"));
        }
        self.artwork_size = artwork.artwork_size;
        self.artwork_count = 1;
        self.artwork_id = 0;
        self.mhii_link = 0;
        self.pending_artwork = artwork.thumbnail;
        self.pending_artwork_timestamp = artwork.pending_photo_timestamp;
        self.has_artwork = 0x01;
        Ok(())
    }

    /// Return this track's full filename below `mountpoint`, if it exists.
    ///
    /// Mirrors `itdb_filename_on_ipod()` in `itdb_itunesdb.c`: first try the
    /// direct `ipod_path` after converting `:` to path separators, then retry
    /// with libgpod's component-by-component case repair.
    pub fn filename_on_ipod(&self, mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
        let ipod_path = self.ipod_path.as_deref().filter(|p| !p.is_empty())?;
        let mountpoint = mountpoint.as_ref();

        let fs_path = filename_ipod_to_fs(ipod_path);
        // Join component-wise so the result uses platform separators even
        // when the converted path contains '/' (Windows accepts both).
        let mut direct = mountpoint.to_path_buf();
        for component in fs_path.trim_start_matches('/').split('/') {
            if !component.is_empty() {
                direct.push(component);
            }
        }
        if direct.exists() {
            return Some(direct);
        }

        let components = ipod_path.split(':').take(10);
        resolve_path(mountpoint, components)
    }

    /// Update this track after its media file has been copied onto an iPod.
    ///
    /// Mirrors `itdb_cp_finalize()` from `itdb_itunesdb.c`: sets
    /// `transferred`, `size`, `filetype_marker`, and `ipod_path` based on the
    /// copied destination file.  The destination must exist and live below the
    /// supplied mountpoint.
    pub fn finalize_copy(
        &mut self,
        mountpoint: impl AsRef<Path>,
        dest_filename: impl AsRef<Path>,
    ) -> crate::Result<()> {
        let mountpoint = mountpoint.as_ref();
        let dest_filename = dest_filename.as_ref();
        let metadata = std::fs::metadata(dest_filename)?;

        let relative_path = dest_filename.strip_prefix(mountpoint).map_err(|_| {
            itunes_err(format!(
                "Destination file '{}' does not appear to be on the iPod mounted at '{}'",
                dest_filename.display(),
                mountpoint.display()
            ))
        })?;
        if relative_path.as_os_str().is_empty() {
            return Err(itunes_err(format!(
                "Destination file '{}' does not appear to be on the iPod mounted at '{}'",
                dest_filename.display(),
                mountpoint.display()
            )));
        }

        self.transferred = true;
        self.size = metadata.len().min(u64::from(u32::MAX)) as u32;
        self.filetype_marker = filetype_marker_from_path(dest_filename);

        let mut relative = relative_path.to_string_lossy().into_owned();
        if !relative.starts_with('/') && !relative.starts_with(std::path::MAIN_SEPARATOR) {
            relative.insert(0, '/');
        }
        self.ipod_path = Some(filename_fs_to_ipod(&relative));

        Ok(())
    }
}

fn filetype_marker_from_path(path: &Path) -> u32 {
    let path = path.to_string_lossy();
    let suffix = path.rfind('.').map(|pos| &path[pos..]).unwrap_or(".");
    let bytes = suffix.as_bytes();
    let mut marker = 0u32;
    for i in 1..=4 {
        marker <<= 8;
        marker |= if bytes.len() > i {
            u32::from(bytes[i].to_ascii_uppercase())
        } else {
            u32::from(b' ')
        };
    }
    marker
}

fn parse_otg_track_ids(data: &[u8], tracks: &[Track]) -> Result<Vec<u32>> {
    let r = Reader::from_magic(data, b"mhpo")
        .ok_or_else(|| itunes_err("not an OTG playlist file: missing mhpo header"))?;
    let header_length =
        r.u32_at(4)
            .ok_or_else(|| itunes_err("truncated OTG playlist header"))? as usize;
    if header_length < 0x14 {
        return Err(itunes_err(format!(
            "OTG playlist header too short: {header_length:#x} < 0x14"
        )));
    }

    let entry_length =
        r.u32_at(8)
            .ok_or_else(|| itunes_err("truncated OTG playlist entry length"))? as usize;
    if entry_length < 0x04 {
        return Err(itunes_err(format!(
            "OTG playlist entry too short: {entry_length:#x} < 0x04"
        )));
    }

    let entry_count =
        r.u32_at(12)
            .ok_or_else(|| itunes_err("truncated OTG playlist entry count"))? as usize;
    let mut track_ids = Vec::with_capacity(entry_count);
    for i in 0..entry_count {
        let off = header_length
            .checked_add(
                entry_length
                    .checked_mul(i)
                    .ok_or_else(|| itunes_err("OTG playlist entry offset overflow"))?,
            )
            .ok_or_else(|| itunes_err("OTG playlist entry offset overflow"))?;
        let idx = r
            .u32_at(off)
            .ok_or_else(|| itunes_err("truncated OTG playlist entry"))? as usize;
        let track = tracks.get(idx).ok_or_else(|| {
            itunes_err(format!(
                "OTG playlist reference to non-existent track ({idx})"
            ))
        })?;
        track_ids.push(track.id);
    }
    Ok(track_ids)
}

// ---------------------------------------------------------------------------
// Write helpers — support functions for ItunesDb::serialize
// ---------------------------------------------------------------------------

/// Write a standard string-type MHOD (types 1–31) for a UTF-16 LE string.
///
/// Total size = 40 + utf16_byte_len.
fn write_string_mhod(w: &mut Writer, mhod_type: u32, s: &str) {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    let utf16_bytes: Vec<u8> = utf16.iter().flat_map(|u| u.to_le_bytes()).collect();
    let utf16_len = utf16_bytes.len() as u32;
    let total = 40 + utf16_len;

    let start = w.pos();
    w.put_header(b"mhod"); // +0x00
    w.put_u32_le(0x18); // +0x04 header size = 24
    w.put_u32_le(total); // +0x08 total_size
    w.put_u32_le(mhod_type); // +0x0C mhod_type
    w.put_u32_le(0); // +0x10 padding
    w.put_u32_le(0); // +0x14 unk24
    w.put_u32_le(1); // +0x18 string type: 1 = UTF-16; iPods do not play a track whose path says 0
    w.put_u32_le(utf16_len); // +0x1C string_len (byte length)
    w.put_u32_le(1); // +0x20 unknown, always 1
    w.put_u32_le(0); // +0x24 padding
    w.put_bytes(&utf16_bytes); // +0x28 string data
    let _ = start; // silence unused variable warning
}

/// Write an `mhlt` without tracks, which the sections of type 6 and 10 have.
fn write_empty_track_list(w: &mut Writer) {
    w.put_header(b"mhlt");
    w.put_u32_le(92); // header size
    w.put_zeros(84);
}

/// Write a MHOD type 100 (playlist position) record.
///
/// Total size = 44 bytes.
fn write_mhod100(w: &mut Writer, pos: u32) {
    w.put_header(b"mhod");
    w.put_u32_le(0x18); // header size
    w.put_u32_le(44); // total size
    w.put_u32_le(MHOD_PLAYLIST_POS);
    w.put_zeros(8);
    w.put_u32_le(pos); // +0x18: track position
    w.put_zeros(16); // +0x1C padding
}

/// Write the MHOD type 100 of a playlist itself: how iTunes shows its columns.
///
/// Mirrors `mk_long_mhod_id_playlist()`, whose constants it has.
fn write_view_settings_mhod(w: &mut Writer) {
    let start = w.pos();
    w.put_header(b"mhod");
    w.put_u32_le(24); // header size
    w.put_u32_le(648); // total size
    w.put_u32_le(MHOD_PLAYLIST_POS);
    w.put_zeros(6 * 4);
    for value in [0x01_0084, 5, 9, 3, 0x12_0001, 0, 0, 0] {
        w.put_u32_le(value);
    }
    for (column, shown) in [
        (0xc8_0002, 0),
        (0x3c_000d, 0),
        (0x7d_0004, 0),
        (0x7d_0003, 0),
        (0x64_0008, 0),
        (0x64_0017, 1),
        (0x50_0014, 1),
        (0x7d_0015, 1),
    ] {
        w.put_u32_le(column);
        w.put_u32_le(shown);
        w.put_zeros(8);
    }
    w.put_zeros(648 - (w.pos() - start));
}

/// The first letter or digit of `text` in upper case, 0 for every digit and for none.
///
/// Mirrors `jump_table_letter()`.
fn jump_letter(text: &str) -> u16 {
    text.chars()
        .find(|c| c.is_alphanumeric())
        .filter(|c| c.is_alphabetic())
        .and_then(|c| c.to_uppercase().next())
        .map_or(u16::from(b'0'), |c| c.encode_utf16(&mut [0; 2])[0])
}

/// Write the sorting indexes of the main playlist (MHOD type 52), each with the places where a new
/// letter starts in it (type 53).
///
/// Mirrors the `mhod52_*` functions. The entries are positions in `members`, as in libgpod.
fn write_library_indexes(w: &mut Writer, members: &[&Track]) -> Result<()> {
    const COLUMNS: usize = 5;
    let collator = crate::sqlite::LibraryCollator::new("en")?;
    let first = |values: [Option<&String>; 2]| {
        let value = values.into_iter().flatten().find(|value| !value.is_empty());
        value.cloned().unwrap_or_default()
    };
    // Title, artist, album, genre, composer.
    let texts: Vec<[String; COLUMNS]> = members
        .iter()
        .map(|track| {
            let mut artist = first([track.sort_artist.as_ref(), track.artist.as_ref()]);
            let has_article = artist.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("the "));
            if has_article && track.sort_artist.as_deref().unwrap_or("").is_empty() {
                // Like iTunes, with the five characters after it.
                artist = format!("{}, The\u{1}\u{1}\u{1}\u{1}\u{1}", &artist[4..]);
            }
            [
                first([track.sort_title.as_ref(), track.title.as_ref()]),
                artist,
                first([track.sort_album.as_ref(), track.album.as_ref()]),
                first([track.genre.as_ref(), None]),
                first([track.sort_composer.as_ref(), track.composer.as_ref()]),
            ]
        })
        .collect();
    // Comparing numbers is much faster than comparing texts again in each of the five orders.
    let mut ranks = vec![[0u32; COLUMNS]; members.len()];
    for column in 0..COLUMNS {
        let mut order: Vec<usize> = (0..members.len()).collect();
        order.sort_by(|&a, &b| collator.compare(&texts[a][column], &texts[b][column]));
        let mut rank = 0;
        for (at, &member) in order.iter().enumerate() {
            if at > 0 {
                let before = &texts[order[at - 1]][column];
                rank += u32::from(collator.compare(before, &texts[member][column]).is_ne());
            }
            ranks[member][column] = rank;
        }
    }
    let [title, artist, album, genre, composer] = [0, 1, 2, 3, 4];
    let orders: [(u32, &[usize]); COLUMNS] = [
        (0x03, &[title]),
        (0x05, &[artist, album]),
        (0x04, &[album]),
        (0x07, &[genre, artist, album]),
        (0x12, &[composer, album]),
    ];
    for (kind, columns) in orders {
        let mut order: Vec<usize> = (0..members.len()).collect();
        order.sort_by_cached_key(|&member| {
            let track = members[member];
            let of_columns: Vec<u32> = columns.iter().map(|&column| ranks[member][column]).collect();
            let place = (kind != 0x03).then_some((track.disc_number, track.track_number));
            (of_columns, place, ranks[member][title])
        });

        w.put_header(b"mhod");
        w.put_u32_le(24); // header size
        w.put_u32_le(72 + 4 * order.len() as u32); // total size
        w.put_u32_le(MHOD_LIBRARY_INDEX);
        w.put_zeros(8);
        w.put_u32_le(kind);
        w.put_u32_le(order.len() as u32);
        w.put_zeros(40);
        let mut jumps: Vec<(u16, u32, u32)> = Vec::new();
        for (at, &member) in (0..).zip(&order) {
            w.put_u32_le(member as u32);
            let letter = jump_letter(&texts[member][columns[0]]);
            match jumps.last_mut() {
                Some((last, _, count)) if *last == letter => *count += 1,
                _ => jumps.push((letter, at, 1)),
            }
        }

        w.put_header(b"mhod");
        w.put_u32_le(24); // header size
        w.put_u32_le(40 + 12 * jumps.len() as u32); // total size
        w.put_u32_le(MHOD_LIBRARY_JUMPS);
        w.put_zeros(8);
        w.put_u32_le(kind);
        w.put_u32_le(jumps.len() as u32);
        w.put_zeros(8);
        for (letter, start, count) in jumps {
            w.put_u32_le(letter.into());
            w.put_u32_le(start);
            w.put_u32_le(count);
        }
    }
    Ok(())
}

/// Write MHOD type 17: chapter data.
///
/// Ports `mk_mhod` MHOD_ID_CHAPTERDATA case + `itdb_chapterdata_build_chapter_blob_internal`
/// from `itdb_itunesdb.c`.  The payload is a big-endian QuickTime `sean` atom
/// containing one `chap` child per chapter and a trailing `hedr` sentinel.
///
/// Layout after the 24-byte MHOD header:
/// ```text
/// +0x00  unk024  u32 LE  (always 0 when not read from disk)
/// +0x04  unk028  u32 LE
/// +0x08  unk032  u32 LE
/// +0x0c  sean_total  u32 BE  (backfilled; covers from here through end of hedr)
/// +0x10  "sean"
/// +0x14  1          u32 BE
/// +0x18  n+1        u32 BE  (chapters + hedr)
/// +0x1c  0          u32 BE
/// [per chapter:]
///   total_len = 42+2*utf16_len  u32 BE
///   "chap"
///   startpos                    u32 BE
///   1  (children)               u32 BE
///   0  (unknown)                u32 BE
///   22+2*utf16_len              u32 BE
///   "name"
///   1                           u32 BE
///   0  (8 bytes)                u64 BE
///   utf16_len (code units)      u16 BE
///   UTF-16 BE string            2*utf16_len bytes
/// [hedr:]
///   28                          u32 BE
///   "hedr"
///   1                           u32 BE
///   0  (children)               u32 BE
///   0  (8 bytes)                u64 BE
///   1                           u32 BE
/// ```
fn write_mhod_chapterdata(w: &mut Writer, cd: &ChapterData) {
    let mhod_start = w.pos();
    w.put_header(b"mhod");
    w.put_u32_le(24); // header size
    let total_pos = w.pos();
    w.put_u32_le(0xFFFF_FFFF); // total size, backfilled
    w.put_u32_le(17); // MHOD_ID_CHAPTERDATA
    w.put_zeros(8);
    // end of MHOD header (24 bytes), start of payload
    w.put_u32_le(0); // unk024
    w.put_u32_le(0); // unk028
    w.put_u32_le(0); // unk032
    let sean_total_pos = w.pos();
    w.put_u32_be(0xFFFF_FFFF); // sean total, backfilled
    w.put_header(b"sean");
    w.put_u32_be(1);
    w.put_u32_be(cd.chapters.len() as u32 + 1); // children = chapters + hedr
    w.put_u32_be(0);
    for chapter in &cd.chapters {
        let title = chapter.chaptertitle.as_deref().unwrap_or("");
        let utf16_be: Vec<u8> = title.encode_utf16().flat_map(|c| c.to_be_bytes()).collect();
        let len = (utf16_be.len() / 2) as u32; // code unit count
        w.put_u32_be(42 + utf16_be.len() as u32); // chap total_len
        w.put_header(b"chap");
        w.put_u32_be(chapter.startpos);
        w.put_u32_be(1); // children
        w.put_u32_be(0); // unknown
        w.put_u32_be(22 + utf16_be.len() as u32); // name child len
        w.put_header(b"name");
        w.put_u32_be(1); // unknown
        w.put_zeros(8); // put32_n0(cts, 2)
        w.put_u16_be(len as u16); // code unit count
        w.put_bytes(&utf16_be);
    }
    // hedr sentinel
    w.put_u32_be(28);
    w.put_header(b"hedr");
    w.put_u32_be(1);
    w.put_u32_be(0); // children
    w.put_zeros(8); // put32_n0(cts, 2)
    w.put_u32_be(1);

    let end = w.pos();
    let sean_total = (end - sean_total_pos) as u32;
    w.fill_u32_be_at(sean_total_pos, sean_total);
    let mhod_total = (end - mhod_start) as u32;
    w.fill_u32_le_at(total_pos, mhod_total);
}

/// Chapter blob stored in the SQLite Extras database, without the mhod header.
pub(crate) fn sqlite_chapter_blob(chapters: &ChapterData) -> Vec<u8> {
    let mut writer = Writer::new();
    write_mhod_chapterdata(&mut writer, chapters);
    writer.buf.drain(..24);
    writer.buf
}

/// Write MHOD type 50: smart-playlist preferences.
fn write_splpref_mhod(w: &mut Writer, pref: &SplPref) {
    let limit_sort = pref.limit_sort.as_u32();

    w.put_header(b"mhod");
    w.put_u32_le(24); // header size
    w.put_u32_le(96); // total size
    w.put_u32_le(MHOD_SPLPREF);
    w.put_zeros(8);
    w.put_u8(pref.live_update as u8);
    w.put_u8(pref.check_rules as u8);
    w.put_u8(pref.check_limits as u8);
    w.put_u8(pref.limit_type.as_u8());
    w.put_u8((limit_sort & 0xff) as u8);
    w.put_zeros(3);
    w.put_u32_le(pref.limit_value);
    w.put_u8(pref.match_checked_only as u8);
    w.put_u8(((limit_sort & 0x8000_0000) != 0) as u8);
    w.put_zeros(2);
    w.put_zeros(14 * 4);
}

/// Write MHOD type 51: smart-playlist rules.
///
/// The embedded `SLst` block and all rule records are big-endian, matching
/// libgpod's writer and the format parsed by [`parse_splrules`].
fn write_splrules_mhod(w: &mut Writer, rules: &SplRules) {
    let start = w.pos();
    w.put_header(b"mhod");
    w.put_u32_le(24); // header size
    let total_pos = w.pos();
    w.put_u32_le(0xFFFF_FFFF); // total size, backfilled
    w.put_u32_le(MHOD_SPLRULES);
    w.put_zeros(8);

    w.put_header(b"SLst");
    w.put_u32_be(rules.unk004);
    w.put_u32_be(rules.rules.len() as u32);
    w.put_u32_be(rules.match_operator.as_u32());
    w.put_zeros(30 * 4);

    for rule in &rules.rules {
        let mut rule = rule.clone();
        let _ = rule.validate();
        w.put_u32_be(rule.field.0);
        w.put_u32_be(rule.action.0);
        w.put_zeros(11 * 4);

        match rule.field.field_type() {
            SplFieldType::String => {
                let s = match &rule.value {
                    SplRuleValue::String(s) => s.as_str(),
                    SplRuleValue::Numeric { .. } => "",
                };
                let utf16: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
                w.put_u32_be(utf16.len() as u32);
                w.put_bytes(&utf16);
            }
            _ => {
                let (
                    mut fromvalue,
                    fromdate,
                    fromunits,
                    mut tovalue,
                    todate,
                    tounits,
                    unk052,
                    unk056,
                    unk060,
                    unk064,
                    unk068,
                ) = match &rule.value {
                    SplRuleValue::Numeric {
                        fromvalue,
                        fromdate,
                        fromunits,
                        tovalue,
                        todate,
                        tounits,
                        unk052,
                        unk056,
                        unk060,
                        unk064,
                        unk068,
                    } => (
                        *fromvalue, *fromdate, *fromunits, *tovalue, *todate, *tounits, *unk052,
                        *unk056, *unk060, *unk064, *unk068,
                    ),
                    SplRuleValue::String(_) => (0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0),
                };

                if rule.field.field_type() == SplFieldType::Date
                    && spl_date_needs_conversion(rule.action.0)
                {
                    fromvalue = unix_to_mac(fromvalue as i64, w.timezone_shift) as u64;
                    tovalue = unix_to_mac(tovalue as i64, w.timezone_shift) as u64;
                }

                w.put_u32_be(0x44);
                w.put_u64_be(fromvalue);
                w.put_i64_be(fromdate);
                w.put_u64_be(fromunits);
                w.put_u64_be(tovalue);
                w.put_i64_be(todate);
                w.put_u64_be(tounits);
                w.put_u32_be(unk052);
                w.put_u32_be(unk056);
                w.put_u32_be(unk060);
                w.put_u32_be(unk064);
                w.put_u32_be(unk068);
            }
        }
    }

    let total = (w.pos() - start) as u32;
    w.fill_u32_le_at(total_pos, total);
}

/// One `mhip`: a member of a playlist, or the heading of a podcast show.
#[derive(Default)]
struct PlaylistEntry<'a> {
    /// The show, for a heading.
    heading: Option<&'a str>,
    /// Id of the heading, or of an episode below one.
    group_id: u32,
    track_id: u32,
    /// Id of the heading an episode is below.
    group_ref: u32,
    position: u32,
}

/// The members of `playlist` that are tracks, with the ids they get in the file.
fn playlist_entries(
    playlist: &Playlist,
    old_to_new: &std::collections::HashMap<u32, u32>,
) -> Vec<PlaylistEntry<'static>> {
    playlist
        .track_ids
        .iter()
        .filter_map(|id| old_to_new.get(id))
        .zip(0..)
        .map(|(&track_id, position)| PlaylistEntry {
            track_id,
            position,
            ..Default::default()
        })
        .collect()
}

/// The same with the episodes of each show below its heading, in the order the shows first appear.
///
/// Mirrors `write_podcast_mhips()` and `write_one_podcast_group()`.
fn podcast_entries<'a>(
    playlist: &Playlist,
    tracks: &'a [Track],
    old_to_new: &std::collections::HashMap<u32, u32>,
    next_id: &mut u32,
) -> Vec<PlaylistEntry<'a>> {
    let mut take_id = || {
        *next_id += 1;
        *next_id - 1
    };
    let mut shows: Vec<(&str, Vec<u32>)> = Vec::new();
    for entry in playlist_entries(playlist, old_to_new) {
        // Tracks get their position, from 1, as id.
        let show = tracks[entry.track_id as usize - 1]
            .album
            .as_deref()
            .unwrap_or("");
        match shows.iter_mut().find(|(name, _)| *name == show) {
            Some((_, episodes)) => episodes.push(entry.track_id),
            None => shows.push((show, vec![entry.track_id])),
        }
    }
    let mut entries = Vec::new();
    for (show, episodes) in shows {
        let group = take_id();
        entries.push(PlaylistEntry {
            heading: Some(show),
            group_id: group,
            ..Default::default()
        });
        for track_id in episodes {
            let id = take_id();
            entries.push(PlaylistEntry {
                heading: None,
                group_id: id,
                track_id,
                group_ref: group,
                position: id,
            });
        }
    }
    entries
}

/// Write one mhsd (type 2/3/5) with its mhlp and mhyp children.
fn write_playlist_mhsd(
    w: &mut Writer,
    mhsd_type: u32,
    playlists: &[&Playlist],
    tracks: &[Track],
    old_to_new: &std::collections::HashMap<u32, u32>,
    next_id: &mut u32,
) -> Result<()> {
    let mhsd_start = w.pos();
    w.put_header(b"mhsd");
    w.put_u32_le(96);
    let mhsd_total_pos = w.pos();
    w.put_u32_le(0xFFFF_FFFF);
    w.put_u32_le(mhsd_type);
    w.put_zeros(80);

    // mhlp header (92 bytes total)
    // Layout: "mhlp"(4) + hdr_size(4) + playlist_count(4) + zeros(80) = 92 bytes
    // NOTE: mhlp has NO total_size field — the count is directly at offset 8.
    let mhlp_start = w.pos();
    w.put_header(b"mhlp");
    w.put_u32_le(92);
    w.put_u32_le(playlists.len() as u32); // playlist_count at offset +8
    w.put_zeros(80); // padding: 4+4+4+80 = 92 bytes total

    for pl in playlists {
        let mhyp_start = w.pos();
        let mhyp_header_len = 0x6c;
        w.put_header(b"mhyp");
        w.put_u32_le(mhyp_header_len); // hdr_size
        let mhyp_total_pos = w.pos();
        w.put_u32_le(0xFFFF_FFFF); // total (fill later)
        let mhyp_mhod_count_pos = w.pos();
        w.put_u32_le(0xFFFF_FFFF); // mhod_count (fill later)
        let entries = match mhsd_type {
            5 => Vec::new(),
            3 if pl.is_podcast => podcast_entries(pl, tracks, old_to_new, next_id),
            _ => playlist_entries(pl, old_to_new),
        };
        w.put_u32_le(entries.len() as u32); // mhip_count
        w.put_u32_le(pl.is_master as u32); // is_master
        w.put_u32_le(unix_to_mac(pl.timestamp, w.timezone_shift)); // timestamp
        w.put_u64_le(pl.id); // id
        w.put_u32_le(0); // unk36
        w.put_u16_le(1); // string MHOD count
        w.put_u16_le(pl.is_podcast as u16); // podcast flag
        w.put_u32_le(pl.sort_order); // sort_order
        if mhsd_type == 5 {
            w.put_zeros(32);
            let subtype = pl.mhsd5_type.unwrap_or(0);
            w.put_u16_le(subtype);
            w.put_u16_le(subtype);
            w.put_u32_le(0);
            w.put_zeros(20);
        } else {
            w.put_zeros(60); // padding to 0x6c
        }

        debug_assert_eq!(w.pos() - mhyp_start, mhyp_header_len as usize);

        // Write MHOD type 1 (title) and optional smart-playlist data.
        write_string_mhod(w, MHOD_TITLE, &pl.name);
        write_view_settings_mhod(w);
        let mut mhod_count = 2u32;
        if pl.is_master && !entries.is_empty() {
            let members: Vec<&Track> = entries
                .iter()
                .map(|entry| &tracks[entry.track_id as usize - 1])
                .collect();
            write_library_indexes(w, &members)?;
            mhod_count += 10;
        }
        if let Some(pref) = &pl.spl_pref {
            write_splpref_mhod(w, pref);
            mhod_count += 1;
        }
        if let Some(rules) = &pl.spl_rules {
            write_splrules_mhod(w, rules);
            mhod_count += 1;
        }

        for entry in &entries {
            let mhip_start = w.pos();
            w.put_header(b"mhip");
            w.put_u32_le(76); // hdr_size
            let mhip_total_pos = w.pos();
            w.put_u32_le(0xFFFF_FFFF); // total (fill later)
            w.put_u32_le(1); // +0x0c mhod_count
            w.put_u32_le(if entry.heading.is_some() { 256 } else { 0 }); // +0x10 group flag
            w.put_u32_le(entry.group_id); // +0x14
            w.put_u32_le(entry.track_id); // +0x18
            w.put_u32_le(0); // +0x1c timestamp, always 0 in libgpod
            w.put_u32_le(entry.group_ref); // +0x20
            w.put_zeros(40); // padding to 76 bytes

            match entry.heading {
                Some(show) => write_string_mhod(w, MHOD_TITLE, show),
                None => write_mhod100(w, entry.position),
            }

            let mhip_total = (w.pos() - mhip_start) as u32;
            w.fill_u32_le_at(mhip_total_pos, mhip_total);
        }

        let mhyp_total = (w.pos() - mhyp_start) as u32;
        w.fill_u32_le_at(mhyp_total_pos, mhyp_total);
        w.fill_u32_le_at(mhyp_mhod_count_pos, mhod_count);
    }

    let _ = mhlp_start; // mhlp total is not written (no total_size field in mhlp)
    let mhsd_total = (w.pos() - mhsd_start) as u32;
    w.fill_u32_le_at(mhsd_total_pos, mhsd_total);
    Ok(())
}

// ---------------------------------------------------------------------------
// Top-level parser — mirrors parse_fimp() in itdb_itunesdb.c
// ---------------------------------------------------------------------------

fn parse_mhbd(r: &Reader<'_>) -> Result<ItunesDb> {
    // mhbd header layout (offsets from file start):
    //   +0x04  header_len   u32  — length of just the mhbd header
    //   +0x10  version      u32
    //   +0x14  mhsd_count   u32  — number of mhsd sections that follow
    //   +0x18  id           u64
    //   +0x20  platform     u16  — 1=macOS, 2=Windows
    //   +0x46  lang         u16  — e.g. 0x656e='en'
    //   +0x48  pid          u64  — library persistent ID
    //   +0x6c  tz_offset    i32
    let mhbd_hlen = r
        .u32_at(4)
        .ok_or_else(|| itunes_err("truncated mhbd header"))? as usize;
    let version = r
        .u32_at(0x10)
        .ok_or_else(|| itunes_err("missing mhbd version"))?;
    let mhsd_count = r
        .u32_at(0x14)
        .ok_or_else(|| itunes_err("missing mhsd count"))? as usize;
    let id = r
        .u64_at(0x18)
        .ok_or_else(|| itunes_err("missing mhbd id"))?;
    let platform = r.u16_at(0x20).unwrap_or(1);
    let id_0x24 = r.u64_at(0x24).unwrap_or(0);
    let lang = r.u16_at(0x46).unwrap_or(0x656e);
    let pid = r.u64_at(0x48).unwrap_or(0);
    let tz_offset = r.i32_at(0x6c).unwrap_or(0);

    // Locate mhsd sections by type (find_mhsd in the C code).
    let mhsd_1 = find_mhsd(r, 1, mhbd_hlen, mhsd_count)
        .ok_or_else(|| itunes_err("mhsd type 1 (track list) not found"))?;
    let mhsd_3 = find_mhsd(r, 3, mhbd_hlen, mhsd_count);
    let mhsd_2 = find_mhsd(r, 2, mhbd_hlen, mhsd_count);
    let mhsd_5 = find_mhsd(r, 5, mhbd_hlen, mhsd_count);
    let mhsd_9 = find_mhsd(r, 9, mhbd_hlen, mhsd_count);

    let tracks = parse_tracks(r, mhsd_1)?;

    // Type 3 (podcast-aware) takes precedence over type 2 (standard).
    let pl_mhsd = mhsd_3
        .or(mhsd_2)
        .ok_or_else(|| itunes_err("no playlist mhsd (type 2 or 3) found"))?;
    let playlists = parse_playlists(r, pl_mhsd, false)?;
    let mhsd5_playlists = match mhsd_5 {
        Some(mhsd) => parse_playlists(r, mhsd, true)?,
        None => Vec::new(),
    };

    // Parse the Genius CUID from mhsd type 9, if present.
    // Layout: mhsd header (hdr_len bytes) followed by `mhsd_total - hdr_len`
    // bytes of raw UTF-8 CUID data.  Mirrors `parse_genius_mhsd()`.
    let genius_cuid = mhsd_9.and_then(|seek| {
        let hdr_len = r.u32_at(seek + 4)? as usize;
        let total_len = r.u32_at(seek + 8)? as usize;
        let data_len = total_len.checked_sub(hdr_len)?;
        let start = seek + hdr_len;
        let bytes = r.data.get(start..start + data_len)?;
        String::from_utf8(bytes.to_vec()).ok()
    });

    Ok(ItunesDb {
        version,
        id,
        tz_offset,
        pid,
        lang,
        platform,
        genius_cuid,
        id_0x24,
        tracks,
        playlists,
        mhsd5_playlists,
        mountpoint: None,
        sysinfo: None,
        artwork_cache: ArtworkCache::default(),
        uyvy_logical_sizes: std::collections::BTreeMap::new(),
        artwork_compaction_limit: None,
        #[cfg(feature = "iphone")]
        iphone_sync_context: None,
        #[cfg(feature = "iphone")]
        iphone_sync_nest_level: 0,
    })
}

/// Return the file offset of the first `mhsd` section with the given type.
///
/// Mirrors `find_mhsd()`.  Each `mhsd` total length is at `seek+8`; the type
/// is at `seek+12`.  The first section begins right after the `mhbd` header.
fn find_mhsd(r: &Reader<'_>, section_type: u32, start: usize, count: usize) -> Option<usize> {
    let mut seek = start;
    for _ in 0..count {
        if !r.check_magic(seek, b"mhsd") {
            return None;
        }
        let total_len = r.u32_at(seek + 8)? as usize;
        let stype = r.u32_at(seek + 12)?;
        if stype == section_type {
            return Some(seek);
        }
        seek = seek.checked_add(total_len)?;
    }
    None
}

// ---------------------------------------------------------------------------
// Track parsing — mirrors parse_tracks() / get_mhit()
// ---------------------------------------------------------------------------

fn parse_tracks(r: &Reader<'_>, mhsd_seek: usize) -> Result<Vec<Track>> {
    // mhlt begins right after the mhsd header.
    let mhsd_hlen = r
        .u32_at(mhsd_seek + 4)
        .ok_or_else(|| itunes_err("truncated mhsd (tracks)"))? as usize;
    let mhlt_seek = mhsd_seek + mhsd_hlen;

    if !r.check_magic(mhlt_seek, b"mhlt") {
        return Err(itunes_err("mhlt not found after mhsd type-1 header"));
    }
    let track_count = r
        .u32_at(mhlt_seek + 8)
        .ok_or_else(|| itunes_err("truncated mhlt"))? as usize;
    let mhlt_hlen = r
        .u32_at(mhlt_seek + 4)
        .ok_or_else(|| itunes_err("truncated mhlt header"))? as usize;

    let mut seek = mhlt_seek + mhlt_hlen;
    let mut tracks = Vec::with_capacity(track_count);

    for _ in 0..track_count {
        if !r.check_magic(seek, b"mhit") {
            break; // stop gracefully on first missing/corrupt entry
        }
        match parse_mhit(r, seek) {
            Ok((track, next)) => {
                tracks.push(track);
                seek = next;
            }
            Err(_) => break,
        }
    }
    Ok(tracks)
}

/// Parse one `mhit` (track item). Returns the track and the offset of the
/// next record.
///
/// Mirrors `get_mhit()`.  Fixed fields are read from the header; string
/// fields are read from the mhod entries that immediately follow.
fn parse_mhit(r: &Reader<'_>, seek: usize) -> Result<(Track, usize)> {
    let header_len = r
        .u32_at(seek + 4)
        .ok_or_else(|| itunes_err("truncated mhit"))? as usize;
    let total_len = r
        .u32_at(seek + 8)
        .ok_or_else(|| itunes_err("truncated mhit total_len"))? as usize;

    if header_len < 0x9c {
        return Err(itunes_err(format!(
            "mhit header too short: {header_len:#x} < 0x9c"
        )));
    }

    let mhod_count = r.u32_at(seek + 12).unwrap_or(0);

    // ---- Fixed fields present in all versions (header_len >= 0x9c) ----
    let id = r.u32_at(seek + 16).unwrap_or(0);
    let visible = r.u32_at(seek + 20).unwrap_or(0) != 0;
    let filetype_marker = r.u32_at(seek + 24).unwrap_or(0);
    let type1 = r.u8_at(seek + 28).unwrap_or(0);
    let type2 = r.u8_at(seek + 29).unwrap_or(0);
    let compilation = r.u8_at(seek + 30).unwrap_or(0) != 0;
    let rating = u32::from(r.u8_at(seek + 31).unwrap_or(0));
    let time_modified = mac_to_unix(r.u32_at(seek + 32).unwrap_or(0), r.timezone_shift);
    let size = r.u32_at(seek + 36).unwrap_or(0);
    let duration_ms = r.u32_at(seek + 40).unwrap_or(0);
    let track_number = r.u32_at(seek + 44).unwrap_or(0);
    let track_count = r.u32_at(seek + 48).unwrap_or(0);
    let year = r.u32_at(seek + 52).unwrap_or(0);
    let bitrate = r.u32_at(seek + 56).unwrap_or(0);
    let sr_packed = r.u32_at(seek + 60).unwrap_or(0);
    let sample_rate = (sr_packed >> 16) as u16;
    let sample_rate_low = (sr_packed & 0xffff) as u16;
    let volume = r.i32_at(seek + 64).unwrap_or(0);
    let start_time_ms = r.u32_at(seek + 68).unwrap_or(0);
    let stop_time_ms = r.u32_at(seek + 72).unwrap_or(0);
    let sound_check = r.u32_at(seek + 76).unwrap_or(0);
    let play_count = r.u32_at(seek + 80).unwrap_or(0);
    let play_count2 = r.u32_at(seek + 84).unwrap_or(0);
    let time_played = mac_to_unix(r.u32_at(seek + 88).unwrap_or(0), r.timezone_shift);
    let disc_number = r.u32_at(seek + 92).unwrap_or(0);
    let disc_count = r.u32_at(seek + 96).unwrap_or(0);
    let drm_user_id = r.u32_at(seek + 100).unwrap_or(0);
    let time_added = mac_to_unix(r.u32_at(seek + 104).unwrap_or(0), r.timezone_shift);
    let bookmark_time_ms = r.u32_at(seek + 108).unwrap_or(0);
    let dbid = r.u64_at(seek + 112).unwrap_or(0);
    // The binary format stores 0=checked, 1=unchecked — invert for a natural bool.
    let checked = r.u8_at(seek + 120).unwrap_or(1) == 0;
    let app_rating = r.u8_at(seek + 121).unwrap_or(0);
    let bpm = r.u16_at(seek + 122).unwrap_or(0);
    let artwork_count = r.u16_at(seek + 124).unwrap_or(0);
    let unk126 = r.u16_at(seek + 126).unwrap_or(0);
    let artwork_size = r.u32_at(seek + 128).unwrap_or(0);
    let sample_rate2 = r.f32_at(seek + 136).unwrap_or(0.0);
    let time_released = mac_to_unix(r.u32_at(seek + 140).unwrap_or(0), r.timezone_shift);
    let unk144 = r.u16_at(seek + 144).unwrap_or(0);
    let explicit_flag = r.u16_at(seek + 146).unwrap_or(0);

    // ---- Extended fields (header_len >= 0xf4, iTunes 4.7.1+) ----
    let (
        skip_count,
        last_skipped,
        has_artwork,
        skip_when_shuffling,
        remember_playback_position,
        dbid2,
        lyrics_flag,
        is_movie,
        mark_unplayed,
        pregap,
        samplecount,
        postgap,
        media_type,
        season_number,
        episode_number,
    ) = if header_len >= 0xf4 {
        (
            r.u32_at(seek + 156).unwrap_or(0),
            mac_to_unix(r.u32_at(seek + 160).unwrap_or(0), r.timezone_shift),
            r.u8_at(seek + 164).unwrap_or(0),
            r.u8_at(seek + 165).unwrap_or(0) != 0,
            r.u8_at(seek + 166).unwrap_or(0) != 0,
            r.u64_at(seek + 168).unwrap_or(0),
            r.u8_at(seek + 176).unwrap_or(0) != 0,
            r.u8_at(seek + 177).unwrap_or(0) != 0,
            r.u8_at(seek + 178).unwrap_or(0) != 0,
            r.u32_at(seek + 184).unwrap_or(0),
            r.u64_at(seek + 188).unwrap_or(0),
            r.u32_at(seek + 200).unwrap_or(0),
            r.u32_at(seek + 208).unwrap_or(0),
            r.u32_at(seek + 212).unwrap_or(0),
            r.u32_at(seek + 216).unwrap_or(0),
        )
    } else {
        (
            0, 0, 0, false, false, 0, false, false, false, 0, 0, 0, 0, 0, 0,
        )
    };

    // ---- Gapless fields (header_len >= 0x148, iTunes 6+) ----
    let (gapless_data, gapless_track_flag, gapless_album_flag) = if header_len >= 0x148 {
        (
            r.u32_at(seek + 248).unwrap_or(0),
            r.u16_at(seek + 256).unwrap_or(0),
            r.u16_at(seek + 258).unwrap_or(0),
        )
    } else {
        (0, 0, 0)
    };

    // ---- Sparse-artwork link (header_len >= 0x184) ----
    let mhii_link = if header_len >= 0x184 {
        r.u32_at(seek + 352).unwrap_or(0)
    } else {
        0
    };

    // ---- Walk mhod string entries ----
    let mut mhod_seek = seek + header_len;
    let mut title = None::<String>;
    let mut ipod_path = None::<String>;
    let mut album = None::<String>;
    let mut artist = None::<String>;
    let mut album_artist = None::<String>;
    let mut composer = None::<String>;
    let mut genre = None::<String>;
    let mut filetype = None::<String>;
    let mut comment = None::<String>;
    let mut category = None::<String>;
    let mut grouping = None::<String>;
    let mut description = None::<String>;
    let mut podcasturl = None::<String>;
    let mut podcastrss = None::<String>;
    let mut subtitle = None::<String>;
    let mut tvshow = None::<String>;
    let mut tvepisode = None::<String>;
    let mut tvnetwork = None::<String>;
    let mut keywords = None::<String>;
    let mut sort_artist = None::<String>;
    let mut sort_title = None::<String>;
    let mut sort_album = None::<String>;
    let mut sort_album_artist = None::<String>;
    let mut sort_composer = None::<String>;
    let mut sort_tvshow = None::<String>;
    let mut chapterdata: Option<ChapterData> = None;

    for _ in 0..mhod_count {
        if !r.check_magic(mhod_seek, b"mhod") {
            break;
        }
        let Some(mhod_total) = r.u32_at(mhod_seek + 8).map(|v| v as usize) else {
            break;
        };
        let mhod_type = r.u32_at(mhod_seek + 12).unwrap_or(0);
        let mhod_hlen = r.u32_at(mhod_seek + 4).unwrap_or(0) as usize;

        match mhod_type {
            MHOD_CHAPTERDATA => {
                chapterdata = extract_chapter_data(r, mhod_seek + mhod_hlen);
            }
            MHOD_PODCASTURL | MHOD_PODCASTRSS => {
                // Podcast URLs are raw UTF-8 with no length-prefix header fields.
                let start = mhod_seek + mhod_hlen;
                let byte_len = mhod_total.saturating_sub(mhod_hlen);
                let s = r
                    .data
                    .get(start..start + byte_len)
                    .and_then(|b| std::str::from_utf8(b).ok())
                    .map(str::to_owned);
                match mhod_type {
                    MHOD_PODCASTURL => podcasturl = s,
                    _ => podcastrss = s,
                }
            }
            MHOD_TITLE
            | MHOD_PATH
            | MHOD_ALBUM
            | MHOD_ARTIST
            | MHOD_GENRE
            | MHOD_FILETYPE
            | MHOD_COMMENT
            | MHOD_CATEGORY
            | MHOD_COMPOSER
            | MHOD_GROUPING
            | MHOD_DESCRIPTION
            | MHOD_SUBTITLE
            | MHOD_TVSHOW
            | MHOD_TVEPISODE
            | MHOD_TVNETWORK
            | MHOD_ALBUMARTIST
            | MHOD_KEYWORDS
            | MHOD_SORT_ARTIST
            | MHOD_SORT_TITLE
            | MHOD_SORT_ALBUM
            | MHOD_SORT_ALBUMARTIST
            | MHOD_SORT_COMPOSER
            | MHOD_SORT_TVSHOW => {
                let s = extract_mhod_string(r, mhod_seek, mhod_hlen);
                match mhod_type {
                    MHOD_TITLE => title = s,
                    MHOD_PATH => ipod_path = s,
                    MHOD_ALBUM => album = s,
                    MHOD_ARTIST => artist = s,
                    MHOD_GENRE => genre = s,
                    MHOD_FILETYPE => filetype = s,
                    MHOD_COMMENT => comment = s,
                    MHOD_CATEGORY => category = s,
                    MHOD_COMPOSER => composer = s,
                    MHOD_GROUPING => grouping = s,
                    MHOD_DESCRIPTION => description = s,
                    MHOD_SUBTITLE => subtitle = s,
                    MHOD_TVSHOW => tvshow = s,
                    MHOD_TVEPISODE => tvepisode = s,
                    MHOD_TVNETWORK => tvnetwork = s,
                    MHOD_ALBUMARTIST => album_artist = s,
                    MHOD_KEYWORDS => keywords = s,
                    MHOD_SORT_ARTIST => sort_artist = s,
                    MHOD_SORT_TITLE => sort_title = s,
                    MHOD_SORT_ALBUM => sort_album = s,
                    MHOD_SORT_ALBUMARTIST => sort_album_artist = s,
                    MHOD_SORT_COMPOSER => sort_composer = s,
                    MHOD_SORT_TVSHOW => sort_tvshow = s,
                    _ => {}
                }
            }
            _ => {}
        }

        mhod_seek += mhod_total;
    }

    let track = Track {
        id,
        type1,
        type2,
        sample_rate_low,
        title,
        ipod_path,
        album,
        artist,
        album_artist,
        composer,
        genre,
        filetype,
        comment,
        category,
        grouping,
        description,
        podcasturl,
        podcastrss,
        subtitle,
        tvshow,
        tvepisode,
        tvnetwork,
        keywords,
        sort_artist,
        sort_title,
        sort_album,
        sort_album_artist,
        sort_composer,
        sort_tvshow,
        size,
        duration_ms,
        track_number,
        track_count,
        disc_number,
        disc_count,
        year,
        bitrate,
        sample_rate,
        volume,
        start_time_ms,
        stop_time_ms,
        sound_check,
        play_count,
        play_count2,
        time_modified,
        time_played,
        time_added,
        bookmark_time_ms,
        dbid,
        checked,
        rating,
        app_rating,
        bpm,
        artwork_count,
        unk126,
        artwork_size,
        artwork_id: 0,
        pending_artwork: None,
        pending_artwork_timestamp: None,
        sample_rate2,
        time_released,
        unk144,
        explicit_flag,
        compilation,
        visible,
        drm_user_id,
        filetype_marker,
        skip_count,
        last_skipped,
        has_artwork,
        skip_when_shuffling,
        remember_playback_position,
        dbid2,
        lyrics_flag,
        is_movie,
        mark_unplayed,
        pregap,
        samplecount,
        postgap,
        media_type,
        season_number,
        episode_number,
        gapless_data,
        gapless_track_flag,
        gapless_album_flag,
        mhii_link,
        chapterdata,
        recent_playcount: 0,
        recent_skipcount: 0,
        transferred: true,
    };

    let next = seek
        .checked_add(total_len)
        .ok_or_else(|| itunes_err("mhit total_len overflow"))?;
    Ok((track, next))
}

/// Decode the string payload of a standard string-type MHOD.
///
/// The payload immediately follows the MHOD header at `mhod_seek + mhod_hlen`
/// and contains:
/// - u32  string_type  (0x02 = UTF-8, otherwise UTF-16 LE)
/// - u32  byte_length
/// - 8 bytes of padding
/// - `byte_length` bytes of string data
///
/// Mirrors `extract_mhod_string()` in the C code.  UTF-16 strings are always
/// stored in little-endian byte order regardless of the file endianness.
fn extract_mhod_string(r: &Reader<'_>, mhod_seek: usize, mhod_hlen: usize) -> Option<String> {
    let base = mhod_seek + mhod_hlen;
    let string_type = r.u32_at(base)?;
    let byte_len = r.u32_at(base + 4)? as usize;
    let str_start = base + 16;
    let bytes = r.data.get(str_start..str_start + byte_len)?;
    if string_type == 0x02 {
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    } else {
        // UTF-16 LE — always LE regardless of the file endianness flag.
        if bytes.len() % 2 != 0 {
            return None;
        }
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&u16s).ok()
    }
}

// ---------------------------------------------------------------------------
// Smart playlist parsing helpers
// ---------------------------------------------------------------------------

/// Parse an MHOD_SPLPREF (type 50) payload into an `SplPref`.
///
/// `base` is the byte offset of the first payload byte (after the MHOD header).
/// Layout (all LE bytes, no endian flip for SPL pref):
///   +0  liveupdate        u8
///   +1  checkrules        u8
///   +2  checklimits       u8
///   +3  limittype         u8
///   +4  limitsort         u8 (raw; high bit set via +13)
///   +8  limitvalue        u32 LE
///   +12 matchcheckedonly  u8
///   +13 limitsort_opposite flag: if non-zero, set high bit of limitsort
fn parse_splpref(r: &Reader<'_>, base: usize) -> Option<SplPref> {
    if r.data.len() < base + 14 {
        return None;
    }
    let live_update = r.u8_at(base)? != 0;
    let check_rules = r.u8_at(base + 1)? != 0;
    let check_limits = r.u8_at(base + 2)? != 0;
    let limit_type = LimitType::from_u8(r.u8_at(base + 3)?);
    let mut limitsort_raw = r.u8_at(base + 4)? as u32;
    let limit_value = r.u32_at(base + 8)?;
    let match_checked_only = r.u8_at(base + 12)? != 0;
    let opposite = r.u8_at(base + 13)?;
    if opposite != 0 {
        limitsort_raw |= 0x80000000;
    }
    Some(SplPref {
        live_update,
        check_rules,
        check_limits,
        limit_type,
        limit_sort: LimitSort::from_u32(limitsort_raw),
        limit_value,
        match_checked_only,
    })
}

/// Whether `action` on a DATE field should convert `fromvalue`/`tovalue` from
/// Mac epoch to Unix epoch.  Matches the `at == ITDB_SPLAT_DATE ||
/// at == ITDB_SPLAT_RANGE_DATE` check in `get_mhod`.
fn spl_date_needs_conversion(action: u32) -> bool {
    matches!(
        action,
        // IS_INT, IS_NOT_INT, IS_GREATER_THAN, IS_NOT_GREATER_THAN,
        // IS_LESS_THAN, IS_NOT_LESS_THAN → ITDB_SPLAT_DATE
        0x0000_0001
            | 0x0200_0001
            | 0x0000_0010
            | 0x0200_0010
            | 0x0000_0040
            | 0x0200_0040
            // IS_IN_THE_RANGE, IS_NOT_IN_THE_RANGE → ITDB_SPLAT_RANGE_DATE
            | 0x0000_0100
            | 0x0200_0100
    )
}

/// Parse an MHOD_SPLRULES (type 51) payload into an `SplRules`.
///
/// `base` is the byte offset of the first byte after the MHOD header.
/// The block begins with a big-endian `SLst` magic and header.
/// All integer fields in the SLst block and per-rule records are big-endian,
/// matching the note in `get_mhod()`: "for some reason the SLst part is the
/// only part of the iTunesDB with big-endian encoding".
fn parse_splrules(r: &Reader<'_>, base: usize) -> Option<SplRules> {
    // SLst header: magic at base+0, unk004 at base+4, numrules at base+8,
    // match_operator at base+12.  Total header size is hardcoded at 136 bytes.
    if !r.raw_magic_at(base, b"SLst") {
        return None;
    }
    if r.data.len() < base + 136 {
        return None;
    }
    let unk004 = r.u32_be_at(base + 4)?;
    let numrules = r.u32_be_at(base + 8)? as usize;
    let match_operator = SplMatch::from_u32(r.u32_be_at(base + 12)?);

    let mut seek = base + 136; // hardcoded SLst header size from C code
    let mut rules = Vec::with_capacity(numrules);

    for _ in 0..numrules {
        if r.data.len() < seek + 56 {
            break;
        }
        let field = SplField(r.u32_be_at(seek)?);
        let action = SplAction(r.u32_be_at(seek + 4)?);
        // Skip 44 bytes of per-rule padding, then read the length field.
        seek += 52;
        if r.data.len() < seek + 4 {
            break;
        }
        let length = r.u32_be_at(seek)? as usize;
        let payload_base = seek + 4;

        let ft = field.field_type();
        let value = match ft {
            SplFieldType::String => {
                if r.data.len() < payload_base + length {
                    seek += length + 4;
                    continue;
                }
                let raw = r.data.get(payload_base..payload_base + length)?;
                // String data is big-endian UTF-16, matching fixup_big_utf16.
                if raw.len() % 2 != 0 {
                    seek += length + 4;
                    continue;
                }
                let u16s: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                let s = String::from_utf16(&u16s).unwrap_or_default();
                SplRuleValue::String(s)
            }
            _ => {
                // All non-string types use the fixed-size numeric block.
                // unk068 ends at payload_base+67, so we need 68 bytes from payload_base.
                // Mirrors check_seek(cts, seek, 72) in the C code where seek is 4 bytes
                // before payload_base.
                if r.data.len() < payload_base + 68 {
                    seek += length + 4;
                    continue;
                }
                let mut fromvalue = r.u64_be_at(payload_base)?;
                let fromdate = r.i64_be_at(payload_base + 8)?;
                let fromunits = r.u64_be_at(payload_base + 16)?;
                let mut tovalue = r.u64_be_at(payload_base + 24)?;
                let todate = r.i64_be_at(payload_base + 32)?;
                let tounits = r.u64_be_at(payload_base + 40)?;
                let unk052 = r.u32_be_at(payload_base + 48)?;
                let unk056 = r.u32_be_at(payload_base + 52)?;
                let unk060 = r.u32_be_at(payload_base + 56)?;
                let unk064 = r.u32_be_at(payload_base + 60)?;
                let unk068 = r.u32_be_at(payload_base + 64)?;

                // For DATE fields with absolute-date action types, convert
                // fromvalue/tovalue from Mac epoch to Unix epoch.
                if ft == SplFieldType::Date && spl_date_needs_conversion(action.0) {
                    fromvalue = mac_to_unix(fromvalue as u32, r.timezone_shift) as u64;
                    tovalue = mac_to_unix(tovalue as u32, r.timezone_shift) as u64;
                }

                SplRuleValue::Numeric {
                    fromvalue,
                    fromdate,
                    fromunits,
                    tovalue,
                    todate,
                    tounits,
                    unk052,
                    unk056,
                    unk060,
                    unk064,
                    unk068,
                }
            }
        };

        rules.push(SplRule {
            field,
            action,
            value,
        });
        seek += length + 4;
    }

    Some(SplRules {
        unk004,
        match_operator,
        rules,
    })
}

// ---------------------------------------------------------------------------
// Playlist parsing — mirrors parse_playlists() / get_playlist() / get_mhip()
// ---------------------------------------------------------------------------

fn parse_playlists(r: &Reader<'_>, mhsd_seek: usize, is_mhsd5: bool) -> Result<Vec<Playlist>> {
    let mhsd_hlen = r
        .u32_at(mhsd_seek + 4)
        .ok_or_else(|| itunes_err("truncated mhsd (playlists)"))? as usize;
    let mhlp_seek = mhsd_seek + mhsd_hlen;

    if !r.check_magic(mhlp_seek, b"mhlp") {
        return Err(itunes_err("mhlp not found after mhsd playlist header"));
    }
    let playlist_count = r
        .u32_at(mhlp_seek + 8)
        .ok_or_else(|| itunes_err("truncated mhlp"))? as usize;
    let mhlp_hlen = r
        .u32_at(mhlp_seek + 4)
        .ok_or_else(|| itunes_err("truncated mhlp header"))? as usize;

    let mut seek = mhlp_seek + mhlp_hlen;
    let mut playlists = Vec::with_capacity(playlist_count);

    for _ in 0..playlist_count {
        if !r.check_magic(seek, b"mhyp") {
            break;
        }
        match parse_mhyp(r, seek, is_mhsd5) {
            Ok((pl, next)) => {
                playlists.push(pl);
                seek = next;
            }
            Err(_) => break,
        }
    }
    Ok(playlists)
}

/// Parse one `mhyp` (playlist). Returns the playlist and the offset past it.
///
/// Mirrors `get_playlist()`.
fn parse_mhyp(r: &Reader<'_>, seek: usize, is_mhsd5: bool) -> Result<(Playlist, usize)> {
    let header_len = r
        .u32_at(seek + 4)
        .ok_or_else(|| itunes_err("truncated mhyp"))? as usize;
    let total_len = r
        .u32_at(seek + 8)
        .ok_or_else(|| itunes_err("truncated mhyp total"))? as usize;

    if header_len < 48 {
        return Err(itunes_err(format!(
            "mhyp header too short: {header_len:#x} < 0x30"
        )));
    }

    let mhod_num = r.u32_at(seek + 12).unwrap_or(0) as usize;
    let mhip_count = r.u32_at(seek + 16).unwrap_or(0) as usize;
    // offset 20: type byte — 1 = master playlist (ITDB_PL_TYPE_MPL)
    let pl_type = r.u8_at(seek + 20).unwrap_or(0);
    let timestamp = mac_to_unix(r.u32_at(seek + 24).unwrap_or(0), r.timezone_shift);
    let id = r.u64_at(seek + 28).unwrap_or(0);
    // offset 42: podcast flag — 1 = Podcasts playlist (ITDB_PL_FLAG_PODCASTS)
    let podcast_flag = r.u16_at(seek + 42).unwrap_or(0);
    let sort_order = r.u32_at(seek + 44).unwrap_or(0);
    let mhsd5_type = if is_mhsd5 && header_len >= 0x6c {
        Some(r.u16_at(seek + 0x50).unwrap_or(0))
    } else {
        None
    };

    // Walk mhod entries to extract the playlist name and optional SPL data.
    let mut mhod_seek = seek + header_len;
    let mut name: Option<String> = None;
    let mut spl_pref: Option<SplPref> = None;
    let mut spl_rules: Option<SplRules> = None;

    for _ in 0..mhod_num {
        if !r.check_magic(mhod_seek, b"mhod") {
            break;
        }
        let Some(mhod_total) = r.u32_at(mhod_seek + 8).map(|v| v as usize) else {
            break;
        };
        let mhod_type = r.u32_at(mhod_seek + 12).unwrap_or(0);
        let mhod_hlen = r.u32_at(mhod_seek + 4).unwrap_or(0) as usize;

        match mhod_type {
            MHOD_TITLE if name.is_none() => {
                name = extract_mhod_string(r, mhod_seek, mhod_hlen);
            }
            MHOD_SPLPREF => {
                spl_pref = parse_splpref(r, mhod_seek + mhod_hlen);
            }
            MHOD_SPLRULES => {
                spl_rules = parse_splrules(r, mhod_seek + mhod_hlen);
            }
            _ => {}
        }
        mhod_seek += mhod_total;
    }
    let is_spl = spl_pref.is_some() || spl_rules.is_some();

    // mhod_seek now points to the first mhip entry.
    let mut mhip_seek = mhod_seek;
    // Collect (track_id, playlist_position) pairs from mhip entries.
    let mut track_positions: Vec<(u32, u32)> = Vec::with_capacity(mhip_count);

    for _ in 0..mhip_count {
        if !r.check_magic(mhip_seek, b"mhip") {
            break;
        }
        match parse_mhip(r, mhip_seek) {
            Ok((track_id, pos, next)) => {
                // The heading of a podcast show is an entry without a track.
                if track_id != 0 {
                    track_positions.push((track_id, pos));
                }
                mhip_seek = next;
            }
            Err(_) => break,
        }
    }

    // Sort ascending by playlist position, matching libgpod's sort+prepend idiom.
    track_positions.sort_by_key(|&(_, pos)| pos);
    let track_ids: Vec<u32> = track_positions.into_iter().map(|(id, _)| id).collect();

    let pl_name = name.unwrap_or_else(|| {
        if pl_type == 1 {
            "Master-PL".to_owned()
        } else if podcast_flag == 1 {
            "Podcasts".to_owned()
        } else {
            "Playlist".to_owned()
        }
    });

    let playlist = Playlist {
        id,
        name: pl_name,
        is_master: pl_type == 1,
        is_podcast: podcast_flag == 1,
        sort_order,
        timestamp,
        track_ids,
        is_spl,
        spl_pref,
        spl_rules,
        mhsd5_type,
    };

    let next = seek
        .checked_add(total_len)
        .ok_or_else(|| itunes_err("mhyp total_len overflow"))?;
    Ok((playlist, next))
}

/// Parse one `mhip` (playlist track reference).
///
/// Returns `(track_id, playlist_position, next_seek)`.
///
/// Mirrors `get_mhip()`.  The track ID is in the mhip fixed header at
/// offset 24; the playlist position comes from an attached mhod of type 100.
///
/// Handles the old iTunes ≤4.7 bug where `mhip_total_len == mhip_header_len`
/// by computing the true end from the mhod extents.
fn parse_mhip(r: &Reader<'_>, seek: usize) -> Result<(u32, u32, usize)> {
    let header_len = r
        .u32_at(seek + 4)
        .ok_or_else(|| itunes_err("truncated mhip"))? as usize;
    let total_len = r
        .u32_at(seek + 8)
        .ok_or_else(|| itunes_err("truncated mhip total"))? as usize;
    let mhod_count = r.u32_at(seek + 12).unwrap_or(0) as usize;

    if header_len < 36 {
        return Err(itunes_err(format!(
            "mhip header too short: {header_len:#x} < 0x24"
        )));
    }

    let track_id = r.u32_at(seek + 24).unwrap_or(0);

    // Scan for the MHOD_PLAYLIST_POS (type 100) mhod, which holds the
    // position of this track within the playlist.
    let mut mhod_seek = seek + header_len;
    let mut position: u32 = 0;
    let mut mhods_end = mhod_seek;

    for _ in 0..mhod_count {
        if !r.check_magic(mhod_seek, b"mhod") {
            break;
        }
        let Some(mhod_total) = r.u32_at(mhod_seek + 8).map(|v| v as usize) else {
            break;
        };
        let mhod_type = r.u32_at(mhod_seek + 12).unwrap_or(0);
        if mhod_type == MHOD_PLAYLIST_POS {
            position = r.u32_at(mhod_seek + 24).unwrap_or(0);
        }
        mhod_seek += mhod_total;
        mhods_end = mhod_seek;
    }

    // Workaround for the iTunes ≤4.7 bug: when total_len == header_len the
    // recorded total does not account for mhod children.  Use the computed end.
    let next = if total_len == header_len && mhod_count > 0 {
        mhods_end
    } else {
        seek.checked_add(total_len)
            .ok_or_else(|| itunes_err("mhip total_len overflow"))?
    };

    Ok((track_id, position, next))
}

// ---------------------------------------------------------------------------
// Chapter data extraction — mirrors the MHOD_ID_CHAPTERDATA case in get_mhod()
// ---------------------------------------------------------------------------

/// Extract chapter data from the payload of an MHOD type-17 entry.
///
/// `payload_base` is the byte offset of the first byte after the standard MHOD
/// header (i.e. `mhod_seek + mhod_hlen`).
///
/// The atom hierarchy is:
/// ```text
/// payload_base:
///   +0x00  unk024  u32 LE
///   +0x04  unk028  u32 LE
///   +0x08  unk032  u32 LE
///   +0x0c  "sean" container (big-endian QuickTime atoms):
///            +0x00  total_len  u32 BE
///            +0x04  "sean"
///            +0x0c  child_count  u32 BE  (chapters + 1 for "hedr")
///            +0x14  first child atom
///              each "chap" atom:
///                +0x00  total_len  u32 BE
///                +0x04  "chap"
///                +0x08  startpos   u32 BE  (milliseconds)
///                +0x0c  children   u32 BE
///                +0x14  first child atom
///                  each child:
///                    +0x00  childlength  u32 BE
///                    +0x04  child magic
///                    if "name":
///                      +0x14  name_length  u16 BE  (UTF-16 code unit count)
///                      +0x16  UTF-16 BE string
/// ```
///
/// Strings are big-endian UTF-16, matching `fixup_big_utf16` in the C code.
fn extract_chapter_data(r: &Reader<'_>, payload_base: usize) -> Option<ChapterData> {
    let sean_base = payload_base + 12; // skip unk024/unk028/unk032

    if !r.raw_magic_at(sean_base + 4, b"sean") {
        return None;
    }

    // child_count includes the "hedr" atom; subtract 1 for actual chapters.
    let numchapters = r.u32_be_at(sean_base + 12)?.saturating_sub(1) as usize;
    let mut seek = sean_base + 20;
    let mut cd = ChapterData::new();

    for _ in 0..numchapters {
        if !r.raw_magic_at(seek + 4, b"chap") {
            break;
        }
        let startpos = r.u32_be_at(seek + 8)?;
        let children = r.u32_be_at(seek + 12)? as usize;
        seek += 20;

        let mut chapter_title: Option<String> = None;
        for _ in 0..children {
            let childlength = r.u32_be_at(seek)? as usize;
            if childlength == 0 {
                break; // guard against malformed data
            }
            if chapter_title.is_none() && r.raw_magic_at(seek + 4, b"name") {
                let name_units = r.u16_be_at(seek + 20)? as usize;
                let str_start = seek + 22;
                if let Some(bytes) = r.data.get(str_start..str_start + name_units * 2) {
                    // Strings in chapter atoms are big-endian UTF-16.
                    let u16s: Vec<u16> = bytes
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    chapter_title = String::from_utf16(&u16s).ok();
                }
            }
            seek += childlength;
        }

        if let Some(title) = chapter_title {
            cd.add_chapter(startpos, title);
        }
    }

    if cd.is_empty() {
        None
    } else {
        Some(cd)
    }
}

// ---------------------------------------------------------------------------
// init_ipod — mirrors itdb_init_ipod / itdb_create_directories
// ---------------------------------------------------------------------------

/// Initialise an iPod from scratch: create the required directory tree, write
/// a blank iTunesDB (and iTunesSD for shuffles), and persist `ModelNumStr` in
/// the flat SysInfo file when a model number is supplied.
///
/// Mirrors `itdb_init_ipod()` in `itdb_itunesdb.c`.  The caller does **not**
/// need to free anything; all state is dropped on return.
///
/// * `mountpoint` — root of the mounted iPod volume.
/// * `model_number` — optional model number string (e.g. `"MA450"`), used to
///   set `ModelNumStr` in `SysInfo` and to determine the correct number of
///   `Fnn` music directories.  Pass `None` to skip model detection.
/// * `ipod_name` — display name of the iPod.  Falls back to `"iPod"` when
///   `None`.
pub fn init_ipod(
    mountpoint: &Path,
    model_number: Option<&str>,
    ipod_name: Option<&str>,
) -> crate::Result<()> {
    let mut db = ItunesDb::new();
    db.set_mountpoint(Some(mountpoint.to_path_buf()));

    if let Some(model) = model_number {
        let mut si = db.sysinfo.take().unwrap_or_default();
        si.set("ModelNumStr", Some(model));
        db.sysinfo = Some(si);
    }

    create_directories(mountpoint, db.sysinfo.as_ref())?;

    let name = ipod_name.unwrap_or("iPod");
    let mut mpl = Playlist::new(name, false);
    mpl.set_mpl();
    db.add_playlist(mpl, None);

    // Write iTunesDB only when it does not already exist.
    if crate::paths::get_itunesdb_path(mountpoint).is_none() {
        db.write_to_mountpoint()?;
    }

    // Write iTunesSD for shuffles or when the model is unknown.
    let model_str = db
        .sysinfo
        .as_ref()
        .and_then(|s| s.get("ModelNumStr"))
        .map(|s| s.to_owned());
    let info = crate::ipod_info::resolve_ipod_info(None, model_str.as_deref());
    let caps = crate::device::DeviceCapabilities::new(info.generation);
    if (model_number.is_none() || caps.is_shuffle())
        && crate::paths::get_itunessd_path(mountpoint).is_none()
    {
        // Use shadow-DB v1 (2G format) for Shuffle1/2; newer shuffles use v2.
        let is_2g = caps.shadow_db_version() == crate::device::ShadowDbVersion::V1;
        db.write_shuffle_to_mountpoint(is_2g)?;
    }

    Ok(())
}

/// Create the standard iPod directory tree under `mountpoint`.
///
/// Mirrors `itdb_create_directories()` in `itdb_itunesdb.c`.  All directories
/// are created with mode `0o777` (subject to the process umask).  Existing
/// directories are left untouched.
///
/// `sysinfo` is used to resolve the device model for capability checks
/// (`supports_artwork`, `supports_photo`, `is_shuffle`, `is_iphone_family`)
/// and to determine the music subdirectory count (`musicdirs`).  Pass `None`
/// to assume an unknown model (creates Artwork, Photos, 20 or 50 music dirs
/// according to filesystem capacity, and Calendars/Contacts/Notes).
fn create_directories(
    mountpoint: &Path,
    sysinfo: Option<&crate::device::FlatSysInfo>,
) -> crate::Result<()> {
    use std::fs;

    // Resolve or construct the control directory.
    let control_dir = crate::paths::get_control_dir(mountpoint)
        .unwrap_or_else(|| mountpoint.join("iPod_Control"));
    if !control_dir.exists() {
        fs::create_dir_all(&control_dir)?;
    }

    // Music and iTunes sub-directories.
    let music_dir = control_dir.join("Music");
    if !music_dir.exists() {
        fs::create_dir(&music_dir)?;
    }
    let itunes_dir = control_dir.join("iTunes");
    if !itunes_dir.exists() {
        fs::create_dir(&itunes_dir)?;
    }

    // Determine capabilities from the sysinfo model string.
    let model_str = sysinfo
        .and_then(|s| s.get("ModelNumStr"))
        .map(|s| s.to_owned());
    let info = crate::ipod_info::resolve_ipod_info(None, model_str.as_deref());
    let caps = crate::device::DeviceCapabilities::new(info.generation);

    // Artwork directory — for devices that support it and when the model is
    // unknown/invalid (mirrors C's `info->ipod_model == ITDB_IPOD_MODEL_UNKNOWN`
    // check; Rust's resolve_ipod_info returns Invalid rather than Unknown when
    // no model string is supplied, so we cover both variants).
    let model_undetermined = matches!(
        info.model,
        crate::ipod_info::IpodModel::Unknown | crate::ipod_info::IpodModel::Invalid
    );
    if caps.supports_artwork() || model_undetermined {
        let artwork_dir = control_dir.join("Artwork");
        if !artwork_dir.exists() {
            fs::create_dir(&artwork_dir)?;
        }
    }

    // Photos/Thumbs — for devices that support photos and for unknown models.
    if caps.supports_photo() || model_undetermined {
        let thumbs_dir = mountpoint.join("Photos").join("Thumbs");
        if !thumbs_dir.exists() {
            fs::create_dir_all(&thumbs_dir)?;
        }
    }

    let capacity = if info.musicdirs == 0 {
        crate::storage::storage_info(mountpoint)
            .ok()
            .map(|info| info.capacity)
    } else {
        None
    };
    let dirnum = music_directory_count(info.musicdirs, capacity);
    for i in 0..dirnum {
        let dir = music_dir.join(format!("F{i:02}"));
        if !dir.exists() {
            fs::create_dir(&dir)?;
        }
    }

    // Calendars, Contacts, Notes — only for non-iPhone, non-shuffle devices.
    if !caps.is_iphone_family() && !caps.is_shuffle() {
        for name in &["Calendars", "Contacts", "Notes"] {
            let dir = mountpoint.join(name);
            if !dir.exists() {
                fs::create_dir(&dir)?;
            }
        }
    }

    // Device sub-directory.
    let device_dir = control_dir.join("Device");
    if !device_dir.exists() {
        fs::create_dir(&device_dir)?;
    }

    // Write the flat SysInfo file if a ModelNumStr has been set.
    if let Some(si) = sysinfo {
        if si.get("ModelNumStr").is_some() {
            si.write(mountpoint)?;
        }
    }

    Ok(())
}

fn music_directory_count(model_count: u16, capacity: Option<u64>) -> u16 {
    if model_count != 0 {
        model_count
    } else if capacity.is_some_and(|bytes| bytes >= 20 * 1024 * 1024 * 1024) {
        50
    } else {
        20
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artworkdb_blocks_writes_until_failed_rollback_is_recovered() {
        verify_artwork_recovery_after_failed_rollback(false);
    }

    #[test]
    fn artworkdb_recovers_compressed_device_after_failed_rollback() {
        verify_artwork_recovery_after_failed_rollback(true);
    }

    fn verify_artwork_recovery_after_failed_rollback(compressed: bool) {
        use crate::device::{fallback_photo_formats, DeviceCapabilities};
        use crate::image::{IthmbBuilder, IthmbKind, OwnedThumbnailPixels, PixelLayout};
        use std::fs::{self, File};
        use std::io::{Read, Seek, SeekFrom, Write};

        const LIMIT: u64 = 256_000_000;
        const SLOT: usize = 8192;
        let format = fallback_photo_formats(crate::IpodGeneration::Touch1)
            .iter()
            .find(|format| format.format_id == 3004)
            .unwrap();
        // Use the same padded geometry as the upstream PhotoDB fixture to
        // exercise ArtworkDB staging with a synthetic device profile.
        let sysinfo = crate::SysInfoProperties {
            artwork_formats: vec![format.clone()],
            supports_sparse_artwork: true,
            ..Default::default()
        };
        let caps = DeviceCapabilities::with_sysinfo(crate::IpodGeneration::Unknown, &sysinfo);
        let root = tempdir_fixture();
        let control = root.path().join("iPod_Control");
        let artwork_dir = control.join("Artwork");
        let itunes = control.join("iTunes");
        fs::create_dir_all(&artwork_dir).unwrap();
        fs::create_dir_all(&itunes).unwrap();
        let first = artwork_dir.join("F3004_1.ithmb");
        let rollover = artwork_dir.join("F3004_2.ithmb");
        let obsolete = artwork_dir.join("F3004_3.ithmb");
        let mut first_file = File::create(&first).unwrap();
        first_file.set_len(LIMIT).unwrap();
        let mut rollover_file = File::create(&rollover).unwrap();
        let mut obsolete_file = File::create(&obsolete).unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(root.path().to_owned());
        let mut photos = Vec::new();
        let mut original_slots = Vec::new();
        for (index, (file_index, offset, color, marker)) in [
            (1, 0, [255, 0, 0], 0x11),
            (1, LIMIT - SLOT as u64, [0, 255, 0], 0xa5),
            (2, 0, [0, 0, 255], 0x5a),
            (3, 0, [255, 255, 0], 0x3c),
        ]
        .into_iter()
        .enumerate()
        {
            let mut builder =
                IthmbBuilder::new(format.clone(), file_index, IthmbKind::Artwork).unwrap();
            let pixels = OwnedThumbnailPixels {
                pixels: color.to_vec(),
                width: 1,
                height: 1,
                layout: PixelLayout::Rgb,
            };
            let mut item = builder.push(&pixels.as_view()).unwrap();
            item.offset = offset as u32;
            let mut slot = builder.into_bytes();
            assert_eq!(slot.len(), SLOT);
            assert_eq!(item.size, 6160);
            slot[item.size as usize..].fill(marker);
            let file = match file_index {
                1 => &mut first_file,
                2 => &mut rollover_file,
                _ => &mut obsolete_file,
            };
            file.seek(SeekFrom::Start(offset)).unwrap();
            file.write_all(&slot).unwrap();
            original_slots.push(slot);
            let id = 64 + index as u32;
            let dbid = 101 + index as u64;
            photos.push(crate::Artwork {
                id,
                dbid,
                thumbnail: Some(crate::Thumb::Ipod {
                    items: vec![item],
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.add_track(
                Track {
                    dbid,
                    has_artwork: 1,
                    artwork_id: id,
                    mhii_link: id,
                    ipod_path: Some(format!(":iPod_Control:Music:F00:Song{index}.mp3")),
                    ..Default::default()
                },
                None,
                false,
            );
        }
        drop(first_file);
        drop(rollover_file);
        drop(obsolete_file);
        if compressed {
            let mut playlist = Playlist::new("Device", false);
            playlist.is_master = true;
            playlist.track_ids = db.tracks.iter().map(|track| track.id).collect();
            db.playlists.push(playlist);
        }
        let artwork_path = artwork_dir.join("ArtworkDB");
        fs::write(
            &artwork_path,
            crate::serialize_artwork_db(&photos, std::slice::from_ref(format)).unwrap(),
        )
        .unwrap();
        let stage_music = |stage: &Path, db: &ItunesDb| {
            if compressed {
                crate::sqlite::create_compressed_device_stage(
                    stage,
                    db,
                    crate::device::ChecksumType::HashAb,
                    "00112233445566778899aabbccddeeff00112233",
                    None,
                    &[],
                    false,
                    str::cmp,
                )
                .unwrap();
            } else {
                db.write_file(&stage.join("iTunesDB")).unwrap();
                fs::write(stage.join("iTunesSD"), b"staged shuffle companion").unwrap();
            }
        };
        let itunes_path = if compressed {
            let stage = itunes.join("original-music");
            fs::create_dir(&stage).unwrap();
            stage_music(&stage, &db);
            crate::sqlite::install_staged_device_write(&stage, &itunes).unwrap();
            fs::remove_dir(stage).unwrap();
            let mut fallback = db.clone();
            fallback.tracks[0].mhii_link = 999;
            fallback.tracks[0].title = Some("Legacy catalog".into());
            fallback.write_file(&itunes.join("iTunesDB")).unwrap();
            itunes.join("iTunesCDB")
        } else {
            let path = itunes.join("iTunesDB");
            db.write_file(&path).unwrap();
            path
        };
        let library = itunes.join(crate::sqlite::COMPANION_DIRECTORY);
        let mut companions = Vec::new();
        if compressed {
            companions.extend(
                crate::sqlite::COMPANION_FILES
                    .into_iter()
                    .chain([crate::sqlite::LOCATIONS_CHECKPOINT])
                    .map(|name| library.join(name)),
            );
            companions.push(itunes.join("iTunesDB"));
        } else {
            let path = itunes.join("iTunesSD");
            fs::write(&path, b"old shuffle companion").unwrap();
            companions.push(path);
        }
        let companions: Vec<_> = companions
            .into_iter()
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                (path, bytes)
            })
            .collect();
        let original_itunes = fs::read(&itunes_path).unwrap();
        let original_artwork = fs::read(&artwork_path).unwrap();
        db.tracks[0].remove_thumbnails();
        db.tracks[3].remove_thumbnails();
        let prepare = |stage: &Path| {
            let (prepared, artwork) = db
                .prepare_pending_artwork(root.path(), &caps, 0)
                .unwrap()
                .unwrap();
            stage_music(stage, &prepared);
            artwork.stage(&stage.join("artwork")).unwrap();
            artwork
        };
        let assert_original_files = || {
            assert_eq!(fs::read(&itunes_path).unwrap(), original_itunes);
            assert_eq!(fs::read(&artwork_path).unwrap(), original_artwork);
            for (path, expected) in &companions {
                assert_eq!(&fs::read(path).unwrap(), expected);
            }
            assert!(!artwork_dir.join("F3004_4.ithmb").exists());
            assert_eq!(fs::metadata(&first).unwrap().len(), LIMIT);
            assert_eq!(fs::metadata(&rollover).unwrap().len(), SLOT as u64);
            assert_eq!(fs::metadata(&obsolete).unwrap().len(), SLOT as u64);

            let restored = crate::parse_photo_db(&fs::read(&artwork_path).unwrap()).unwrap();
            let reopened = ItunesDb::parse_from_mountpoint(root.path()).unwrap();
            assert_eq!(
                reopened
                    .tracks
                    .iter()
                    .map(|track| track.artwork_id)
                    .collect::<Vec<_>>(),
                [64, 65, 66, 67]
            );
            assert_eq!(restored.photos.len(), original_slots.len());
            for (image, expected) in restored.photos.iter().zip(&original_slots) {
                let item = &image.thumbnail.as_ref().unwrap().ipod_items()[0];
                let path = crate::Thumb::ipod_get_filename(root.path(), item).unwrap();
                let mut file = File::open(path).unwrap();
                file.seek(SeekFrom::Start(item.offset.into())).unwrap();
                let mut slot = vec![0; SLOT];
                file.read_exact(&mut slot).unwrap();
                assert_eq!(&slot, expected);
            }
        };
        let install = |stage: &Path, artwork: &PendingArtworkWrite| {
            let names = artwork.filenames().collect::<Vec<_>>();
            let plan = crate::sqlite::ArtworkInstall {
                directory: &artwork.directory,
                filenames: &names,
                expected_database: artwork.previous_database.as_deref(),
                retired: &artwork.reclamation.retired,
            };
            if compressed {
                crate::sqlite::install_staged_device_write_with_artwork(stage, &itunes, plan)
            } else {
                crate::sqlite::install_staged_uncompressed_with_artwork(stage, &itunes, true, plan)
            }
        };
        // A non-file shuffle target fails after both databases have been
        // installed, exercising rollback before the source files are retired.
        if !compressed {
            let stage = itunes.join("stage");
            fs::create_dir(&stage).unwrap();
            let artwork = prepare(&stage);
            let (blocked, original) = &companions[0];
            fs::remove_file(blocked).unwrap();
            fs::create_dir(blocked).unwrap();
            let error = install(&stage, &artwork).unwrap_err().to_string();
            assert!(error.contains("iTunesSD is not a regular file"), "{error}");
            assert!(error.contains("previous files restored"), "{error}");
            fs::remove_dir(blocked).unwrap();
            fs::write(blocked, original).unwrap();
            assert!(!stage.join(".rpodlib-backup").exists());
            assert_original_files();
        }
        let interrupted_stage = create_device_write_stage(&itunes, &AtomicU64::new(0)).unwrap();
        let unexpected_stage_removal = |_: &Path| panic!("stage removal before recovery completed");
        for block_restore in [false, true] {
            let stage = if block_restore {
                interrupted_stage.clone()
            } else {
                let stage = itunes.join("retirement");
                fs::create_dir(&stage).unwrap();
                stage
            };
            let artwork = prepare(&stage);
            let competing_stage = itunes.join("competing-write");
            let competing = block_restore.then(|| {
                fs::create_dir(&competing_stage).unwrap();
                prepare(&competing_stage)
            });
            let names: Vec<_> = artwork.filenames().collect();
            let mut moved = None;
            let error = crate::sqlite::install_staged_set_with_backup_rename(
                &stage,
                &itunes,
                compressed,
                !compressed,
                !compressed,
                Some(crate::sqlite::ArtworkInstall {
                    directory: &artwork.directory,
                    filenames: &names,
                    expected_database: artwork.previous_database.as_deref(),
                    retired: &artwork.reclamation.retired,
                }),
                |source, backup| {
                    if source.parent().is_some_and(|parent| {
                        parent.ends_with(crate::sqlite::DEVICE_WRITE_BACKUP_DIR)
                    }) {
                        if block_restore
                            && ((!compressed && backup.file_name() == itunes_path.file_name())
                                || backup.file_name() == artwork_path.file_name()
                                || companions
                                    .iter()
                                    .any(|(path, _)| backup.file_name() == path.file_name()))
                        {
                            return Err(std::io::Error::other(
                                "injected database rollback failure",
                            ));
                        }
                        return fs::rename(source, backup);
                    }
                    if let Some(first_backup) = &moved {
                        assert_eq!(source.file_name(), obsolete.file_name());
                        assert!(source.is_file());
                        assert!(!first.exists());
                        assert_eq!(fs::metadata(first_backup).unwrap().len(), LIMIT);
                        assert!(artwork_dir.join("F3004_4.ithmb").is_file());
                        assert_ne!(fs::read(&itunes_path).unwrap(), original_itunes);
                        assert_ne!(fs::read(&artwork_path).unwrap(), original_artwork);
                        if block_restore {
                            // A directory at the original path makes the real
                            // backup-to-original rename fail during rollback.
                            fs::create_dir(&first)?;
                        }
                        return Err(std::io::Error::other(
                            "injected second thumbnail retirement failure",
                        ));
                    }
                    assert_eq!(source.file_name(), first.file_name());
                    fs::rename(source, backup)?;
                    moved = Some(backup.to_owned());
                    Ok(())
                },
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("injected second thumbnail retirement failure"),
                "{error}"
            );
            if block_restore {
                let backup = stage.join(".rpodlib-backup");
                let saved = backup.join(first.file_name().unwrap());
                assert!(error.contains("rollback failed"), "{error}");
                assert!(
                    error.contains("restoring ") && error.contains("F3004_1.ithmb"),
                    "{error}"
                );
                assert!(
                    error.contains(&backup.canonicalize().unwrap().display().to_string()),
                    "{error}"
                );
                assert_eq!(moved.unwrap(), saved.canonicalize().unwrap());
                assert_eq!(itunes_path.exists(), compressed);
                assert!(!artwork_path.exists());
                let saved_primary = backup.join(itunes_path.file_name().unwrap());
                if compressed {
                    // The original CDB was restored during rollback while the
                    // fallback and its companions remained in the backup set.
                    assert!(!saved_primary.exists());
                    assert_eq!(fs::read(&itunes_path).unwrap(), original_itunes);
                } else {
                    assert_eq!(fs::read(saved_primary).unwrap(), original_itunes);
                }
                assert_eq!(
                    fs::read(backup.join("ArtworkDB")).unwrap(),
                    original_artwork
                );
                for (path, expected) in &companions {
                    assert!(!path.exists());
                    assert_eq!(
                        &fs::read(backup.join(path.file_name().unwrap())).unwrap(),
                        expected
                    );
                }
                assert!(!artwork_dir.join("F3004_4.ithmb").exists());
                let assert_recovery_error = |error: crate::Error| {
                    let error = error.to_string();
                    assert!(error.contains("recovery required"), "{error}");
                    // Call sites report the backup path either as supplied or
                    // canonicalized (on Windows that expands short names like
                    // RUNNER~1 and adds the \\?\ prefix), so accept either form.
                    let canonical = backup.canonicalize().unwrap().display().to_string();
                    assert!(
                        error.contains(&backup.display().to_string()) || error.contains(&canonical),
                        "{error}"
                    );
                };
                assert_recovery_error(db.write_to_mountpoint().unwrap_err());
                assert_recovery_error(db.write_shuffle_to_mountpoint(false).unwrap_err());
                let competing = competing.as_ref().unwrap();
                assert_recovery_error(install(&competing_stage, competing).unwrap_err());
                assert_eq!(itunes_path.exists(), compressed);
                assert!(!artwork_path.exists());
                assert!(!artwork_dir.join("F3004_4.ithmb").exists());
                assert!(!competing_stage
                    .join(crate::sqlite::DEVICE_WRITE_BACKUP_DIR)
                    .exists());
                assert_eq!(fs::metadata(&saved).unwrap().len(), LIMIT);
                let mut file = File::open(&saved).unwrap();
                for (offset, expected) in [
                    (0, &original_slots[0]),
                    (LIMIT - SLOT as u64, &original_slots[1]),
                ] {
                    file.seek(SeekFrom::Start(offset)).unwrap();
                    let mut slot = vec![0; SLOT];
                    file.read_exact(&mut slot).unwrap();
                    assert_eq!(&slot, expected);
                }
                drop(file);
                let error = crate::artworkdb::recover_artwork_backups(root.path(), &backup)
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("must be a regular file"), "{error}");
                assert!(saved.is_file());
                assert_eq!(itunes_path.exists(), compressed);
                assert!(!artwork_path.exists());
                fs::remove_dir(&first).unwrap();

                let mut interrupted = None;
                let error = crate::artworkdb::recover_artwork_backups_with_file_ops(
                    root.path(),
                    &backup,
                    |scratch, destination| {
                        assert!(!destination.exists());
                        if destination.file_name() == first.file_name() {
                            assert_eq!(fs::metadata(scratch)?.len(), LIMIT);
                            return fs::rename(scratch, destination);
                        }
                        assert_eq!(fs::metadata(&first)?.len(), LIMIT);
                        // Leave the same on-disk state as an interruption
                        // during the next copy, after publishing one file.
                        File::options().write(true).open(scratch)?.set_len(1)?;
                        interrupted = Some((scratch.to_owned(), destination.to_owned()));
                        Err(std::io::Error::other("injected recovery interruption"))
                    },
                    |_| panic!("cleanup before publication completed"),
                    unexpected_stage_removal,
                )
                .unwrap_err()
                .to_string();
                assert!(error.contains("injected recovery interruption"), "{error}");
                let (partial, unpublished) = interrupted.unwrap();
                assert_eq!(fs::metadata(partial).unwrap().len(), 1);
                assert!(!unpublished.exists());
                assert!(saved.is_file());
                assert!(!artwork_path.exists());
                assert!(stage.join("iTunesDB").is_file());
                assert!(stage.join("artwork/F3004_4.ithmb").is_file());
                assert_recovery_error(db.write_to_mountpoint().unwrap_err());
                assert_recovery_error(install(&competing_stage, competing).unwrap_err());

                let mut removed = None;
                let error = crate::artworkdb::recover_artwork_backups_with_file_ops(
                    root.path(),
                    &backup,
                    |scratch, destination| fs::rename(scratch, destination),
                    |source| {
                        assert!(!source.parent().unwrap().ends_with(".rpodlib-backup"));
                        assert_original_files();
                        fs::remove_file(source)?;
                        removed = Some(source.to_owned());
                        Err(std::io::Error::other(
                            "injected staging cleanup interruption",
                        ))
                    },
                    unexpected_stage_removal,
                )
                .unwrap_err()
                .to_string();
                assert!(
                    error.contains("injected staging cleanup interruption"),
                    "{error}"
                );
                assert!(!removed.unwrap().exists());
                assert!(
                    stage.join("iTunesDB").is_file()
                        || stage.join("artwork/F3004_4.ithmb").is_file()
                );
                assert_eq!(
                    fs::read_dir(&backup).unwrap().count(),
                    2 + usize::from(!compressed) + companions.len()
                );
                assert!(saved.is_file());
                assert_original_files();
                assert_recovery_error(db.write_to_mountpoint().unwrap_err());
                assert_recovery_error(db.write_shuffle_to_mountpoint(false).unwrap_err());
                assert_recovery_error(install(&competing_stage, competing).unwrap_err());

                let backup_names = || {
                    fs::read_dir(&backup)
                        .unwrap()
                        .map(|entry| entry.unwrap().file_name())
                        .collect::<std::collections::BTreeSet<_>>()
                };
                let before_backup_cleanup = backup_names();
                let error = crate::artworkdb::recover_artwork_backups_with_file_ops(
                    root.path(),
                    &backup,
                    |_, _| panic!("staging cleanup must reuse the files already restored"),
                    |source| {
                        if !source.parent().unwrap().ends_with(".rpodlib-backup") {
                            return fs::remove_file(source);
                        }
                        // Stop at the first backup unlink, before deleting it.
                        assert_eq!(source.file_name(), first.file_name());
                        Err(std::io::Error::other(
                            "injected interruption before backup cleanup",
                        ))
                    },
                    unexpected_stage_removal,
                )
                .unwrap_err()
                .to_string();
                assert!(
                    error.contains("injected interruption before backup cleanup"),
                    "{error}"
                );
                let stage_entries: Vec<_> = fs::read_dir(&stage)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                assert_eq!(stage_entries, [".rpodlib-backup"]);
                assert_eq!(backup_names(), before_backup_cleanup);
                assert_original_files();
                assert_recovery_error(db.write_to_mountpoint().unwrap_err());
                assert_recovery_error(db.write_shuffle_to_mountpoint(false).unwrap_err());
                assert_recovery_error(install(&competing_stage, competing).unwrap_err());

                let error = crate::artworkdb::recover_artwork_backups_with_file_ops(
                    root.path(),
                    &backup,
                    |_, _| panic!("backup cleanup must reuse the files already restored"),
                    |source| {
                        assert!(source.parent().unwrap().ends_with(".rpodlib-backup"));
                        // Leave the last backup for the next recovery run.
                        if source.ends_with("iTunesDB") {
                            return Err(std::io::Error::other("injected cleanup interruption"));
                        }
                        fs::remove_file(source)
                    },
                    unexpected_stage_removal,
                )
                .unwrap_err()
                .to_string();
                assert!(error.contains("injected cleanup interruption"), "{error}");
                let remaining: Vec<_> = fs::read_dir(&backup)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect();
                assert_eq!(remaining, ["iTunesDB"]);
                assert!(!stage.join("iTunesDB").exists());
                assert!(!stage.join("artwork").exists());
                assert_original_files();
                assert_recovery_error(db.write_to_mountpoint().unwrap_err());
                assert_recovery_error(db.write_shuffle_to_mountpoint(false).unwrap_err());
                assert_recovery_error(install(&competing_stage, competing).unwrap_err());

                // An interruption after the last unlink leaves the empty
                // directory as the guard until recovery can remove it.
                let error = crate::artworkdb::recover_artwork_backups_with_file_ops(
                    root.path(),
                    &backup,
                    |_, _| panic!("cleanup must reuse the files already restored"),
                    |source| {
                        assert!(source.parent().unwrap().ends_with(".rpodlib-backup"));
                        assert!(source.ends_with("iTunesDB"));
                        fs::remove_file(source)?;
                        Err(std::io::Error::other("injected interruption after unlink"))
                    },
                    unexpected_stage_removal,
                )
                .unwrap_err()
                .to_string();
                assert!(
                    error.contains("injected interruption after unlink"),
                    "{error}"
                );
                assert!(fs::read_dir(&backup).unwrap().next().is_none());
                assert_recovery_error(db.write_to_mountpoint().unwrap_err());
                assert_recovery_error(install(&competing_stage, competing).unwrap_err());
                let error = crate::artworkdb::recover_artwork_backups_with_file_ops(
                    root.path(),
                    &backup,
                    |_, _| panic!("final cleanup must reuse the files already restored"),
                    |_| panic!("no staged or backup files remain to unlink"),
                    |directory| {
                        assert_eq!(directory, stage.canonicalize().unwrap());
                        assert!(!backup.exists());
                        assert!(fs::read_dir(directory)?.next().is_none());
                        Err(
                            std::io::Error::other("injected interruption before stage removal")
                                .into(),
                        )
                    },
                )
                .unwrap_err()
                .to_string();
                assert!(
                    error.contains("injected interruption before stage removal"),
                    "{error}"
                );
                assert!(fs::read_dir(&stage).unwrap().next().is_none());
                crate::sqlite::reject_pending_device_recovery(&itunes).unwrap();
            } else {
                assert!(error.contains("previous files restored"), "{error}");
            }
            assert!(!stage.join(".rpodlib-backup").exists());
            assert_original_files();
        }

        // Check the empty leftover path first, then occupy it with files
        // that have the same names as output from a real staged write.
        let next_stage = AtomicU64::new(0);
        assert!(fs::read_dir(&interrupted_stage).unwrap().next().is_none());
        let empty_retry = create_device_write_stage(&itunes, &next_stage).unwrap();
        assert_ne!(empty_retry, interrupted_stage);
        assert_eq!(next_stage.load(Ordering::Relaxed), 2);
        fs::remove_dir(&empty_retry).unwrap();
        assert!(fs::read_dir(&interrupted_stage).unwrap().next().is_none());

        let occupied_file = empty_retry;
        let occupied_file_bytes = b"regular file at the next staging path";
        fs::write(&occupied_file, occupied_file_bytes).unwrap();
        let occupied_artwork = interrupted_stage.join("artwork");
        fs::create_dir(&occupied_artwork).unwrap();
        let occupied_files: [(_, &[u8]); 2] = [
            (interrupted_stage.join("iTunesDB"), b"preexisting database"),
            (
                occupied_artwork.join("F3004_4.ithmb"),
                b"preexisting thumbnail",
            ),
        ];
        for (path, bytes) in &occupied_files {
            fs::write(path, bytes).unwrap();
        }
        #[cfg(unix)]
        let (occupied_link, link_target, target_contents) = {
            let link = create_device_write_stage(&itunes, &AtomicU64::new(2)).unwrap();
            fs::remove_dir(&link).unwrap();
            let target = root.path().join("staging-link-target");
            let contents = b"preexisting database in the symlink target";
            fs::create_dir(&target).unwrap();
            fs::write(target.join("iTunesDB"), contents).unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            (link, target, contents)
        };
        #[cfg(unix)]
        let (dangling_link, missing_target) = {
            let link = create_device_write_stage(&itunes, &AtomicU64::new(3)).unwrap();
            fs::remove_dir(&link).unwrap();
            let target = root.path().join("missing-staging-target");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            (link, target)
        };
        let assert_occupied_paths = || {
            assert!(fs::symlink_metadata(&occupied_file).unwrap().is_file());
            assert_eq!(fs::read(&occupied_file).unwrap(), occupied_file_bytes);
            for (path, bytes) in &occupied_files {
                assert_eq!(fs::read(path).unwrap(), *bytes);
            }
            assert_eq!(fs::read_dir(&interrupted_stage).unwrap().count(), 2);
            assert_eq!(fs::read_dir(&occupied_artwork).unwrap().count(), 1);
            #[cfg(unix)]
            {
                assert_eq!(fs::read_link(&occupied_link).unwrap(), link_target);
                assert_eq!(
                    fs::read(link_target.join("iTunesDB")).unwrap(),
                    target_contents
                );
                assert_eq!(fs::read_dir(&link_target).unwrap().count(), 1);
                assert_eq!(fs::read_link(&dangling_link).unwrap(), missing_target);
                assert_eq!(
                    fs::symlink_metadata(&missing_target).unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
            }
        };
        assert_occupied_paths();

        let device = control.join("Device");
        fs::create_dir(&device).unwrap();
        let (sqlite, db_version) = if compressed {
            ("true", 5)
        } else {
            ("false", 0)
        };
        fs::write(
            device.join("SysInfoExtended"),
            format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict>
                <key>SQLiteDB</key><{sqlite}/>
                <key>DBVersion</key><integer>{db_version}</integer>
                <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
                <key>SupportsSparseArtwork</key><true/>
                <key>AlbumArt</key><array><dict>
                    <key>FormatId</key><integer>3004</integer>
                    <key>RenderWidth</key><integer>56</integer>
                    <key>RenderHeight</key><integer>55</integer>
                    <key>PixelFormat</key><string>4C353535</string>
                </dict></array>
            </dict></plist>"#,
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let entries = || {
                fs::read_dir(&itunes)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name())
                    .collect::<std::collections::BTreeSet<_>>()
            };
            let before = entries();
            let permissions = fs::metadata(&itunes).unwrap().permissions();
            fs::set_permissions(
                &itunes,
                fs::Permissions::from_mode(permissions.mode() & !0o222),
            )
            .unwrap();
            let probe = itunes.join("permission-probe");
            let mkdir = fs::create_dir(&probe);
            let write = match &mkdir {
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    Some(db.write_to_mountpoint())
                }
                _ => None,
            };
            fs::set_permissions(&itunes, permissions).unwrap();
            match mkdir {
                Ok(()) => {
                    fs::remove_dir(&probe).unwrap();
                    eprintln!("skipping staging permission denial: process can write to a read-only directory");
                }
                Err(error) => {
                    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
                    let error = write.unwrap().unwrap_err();
                    assert!(
                        matches!(&error, crate::Error::Io(error)
                            if error.kind() == std::io::ErrorKind::PermissionDenied),
                        "{error}"
                    );
                }
            }
            assert_eq!(entries(), before);
            assert_original_files();
            assert_occupied_paths();
        }

        if !compressed {
            let (prepared, artwork) = db
                .prepare_pending_artwork(root.path(), &caps, 0)
                .unwrap()
                .unwrap();
            let data = prepared.serialize_prepared_with_timezone(0).unwrap().0;
            let shuffle = b"staged shuffle companion";
            for failed_name in ["iTunesDB", "ArtworkDB"] {
                let message = format!("injected partial staged {failed_name} write");
                let mut failed_stage = None;
                let error = db
                    .write_uncompressed_artwork_stage(
                        root.path(),
                        &itunes,
                        &artwork,
                        &data,
                        Some(shuffle),
                        |path, file, bytes| {
                            if !path.ends_with(failed_name) {
                                return file.write_all(bytes);
                            }
                            let directory = path.parent().unwrap();
                            let stage = if failed_name == "ArtworkDB" {
                                assert!(directory.ends_with("artwork"));
                                let stage = directory.parent().unwrap();
                                assert_eq!(fs::read(stage.join("iTunesDB"))?, data);
                                assert_eq!(fs::read(stage.join("iTunesSD"))?, shuffle);
                                stage
                            } else {
                                assert_eq!(fs::read_dir(directory)?.count(), 1);
                                directory
                            };
                            assert!(!stage.join(".rpodlib-backup").exists());
                            assert_eq!(file.metadata()?.len(), 0);
                            assert!(bytes.len() > 16);
                            file.write_all(&bytes[..16])?;
                            failed_stage = Some(stage.to_owned());
                            Err(std::io::Error::new(
                                std::io::ErrorKind::WriteZero,
                                message.clone(),
                            ))
                        },
                    )
                    .unwrap_err();
                assert!(
                    matches!(&error, crate::Error::Io(error)
                    if error.kind() == std::io::ErrorKind::WriteZero),
                    "{error}"
                );
                assert_eq!(error.to_string(), message);
                assert!(!failed_stage.unwrap().exists());
                crate::sqlite::reject_pending_device_recovery(&itunes).unwrap();
                assert_original_files();
                assert_occupied_paths();
            }
        }

        // Restart allocation so it hits every occupied path before creating
        // the retry's staging directory.
        let next_stage = AtomicU64::new(0);
        let retry = create_device_write_stage(&itunes, &next_stage).unwrap();
        assert_ne!(retry, interrupted_stage);
        assert_ne!(retry, occupied_file);
        #[cfg(unix)]
        {
            assert_ne!(retry, occupied_link);
            assert_ne!(retry, dangling_link);
        }
        assert_eq!(
            next_stage.load(Ordering::Relaxed),
            3 + 2 * u64::from(cfg!(unix))
        );
        assert!(fs::read_dir(&retry).unwrap().next().is_none());
        let artwork = prepare(&retry);
        install(&retry, &artwork).unwrap();
        assert_occupied_paths();
        if compressed {
            assert_eq!(fs::metadata(itunes.join("iTunesDB")).unwrap().len(), 0);
            assert!(library.join(crate::sqlite::LOCATIONS_CHECKPOINT).is_file());
        } else {
            assert_eq!(
                fs::read(itunes.join("iTunesSD")).unwrap(),
                b"staged shuffle companion"
            );
        }
        ItunesDb::parse_from_mountpoint(root.path())
            .unwrap()
            .write_to_mountpoint()
            .unwrap();
        assert_occupied_paths();

        let stored = crate::parse_photo_db(&fs::read(artwork_path).unwrap()).unwrap();
        let mut reopened = ItunesDb::parse_file(&itunes_path).unwrap();
        reopened.associate_artwork_ids(&stored.photos);
        assert_eq!(
            reopened
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [0, 65, 66, 0]
        );
        assert_eq!(stored.photos.len(), 2);
        assert!(!first.exists());
        assert!(!obsolete.exists());
        assert_eq!(fs::read(rollover).unwrap(), original_slots[2]);
        for ((image, expected), filename) in stored
            .photos
            .iter()
            .zip(original_slots.into_iter().skip(1))
            .zip([":F3004_4.ithmb", ":F3004_2.ithmb"])
        {
            let item = &image.thumbnail.as_ref().unwrap().ipod_items()[0];
            assert_eq!(item.filename, filename);
            assert_eq!(item.offset, 0);
            let path = crate::Thumb::ipod_get_filename(root.path(), item).unwrap();
            let mut file = File::open(path).unwrap();
            assert_eq!(file.metadata().unwrap().len(), SLOT as u64);
            let mut slot = vec![0; SLOT];
            file.read_exact(&mut slot).unwrap();
            assert_eq!(slot, expected);
            let image = item.image_item(format).unwrap();
            assert_eq!(
                image.read_ithmb(&mut file).unwrap(),
                image.decode_ithmb(&expected).unwrap()
            );
        }
    }

    #[test]
    fn music_directory_count_follows_model_and_capacity() {
        const THRESHOLD: u64 = 20 * 1024 * 1024 * 1024;
        assert_eq!(music_directory_count(7, Some(THRESHOLD)), 7);
        assert_eq!(music_directory_count(0, None), 20);
        assert_eq!(music_directory_count(0, Some(THRESHOLD - 1)), 20);
        assert_eq!(music_directory_count(0, Some(THRESHOLD)), 50);
    }

    #[cfg(feature = "iphone")]
    #[test]
    fn sync_uses_extended_family_and_firewire_id() {
        let root = std::env::temp_dir().join(format!("rpodlib-sync-family-{}", std::process::id()));
        let device = root.join("iPod_Control").join("Device");
        std::fs::create_dir_all(&device).unwrap();
        let extended = device.join("SysInfoExtended");
        let mut db = ItunesDb::new();
        db.mountpoint = Some(root.clone());
        let mut flat = crate::device::FlatSysInfo::default();
        flat.set("ModelNumStr", Some("MA350"));
        flat.set("FirewireGuid", Some("flat-guid"));
        db.sysinfo = Some(flat);
        assert!(!db.device_is_iphone_family());
        assert_eq!(db.sync_uuid().as_deref(), Some("flat-guid"));

        std::fs::write(&extended, b"<plist><dict><key>FamilyID</key><integer>10000</integer><key>FireWireGUID</key><string>extended-guid</string></dict></plist>").unwrap();
        assert!(db.device_is_iphone_family());
        assert_eq!(db.sync_uuid().as_deref(), Some("extended-guid"));
        db.sysinfo = None;
        assert!(db.device_is_iphone_family());
        assert_eq!(db.sync_uuid().as_deref(), Some("extended-guid"));

        let mut flat = crate::device::FlatSysInfo::default();
        flat.set("ModelNumStr", Some("MA623"));
        db.sysinfo = Some(flat);
        std::fs::write(
            &extended,
            b"<plist><dict><key>FamilyID</key><integer>1</integer></dict></plist>",
        )
        .unwrap();
        assert!(!db.device_is_iphone_family());
        std::fs::remove_file(&extended).unwrap();
        assert!(db.device_is_iphone_family());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mac_to_unix_known_values() {
        // Mac epoch 0 → Unix timestamp -2082844800 (before Unix epoch)
        assert_eq!(mac_to_unix(0, 0), 0);
        // Exactly the Unix epoch itself
        assert_eq!(mac_to_unix(2_082_844_800, 0), 0);
        // A real timestamp: 2009-01-01 00:00:00 UTC
        // Mac epoch: 1230768000 + 2082844800 = 3313612800 → Unix: 1230768000
        assert_eq!(mac_to_unix(3_313_612_800, 0), 1_230_768_000);
        assert_eq!(unix_to_mac(0, 0), 0);
    }

    #[test]
    fn zero_timestamps_are_stored_and_parsed_as_absent() {
        let mut db = ItunesDb::new();
        db.tracks.push(Track::new());
        let mut playlist = Playlist::new("zero date", false);
        playlist.timestamp = 0;
        playlist.set_mpl();
        db.add_playlist(playlist, None);
        db.playlists[0].timestamp = 0;
        let data = db.serialize().unwrap();
        let track = data.windows(4).position(|bytes| bytes == b"mhit").unwrap();
        for offset in [0x20, 0x58, 0x68, 0x8c, 0xa0] {
            assert_eq!(&data[track + offset..track + offset + 4], &[0; 4]);
        }
        let playlist = data.windows(4).position(|bytes| bytes == b"mhyp").unwrap();
        assert_eq!(&data[playlist + 24..playlist + 28], &[0; 4]);
        let parsed = ItunesDb::parse(&data).unwrap();
        let track = &parsed.tracks[0];
        assert_eq!(
            (
                track.time_modified,
                track.time_played,
                track.time_added,
                track.time_released,
                track.last_skipped
            ),
            (0, 0, 0, 0, 0)
        );
        assert_eq!(parsed.playlists[0].timestamp, 0);

        let rules = SplRules {
            unk004: 0,
            match_operator: SplMatch::And,
            rules: vec![SplRule {
                field: SplField(FIELD_DATE_ADDED),
                action: SplAction(ACTION_IS_IN_THE_RANGE),
                value: SplRuleValue::Numeric {
                    fromvalue: 0,
                    fromdate: 0,
                    fromunits: 0,
                    tovalue: 0,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                },
            }],
        };
        let mut writer = Writer::new();
        write_splrules_mhod(&mut writer, &rules);
        assert_eq!(&writer.buf[216..224], &[0; 8]);
        assert_eq!(&writer.buf[240..248], &[0; 8]);
        let mut smart = Playlist::new("zero rule", true);
        smart.spl_rules = Some(rules);
        db.add_playlist(smart, None);
        let parsed = ItunesDb::parse(&db.serialize().unwrap()).unwrap();
        let rule = &parsed
            .playlist_by_name("zero rule")
            .unwrap()
            .spl_rules
            .as_ref()
            .unwrap()
            .rules[0];
        assert!(matches!(
            rule.value,
            SplRuleValue::Numeric {
                fromvalue: 0,
                tovalue: 0,
                ..
            }
        ));
    }

    #[test]
    fn wide_track_rating_serializes_as_low_byte() {
        let mut db = ItunesDb::new();
        let mut track = Track::new();
        track.rating = 0x1234;
        db.tracks.push(track);
        let data = db.serialize().unwrap();
        let offset = data.windows(4).position(|bytes| bytes == b"mhit").unwrap();
        assert_eq!(data[offset + 31], 0x34);
        assert_eq!(ItunesDb::parse(&data).unwrap().tracks[0].rating, 0x34);
    }

    #[test]
    fn parse_timezone_applies_to_track_playlist_and_absolute_rules() {
        let mut db = ItunesDb::new();
        let mut track = Track::new();
        track.time_modified = 5000;
        track.time_played = 7000;
        db.tracks.push(track);
        let mut playlist = Playlist::new("dates", true);
        playlist.set_mpl();
        playlist.timestamp = 9000;
        playlist.add_spl_rule(
            SplRule {
                field: SplField(FIELD_DATE_ADDED),
                action: SplAction(ACTION_IS_IN_THE_RANGE),
                value: SplRuleValue::Numeric {
                    fromvalue: 5000,
                    fromdate: 0,
                    fromunits: 0,
                    tovalue: 7000,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                },
            },
            None,
        );
        db.add_playlist(playlist, None);
        let bytes = db.serialize().unwrap();
        for (shift, expected) in [(0, 5000), (3600, 1400), (-3600, 8600)] {
            let parsed = ItunesDb::parse_with_timezone(&bytes, shift).unwrap();
            assert_eq!(parsed.tracks[0].time_modified, expected);
            assert_eq!(parsed.tracks[0].time_played, 7000 - i64::from(shift));
            assert_eq!(parsed.tracks[0].time_added, 0);
            assert_eq!(parsed.playlists[0].timestamp, 9000 - i64::from(shift));
            let rule = parsed.playlists[0]
                .spl_rules
                .as_ref()
                .unwrap()
                .rules
                .last()
                .unwrap();
            match rule.value {
                SplRuleValue::Numeric {
                    fromvalue, tovalue, ..
                } => {
                    assert_eq!(fromvalue, expected as u64);
                    assert_eq!(tovalue, (7000 - i64::from(shift)) as u64);
                }
                _ => panic!("expected a date range"),
            }
            let (encoded, _) = parsed.serialize_prepared_with_timezone(shift).unwrap();
            let restored = ItunesDb::parse(&encoded).unwrap();
            assert_eq!(restored.tracks[0].time_modified, 5000);
            assert_eq!(restored.tracks[0].time_played, 7000);
            assert_eq!(restored.tracks[0].time_added, 0);
            assert_eq!(restored.playlists[0].timestamp, 9000);
            let rule = restored.playlists[0]
                .spl_rules
                .as_ref()
                .unwrap()
                .rules
                .last()
                .unwrap();
            assert!(matches!(
                rule.value,
                SplRuleValue::Numeric {
                    fromvalue: 5000,
                    tovalue: 7000,
                    ..
                }
            ));
        }
    }

    #[test]
    fn reader_detects_little_endian() {
        let data = b"mhbd\x00\x00\x00\x00rest";
        let r = Reader::from_bytes(data).expect("should detect LE mhbd");
        assert!(!r.reversed);
        assert!(r.check_magic(0, b"mhbd"));
    }

    #[test]
    fn reader_detects_big_endian_reversed() {
        let data = b"dbhm\x00\x00\x00\x00rest";
        let r = Reader::from_bytes(data).expect("should detect BE mhbd");
        assert!(r.reversed);
        // Reversed reader: check_magic with "mhbd" should succeed against "dbhm".
        assert!(r.check_magic(0, b"mhbd"));
    }

    #[test]
    fn reader_rejects_unknown_magic() {
        assert!(Reader::from_bytes(b"xxxx").is_none());
        assert!(Reader::from_bytes(b"").is_none());
    }

    #[test]
    fn reader_integer_reads() {
        // Little-endian: 0x01020304 stored as [04, 03, 02, 01]
        let data = b"mhbd\x04\x03\x02\x01rest";
        let r = Reader::from_bytes(data).unwrap();
        assert_eq!(r.u32_at(4), Some(0x01020304));
    }

    #[test]
    fn reader_big_endian_reads() {
        // Big-endian reversed file: "dbhm" magic, then 0x01020304 stored as [01, 02, 03, 04].
        let data = b"dbhm\x01\x02\x03\x04rest";
        let r = Reader::from_bytes(data).unwrap();
        assert!(r.reversed);
        assert_eq!(r.u32_at(4), Some(0x01020304));
    }

    #[test]
    fn invalid_mhbd_returns_error() {
        let result = ItunesDb::parse(b"notanitunesdb");
        assert!(result.is_err());
    }

    #[test]
    fn extract_utf8_mhod_string() {
        // Construct a minimal mhod with UTF-8 payload "Hello".
        // Layout at base (= mhod_seek + mhod_hlen):
        //   +0x00  string_type  = 0x02 (UTF-8)  [u32 LE]
        //   +0x04  byte_length  = 5              [u32 LE]
        //   +0x08  padding (8 bytes)
        //   +0x10  "Hello"
        let mut buf = b"mhbd".to_vec(); // fake mhbd prefix so Reader works
        buf.extend_from_slice(&[0; 4]); // padding to reach offset 8 from "mhbd"

        // Base of string payload starts at offset 8 in our test Reader call.
        // We'll call extract_mhod_string(r, mhod_seek=0, mhod_hlen=8).
        let mut payload: Vec<u8> = Vec::new();
        payload.extend_from_slice(&0x02u32.to_le_bytes()); // string_type = UTF-8
        payload.extend_from_slice(&5u32.to_le_bytes()); // byte_length = 5
        payload.extend_from_slice(&[0u8; 8]); // padding
        payload.extend_from_slice(b"Hello");

        let mut data = b"mhbd".to_vec();
        data.extend_from_slice(&[0; 4]); // fill first 8 bytes
        data.extend_from_slice(&payload);

        let r = Reader::from_bytes(&data).unwrap();
        // mhod_seek = 0, mhod_hlen = 8 → base at 8 = start of payload
        let s = extract_mhod_string(&r, 0, 8);
        assert_eq!(s.as_deref(), Some("Hello"));
    }

    #[test]
    fn extract_utf16_mhod_string() {
        // Same as above but with UTF-16 LE encoding.
        // string_type = 0x01 (not 0x02), byte_length = 10 (5 UTF-16 code units).
        let utf16_bytes: Vec<u8> = "Hello"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let byte_len = utf16_bytes.len() as u32;

        let mut payload: Vec<u8> = Vec::new();
        payload.extend_from_slice(&0x01u32.to_le_bytes()); // string_type = UTF-16
        payload.extend_from_slice(&byte_len.to_le_bytes()); // byte_length
        payload.extend_from_slice(&[0u8; 8]); // padding
        payload.extend_from_slice(&utf16_bytes);

        let mut data = b"mhbd".to_vec();
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&payload);

        let r = Reader::from_bytes(&data).unwrap();
        let s = extract_mhod_string(&r, 0, 8);
        assert_eq!(s.as_deref(), Some("Hello"));
    }

    // ---- Track mutation (itdb_track.c) ----

    #[test]
    fn track_new_sets_visible_true() {
        let t = Track::new();
        assert!(t.visible, "itdb_track_new sets visible=1");
        assert_eq!(t.id, 0);
        assert!(t.title.is_none());
        assert!(!t.transferred);
    }

    #[test]
    fn apply_defaults_mp3_sets_unk126_unk144() {
        let mut t = Track {
            filetype: Some("MPEG audio file".into()),
            sample_rate: 44100,
            ..Default::default()
        };
        t.apply_defaults(false, &Default::default());
        assert_eq!(t.unk126, 0xffff);
        assert_eq!(t.unk144, 0x000c);
        assert_eq!(t.sample_rate2, 44100.0);
        assert!(t.mark_unplayed);
        assert_ne!(t.dbid, 0);
        assert_eq!(t.dbid2, t.dbid);
    }

    #[test]
    fn apply_defaults_aac_sets_unk126_unk144() {
        let mut t = Track {
            filetype: Some("AAC audio file".into()),
            ..Default::default()
        };
        t.apply_defaults(false, &Default::default());
        assert_eq!(t.unk126, 0xffff);
        assert_eq!(t.unk144, 0x0033);
    }

    #[test]
    fn apply_defaults_audible_sets_unk144_0x29() {
        // Audible filetypes contain both an MP4 descriptor *and* an Audible/Book tag.
        let mut t = Track {
            filetype: Some("AAC Audible Book".into()),
            ..Default::default()
        };
        t.apply_defaults(false, &Default::default());
        assert_eq!(t.unk126, 0x0001);
        assert_eq!(t.unk144, 0x0029);
    }

    #[test]
    fn apply_defaults_wav_leaves_unk126_unk144_zero() {
        let mut t = Track {
            filetype: Some("WAV audio file".into()),
            ..Default::default()
        };
        t.apply_defaults(false, &Default::default());
        assert_eq!(t.unk126, 0x0000);
        assert_eq!(t.unk144, 0x0000);
    }

    #[test]
    fn apply_defaults_video_device_sets_media_type() {
        let mut t = Track {
            filetype: Some("M4V video".into()),
            ..Default::default()
        };
        t.apply_defaults(true, &Default::default());
        assert_eq!(t.media_type, 0x0000_0002);

        let mut t2 = Track {
            filetype: Some("MP3 audio".into()),
            ..Default::default()
        };
        t2.apply_defaults(true, &Default::default());
        assert_eq!(t2.media_type, 0x0000_0001);
    }

    #[test]
    fn apply_defaults_skips_media_type_when_non_video_device() {
        let mut t = Track {
            filetype: Some("M4V video".into()),
            ..Default::default()
        };
        t.apply_defaults(false, &Default::default());
        assert_eq!(t.media_type, 0); // unchanged
    }

    #[test]
    fn apply_defaults_generates_unique_dbid() {
        let existing: std::collections::HashSet<u64> = [1u64, 2, 3].into();
        let mut t = Track::default();
        t.apply_defaults(false, &existing);
        assert!(!existing.contains(&t.dbid));
        assert_ne!(t.dbid, 0);
    }

    #[test]
    fn apply_defaults_does_not_overwrite_existing_dbid() {
        let mut t = Track {
            dbid: 0xdeadbeef,
            ..Default::default()
        };
        t.apply_defaults(false, &Default::default());
        assert_eq!(t.dbid, 0xdeadbeef);
    }

    #[test]
    fn add_remove_track_roundtrip() {
        let mut db = ItunesDb {
            version: 1,
            tracks: vec![],
            playlists: vec![],
            mhsd5_playlists: vec![],
            ..Default::default()
        };
        let t = Track {
            id: 42,
            filetype: Some("MPEG audio file".into()),
            sample_rate: 44100,
            ..Default::default()
        };
        db.add_track(t, None, false);
        assert_eq!(db.tracks.len(), 1);
        assert_eq!(db.tracks[0].id, 42);
        assert_ne!(db.tracks[0].dbid, 0); // defaults applied
        assert!(!db.tracks[0].transferred);

        let removed = db.remove_track(42);
        assert!(removed.is_some());
        assert_eq!(db.tracks.len(), 0);
        assert!(db.remove_track(42).is_none());
    }

    #[test]
    fn add_track_at_position() {
        let mut db = ItunesDb {
            version: 1,
            tracks: vec![Track {
                id: 1,
                ..Default::default()
            }],
            playlists: vec![],
            mhsd5_playlists: vec![],
            ..Default::default()
        };
        let t = Track {
            id: 2,
            ..Default::default()
        };
        db.add_track(t, Some(0), false);
        assert_eq!(db.tracks[0].id, 2);
        assert_eq!(db.tracks[1].id, 1);
    }

    #[test]
    fn artwork_cache_concurrent_reads_share_one_index_and_reject_ambiguous_keys() {
        use crate::{Artwork, Thumb};
        use std::sync::Arc;
        let root = tempdir_fixture();
        let dir = root.path().join("iPod_Control/Artwork");
        std::fs::create_dir_all(&dir).unwrap();
        let records = [(64, 1), (64, 2), (65, 2)].map(|(id, dbid)| Artwork {
            id,
            dbid,
            thumbnail: Some(Thumb::ipod_new()),
            ..Default::default()
        });
        std::fs::write(
            dir.join("ArtworkDB"),
            crate::serialize_artwork_db(&records, &[]).unwrap(),
        )
        .unwrap();
        let cache = ArtworkCache::default();
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| cache.load(root.path()).unwrap().unwrap()))
                .collect();
            let indices: Vec<_> = workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect();
            let first = &indices[0];
            assert!(indices.iter().all(|index| Arc::ptr_eq(index, first)));
            assert!(first.thumbnail(64, 1).is_err());
            assert!(first.thumbnail(0, 2).is_err());
            assert!(first.thumbnail(65, 2).is_ok());
            assert!(first.thumbnail(0, 1).is_ok());
        });
    }

    #[test]
    fn artwork_cache_reuses_mount_parse_and_reloads_after_changes() {
        use crate::{Artwork, IpodThumbItem, Thumb};
        use std::sync::Arc;
        let root = tempdir_fixture();
        let control = root.path().join("iPod_Control");
        let dir = control.join("Artwork");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(control.join("iTunes")).unwrap();
        let path = dir.join("ArtworkDB");
        let encoded = |offset| {
            let image = Artwork {
                id: 64,
                dbid: 42,
                thumbnail: Some(Thumb::Ipod {
                    rotation: 0,
                    items: vec![IpodThumbItem {
                        format_id: 3006,
                        offset,
                        size: 56 * 56 * 2,
                        filename: ":F3006_1.ithmb".into(),
                        width: 1,
                        height: 1,
                        ..Default::default()
                    }],
                }),
                ..Default::default()
            };
            crate::serialize_artwork_db(&[image], &[]).unwrap()
        };
        std::fs::write(&path, encoded(0)).unwrap();
        let mut original = ItunesDb::new();
        original.tracks.push(Track {
            id: 7,
            dbid: 42,
            has_artwork: 1,
            ..Default::default()
        });
        original.playlists.push(make_master_playlist(vec![7]));
        original
            .write_file(&control.join("iTunes/iTunesDB"))
            .unwrap();
        let mut db = ItunesDb::parse_from_mountpoint(root.path()).unwrap();
        let id = db.tracks[0].id;
        let offset = |db: &ItunesDb| {
            db.track_thumbnail_source(id)
                .unwrap()
                .map(|t| t.ipod_items()[0].offset)
        };
        let first = db.artwork_cache.current().unwrap();
        assert_eq!(offset(&db), Some(0));
        assert_eq!(offset(&db), Some(0));
        assert!(Arc::ptr_eq(&first, &db.artwork_cache.current().unwrap()));
        let copy = db.clone();
        db.clear_artwork_cache();
        assert!(db.artwork_cache.current().is_none());
        assert_eq!(offset(&copy), Some(0));
        assert_eq!(offset(&db), Some(0));
        assert!(!Arc::ptr_eq(&first, &db.artwork_cache.current().unwrap()));
        db.set_mountpoint(Some(root.path().to_owned()));
        assert!(db.artwork_cache.current().is_none());
        assert_eq!(offset(&db), Some(0));
        let next = dir.join("replacement");
        std::fs::write(&next, encoded(8192)).unwrap();
        std::fs::rename(next, &path).unwrap();
        assert_eq!(offset(&db), Some(8192));
        assert_eq!(offset(&copy), Some(8192));
        std::fs::write(&path, b"broken").unwrap();
        assert!(db.track_thumbnail_source(id).is_err());
        assert!(db.artwork_cache.current().is_none());
        std::fs::write(&path, encoded(0)).unwrap();
        assert_eq!(offset(&db), Some(0));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(offset(&db), None);
        assert!(db.artwork_cache.current().is_none());
    }

    #[test]
    fn track_thumbnail_resolves_shared_and_owned_artwork_without_mutation() {
        use crate::{Artwork, IpodThumbItem, Thumb};
        let root = tempdir_fixture();
        let control = root.path().join("iPod_Control");
        let dir = control.join("Artwork");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(control.join("Device")).unwrap();
        std::fs::write(control.join("Device/SysInfo"), b"ModelNumStr: MA623\n").unwrap();
        let mut bytes = vec![0; 8192 + 56 * 56 * 2];
        bytes[..2].copy_from_slice(&0xfc00u16.to_le_bytes());
        bytes[8192..8194].copy_from_slice(&0x801fu16.to_le_bytes());
        std::fs::write(dir.join("F3006_1.ithmb"), bytes).unwrap();
        let record = |id, dbid, offset| Artwork {
            id,
            dbid,
            thumbnail: Some(Thumb::Ipod {
                rotation: 0,
                items: vec![IpodThumbItem {
                    format_id: 3006,
                    offset,
                    size: 56 * 56 * 2,
                    filename: ":F3006_1.ithmb".into(),
                    width: 1,
                    height: 1,
                    ..Default::default()
                }],
            }),
            ..Default::default()
        };
        let records = [record(64, 10, 0), record(65, 20, 8192)];
        let encoded = crate::serialize_artwork_db(&records, &[]).unwrap();
        std::fs::write(dir.join("ArtworkDB"), &encoded).unwrap();
        let mut db = ItunesDb::new();
        db.set_mountpoint(Some(root.path().to_owned()));
        db.tracks.push(Track {
            id: 7,
            dbid: 10,
            has_artwork: 1,
            ..Default::default()
        });
        assert!(db.track_thumbnail(8, 1, 1).unwrap().is_none());
        assert_eq!(
            db.track_thumbnail(7, 0, 0).unwrap().unwrap().pixels,
            [248, 0, 0]
        );
        db.tracks[0].artwork_id = 64;
        db.tracks[0].mhii_link = 65;
        let shared = db.track_thumbnail_shared(7, 4, 2).unwrap().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &shared,
            &db.track_thumbnail_shared(7, 2, 2).unwrap().unwrap()
        ));
        let copy = db.clone();
        assert!(!std::sync::Arc::ptr_eq(
            &shared,
            &copy.track_thumbnail_shared(7, 2, 2).unwrap().unwrap()
        ));
        db.set_mountpoint(Some(root.path().to_owned()));
        assert!(!std::sync::Arc::ptr_eq(
            &shared,
            &db.track_thumbnail_shared(7, 2, 2).unwrap().unwrap()
        ));
        assert_eq!((shared.width, shared.height), (2, 2));
        assert_eq!(shared.pixels, [0, 0, 248].repeat(4));
        db.tracks[0].mhii_link = 999;
        assert!(db.track_thumbnail(7, 1, 1).unwrap().is_none());
        db.tracks[0].mhii_link = 0;
        assert_eq!(
            db.track_thumbnail(7, -1, -1).unwrap().unwrap().pixels,
            [248, 0, 0]
        );
        db.tracks[0].set_thumbnails_from_data(b"replacement");
        assert!(
            matches!(db.track_thumbnail_source(7).unwrap().as_deref(),Some(Thumb::Memory { data, .. }) if data == b"replacement")
        );
        db.tracks[0].remove_thumbnails();
        assert!(db.track_thumbnail(7, 1, 1).unwrap().is_none());
        assert_eq!(std::fs::read(dir.join("ArtworkDB")).unwrap(), encoded);
    }

    #[test]
    fn track_pixel_cache_shares_sources_and_checks_files() {
        use crate::{Artwork, IpodThumbItem, Thumb};
        use std::sync::Arc;
        let root = tempdir_fixture();
        let control = root.path().join("iPod_Control");
        let dir = control.join("Artwork");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(control.join("Device")).unwrap();
        std::fs::write(control.join("Device/SysInfo"), b"ModelNumStr: MA623\n").unwrap();
        let path = dir.join("F3006_1.ithmb");
        let mut bytes = vec![0; 8192 + 56 * 56 * 2];
        bytes[..2].copy_from_slice(&0xfc00u16.to_le_bytes());
        bytes[8192..8194].copy_from_slice(&0x801fu16.to_le_bytes());
        std::fs::write(&path, &bytes).unwrap();
        let mut db = ItunesDb::new();
        db.set_mountpoint(Some(root.path().to_owned()));
        let mut source = Thumb::ipod_new();
        source.ipod_add_item(IpodThumbItem {
            format_id: 3006,
            size: 56 * 56 * 2,
            filename: ":F3006_1.ithmb".into(),
            width: 1,
            height: 1,
            ..Default::default()
        });
        let first = Artwork {
            id: 64,
            dbid: 1,
            thumbnail: Some(source.clone()),
            ..Default::default()
        };
        let Thumb::Ipod { items, .. } = &mut source else {
            unreachable!();
        };
        items[0].offset = 8192;
        let second = Artwork {
            id: 65,
            dbid: 3,
            thumbnail: Some(source),
            ..Default::default()
        };
        std::fs::write(
            dir.join("ArtworkDB"),
            crate::serialize_artwork_db(&[first, second], &[]).unwrap(),
        )
        .unwrap();
        for (id, artwork_id) in [(1, 64), (2, 64), (3, 65)] {
            db.tracks.push(Track {
                id,
                artwork_id,
                has_artwork: 1,
                ..Default::default()
            });
        }
        let get = |id, w, h| db.track_thumbnail_shared(id, w, h).unwrap().unwrap();
        let start = std::sync::Barrier::new(8);
        let scaled = std::thread::scope(|scope| {
            let requests = [
                (1, 4, 4),
                (2, 4, 8),
                (1, 4, 4),
                (2, 4, 4),
                (1, 0, 0),
                (2, 2, 2),
                (3, 0, 0),
                (3, 3, 3),
            ];
            let workers: Vec<_> = requests
                .into_iter()
                .map(|(id, w, h)| {
                    let start = &start;
                    let get = &get;
                    scope.spawn(move || {
                        start.wait();
                        get(id, w, h)
                    })
                })
                .collect();
            let results: Vec<_> = workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect();
            assert!(results[..4].iter().all(|rgb| Arc::ptr_eq(rgb, &results[0])));
            assert!(Arc::ptr_eq(&results[4], &get(2, 0, 0)));
            assert_eq!(results[4].pixels, [248, 0, 0]);
            assert_eq!(results[5].pixels, [248, 0, 0].repeat(4));
            assert_eq!(results[6].pixels, [0, 0, 248]);
            assert_eq!(results[7].pixels, [0, 0, 248].repeat(9));
            Arc::clone(&results[0])
        });
        let native = get(2, -1, -1);
        assert!(Arc::ptr_eq(&scaled, &get(2, 4, 8)));
        assert!(Arc::ptr_eq(&native, &get(1, 0, 0)));
        assert_eq!(native.pixels, [248, 0, 0]);
        assert_eq!(get(1, 2, 2).pixels, [248, 0, 0].repeat(4));
        let mut owned = db.track_thumbnail(1, 4, 4).unwrap().unwrap();
        owned.pixels.fill(0);
        assert_eq!(get(1, 4, 4).pixels, [248, 0, 0].repeat(16));
        db.clear_artwork_cache();
        assert!(!Arc::ptr_eq(&scaled, &get(1, 4, 4)));
        assert!(!Arc::ptr_eq(&native, &get(2, 0, 0)));
        bytes[..2].copy_from_slice(&0x801fu16.to_le_bytes());
        let next = dir.join("replacement");
        std::fs::write(&next, &bytes).unwrap();
        std::fs::rename(next, &path).unwrap();
        assert_eq!(get(1, 4, 4).pixels, [0, 0, 248].repeat(16));
        assert_eq!(get(2, 0, 0).pixels, [0, 0, 248]);
        std::fs::write(&path, []).unwrap();
        assert!(db.track_thumbnail_shared(1, 4, 4).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(db.track_thumbnail_shared(1, 4, 4).is_err());
        assert_eq!(scaled.pixels, [248, 0, 0].repeat(16));
    }

    #[test]
    fn track_thumbnail_batch_and_thumbnail_stream_match_scalar_and_database_thumbnail_budget() {
        use crate::{Artwork, IpodThumbItem, Thumb};
        use std::{num::NonZeroUsize, sync::Arc};
        let root = tempdir_fixture();
        let control = root.path().join("iPod_Control");
        let dir = control.join("Artwork");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(control.join("Device")).unwrap();
        std::fs::write(control.join("Device/SysInfo"), b"ModelNumStr: MA623\n").unwrap();
        let mut bytes = vec![0; 8192 + 56 * 56 * 2];
        bytes[..2].copy_from_slice(&0xfc00u16.to_le_bytes());
        bytes[8192..8194].copy_from_slice(&0x801fu16.to_le_bytes());
        std::fs::write(dir.join("F3006_1.ithmb"), bytes).unwrap();
        let records = [(64, 0), (65, 8192), (66, 16384)].map(|(id, offset)| {
            let mut thumb = Thumb::ipod_new();
            thumb.ipod_add_item(IpodThumbItem {
                format_id: 3006,
                offset,
                size: 56 * 56 * 2,
                filename: ":F3006_1.ithmb".into(),
                width: 1,
                height: 1,
                ..Default::default()
            });
            Artwork {
                id,
                dbid: u64::from(id),
                thumbnail: Some(thumb),
                ..Default::default()
            }
        });
        std::fs::write(
            dir.join("ArtworkDB"),
            crate::serialize_artwork_db(&records, &[]).unwrap(),
        )
        .unwrap();
        let mut db = ItunesDb::new();
        db.set_mountpoint(Some(root.path().to_owned()));
        for (id, artwork_id) in [(1, 64), (2, 65), (3, 64), (4, 66), (5, 0)] {
            db.tracks.push(Track {
                id,
                artwork_id,
                has_artwork: if artwork_id == 0 { 2 } else { 1 },
                ..Default::default()
            });
        }
        let requests = [
            (2, 3, 3),
            (99, 1, 1),
            (1, 2, 2),
            (4, 1, 1),
            (3, 2, 4),
            (5, 1, 1),
            (1, -2, 1),
            (1, 0, 0),
            (2, 3, 3),
            (99, -2, 1),
        ]
        .map(|(track_id, width, height)| TrackThumbnailRequest {
            track_id,
            width,
            height,
        });
        for limit in [1, 2, usize::MAX] {
            db.clear_artwork_cache();
            let results = db.track_thumbnails_shared(&requests, NonZeroUsize::new(limit).unwrap());
            assert_eq!(results.len(), requests.len());
            assert!(matches!(results[1], Ok(None)));
            assert!(results[3].is_err()); // invalid stored offset
            assert!(matches!(results[5], Ok(None)));
            assert!(results[6].is_err()); // invalid dimensions
            assert!(matches!(results[9], Ok(None))); // scalar Rust precedence
            let rgb = |i: usize| results[i].as_ref().unwrap().as_ref().unwrap();
            assert_eq!(rgb(0).pixels, [0, 0, 248].repeat(9));
            assert_eq!(rgb(2).pixels, [248, 0, 0].repeat(4));
            assert_eq!(rgb(7).pixels, [248, 0, 0]);
            assert!(Arc::ptr_eq(rgb(2), rgb(4))); // shared artwork and normalized size
            assert!(Arc::ptr_eq(rgb(0), rgb(8))); // duplicate request
            for (request, result) in requests.iter().zip(&results) {
                let scalar =
                    db.track_thumbnail_shared(request.track_id, request.width, request.height);
                match (result, scalar) {
                    (Ok(batch), Ok(single)) => assert_eq!(batch, &single),
                    (Err(batch), Err(single)) => {
                        assert_eq!(batch.kind(), single.kind());
                        assert_eq!(batch.to_string(), single.to_string());
                    }
                    _ => panic!("batch and scalar disagree for {request:?}"),
                }
            }
        }
        // Cold and warm cache runs both enforce the exact output budget.
        // 12-byte previews and 3-byte native pixels fit; 27-byte previews do not.
        for limit in [1, 4] {
            db.clear_artwork_cache();
            for _ in 0..2 {
                let mut seen = Vec::new();
                let delivered = db.stream_track_thumbnails(
                    &requests,
                    NonZeroUsize::new(limit).unwrap(),
                    NonZeroUsize::new(12).unwrap(),
                    |index, result| {
                        seen.push(index);
                        match index {
                            0 | 8 => assert!(result
                                .as_ref()
                                .unwrap_err()
                                .to_string()
                                .contains("RGB byte budget")),
                            1 | 5 | 9 => assert!(matches!(result, Ok(None))),
                            3 | 6 => assert!(result.is_err()),
                            2 | 4 => assert_eq!(
                                result.as_ref().unwrap().as_ref().unwrap().pixels,
                                [248, 0, 0].repeat(4)
                            ),
                            7 => assert_eq!(
                                result.as_ref().unwrap().as_ref().unwrap().pixels,
                                [248, 0, 0]
                            ),
                            _ => unreachable!(),
                        }
                        std::ops::ControlFlow::Continue(())
                    },
                );
                assert_eq!(delivered, requests.len());
                seen.sort_unstable();
                assert_eq!(seen, (0..requests.len()).collect::<Vec<_>>());
            }
        }
        // An opt-in database budget includes retained LRU entries and every
        // collection/stream reservation, even across simultaneous batches.
        // The tiny crop still requires reading the entire packed 56x56 record.
        let peak = 56 * 56 * 2 + 3;
        let resize_peak = 64 * 64 * 3 + 3;
        db.set_thumbnail_memory_budget(NonZeroUsize::new(resize_peak - 1));
        assert!(db
            .track_thumbnail_shared(1, 64, 64)
            .unwrap_err()
            .to_string()
            .contains("database working byte budget"));
        db.set_thumbnail_memory_budget(NonZeroUsize::new(resize_peak));
        assert_eq!(
            db.track_thumbnail_shared(1, 64, 64)
                .unwrap()
                .unwrap()
                .pixels
                .len(),
            64 * 64 * 3
        );
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);
        db.clear_artwork_cache();
        db.set_thumbnail_memory_budget(NonZeroUsize::new(peak - 1));
        assert!(db
            .track_thumbnail_shared(1, 0, 0)
            .unwrap_err()
            .to_string()
            .contains("database working byte budget"));
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);
        db.clear_artwork_cache();
        db.set_thumbnail_memory_budget(NonZeroUsize::new(peak));
        assert!(db.thumbnail_memory_usage().cached_bytes <= peak);
        assert!(db.track_thumbnail_shared(4, 1, 1).is_err()); // truncated record
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);
        let req = requests[2]; // 12-byte red preview
        let single = NonZeroUsize::MIN;
        let results = db.track_thumbnails_shared(&[req, req], single);
        assert!(matches!(results[0], Ok(Some(_))));
        assert!(Arc::ptr_eq(
            results[0].as_ref().unwrap().as_ref().unwrap(),
            results[1].as_ref().unwrap().as_ref().unwrap(),
        ));
        let cached = results[0].as_ref().unwrap().as_ref().unwrap().clone();
        // Warm result survives a limit too small for the packed record.
        db.set_thumbnail_memory_budget(NonZeroUsize::new(512));
        let warm = db.track_thumbnail_shared(1, 2, 2).unwrap().unwrap();
        assert!(Arc::ptr_eq(&cached, &warm));
        assert!(db.track_thumbnail_shared(2, 3, 3).is_err());
        db.set_thumbnail_memory_budget(NonZeroUsize::new(peak));
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);
        assert!(db
            .track_thumbnail_shared(2, 64, 64)
            .unwrap_err()
            .to_string()
            .contains("database RGB byte budget"));
        let (ready, entered) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let db = &db;
            let job = scope.spawn(move || {
                db.stream_track_thumbnails(
                    &[req],
                    single,
                    NonZeroUsize::new(24).unwrap(),
                    |_, result| {
                        assert!(matches!(result, Ok(Some(_))));
                        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 12);
                        ready.send(()).unwrap();
                        proceed
                            .recv_timeout(std::time::Duration::from_secs(10))
                            .unwrap();
                        std::ops::ControlFlow::Continue(())
                    },
                )
            });
            entered
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            let duplicate = db.track_thumbnails_shared(&[req, req], single);
            assert!(duplicate.iter().all(|r| r
                .as_ref()
                .unwrap()
                .as_ref()
                .is_some_and(|p| Arc::ptr_eq(p, &cached))));
            assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 12);
            let distinct = db.track_thumbnails_shared(&[requests[0]], single);
            assert!(distinct[0]
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("budget is occupied"));
            // The held callback leaves insufficient space for another cold
            // decode. Clearing the LRU must not release its reservation.
            db.clear_artwork_cache();
            assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 12);
            assert_eq!(db.thumbnail_memory_usage().cached_bytes, 0);
            let busy = db.track_thumbnails_shared(&[req], single);
            assert!(busy[0]
                .as_ref()
                .unwrap_err()
                .to_string()
                .contains("budget is occupied"));
            let second = scope.spawn(|| {
                db.stream_track_thumbnails(
                    &[req],
                    single,
                    NonZeroUsize::new(12).unwrap(),
                    |_, result| {
                        assert!(matches!(result, Ok(Some(_))));
                        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 12);
                        std::ops::ControlFlow::Continue(())
                    },
                )
            });
            release.send(()).unwrap();
            assert_eq!(job.join().unwrap(), 1);
            assert_eq!(second.join().unwrap(), 1);
        });
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);
        // A new resize can also use the retained native pixels at a budget
        // smaller than the packed-record decode peak.
        db.clear_artwork_cache();
        let native = db.track_thumbnail_shared(1, 0, 0).unwrap().unwrap();
        assert_eq!(native.pixels.len(), 3);
        db.set_thumbnail_memory_budget(NonZeroUsize::new(512));
        let resized = db.track_thumbnail_shared(1, 4, 4).unwrap().unwrap();
        assert_eq!(resized.pixels, [248, 0, 0].repeat(16));
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);

        // A resize at an exact-fit budget can share a native delivery's charge.
        db.clear_artwork_cache();
        db.set_thumbnail_memory_budget(NonZeroUsize::new(peak));
        db.track_thumbnail_shared(1, 0, 0).unwrap().unwrap();
        let output = 16 * 16 * 3;
        db.set_thumbnail_memory_budget(NonZeroUsize::new(3 + output));
        let (_, native_lease) = db
            .track_thumbnail_shared_budgeted(1, 0, 0, None, false, &|| false)
            .unwrap()
            .unwrap();
        let (resized, resize_lease) = db
            .track_thumbnail_shared_budgeted(1, 16, 16, None, false, &|| false)
            .unwrap()
            .unwrap();
        assert_eq!(resized.pixels, [248, 0, 0].repeat(16 * 16));
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 3 + output);
        drop((native_lease, resize_lease));
        assert_eq!(db.thumbnail_memory_usage().active_rgb_bytes, 0);
        db.set_thumbnail_memory_budget(NonZeroUsize::new(peak));
        let clone = db.clone();
        assert_eq!(
            clone.thumbnail_memory_usage().limit_bytes,
            NonZeroUsize::new(peak)
        );
        assert_eq!(clone.thumbnail_memory_usage().cached_bytes, 0);
        db.set_mountpoint(Some(root.path().to_owned()));
        assert_eq!(
            db.thumbnail_memory_usage().limit_bytes,
            NonZeroUsize::new(peak)
        );
        db.set_thumbnail_memory_budget(None);
        assert!(db.track_thumbnail_shared(2, 3, 3).unwrap().is_some());
    }

    #[test]
    fn track_pixbuf_preview_uses_cache_and_exact_rgb_budget() {
        use crate::image::{OwnedThumbnailPixels, PixelLayout};
        use std::{num::NonZeroUsize, sync::Arc};
        let mut db = ItunesDb::new();
        let pixels = OwnedThumbnailPixels {
            pixels: vec![20, 40, 60, 128, 80, 100, 120, 0],
            width: 2,
            height: 1,
            layout: PixelLayout::Rgba,
        };
        let mut track = Track {
            id: 5,
            ..Default::default()
        };
        track.set_thumbnails_from_pixels(pixels.clone()).unwrap();
        db.tracks.push(track);
        assert_eq!(db.tracks[0].artwork_size, 8);
        assert_eq!(*db.track_get_thumbnail(5, 0, 0).unwrap().unwrap(), pixels);

        db.set_thumbnail_memory_budget(NonZeroUsize::new(5));
        assert!(db.track_thumbnail_shared(5, 0, 0).is_err());
        db.set_thumbnail_memory_budget(NonZeroUsize::new(6));
        let native = db.track_thumbnail_shared(5, 0, 0).unwrap().unwrap();
        assert_eq!(native.pixels, [20, 40, 60, 80, 100, 120]);
        assert!(Arc::ptr_eq(
            &native,
            &db.track_thumbnail_shared(5, -1, 0).unwrap().unwrap()
        ));
        assert!(db.thumbnail_memory_usage().cached_bytes <= 6);
        let request = TrackThumbnailRequest {
            track_id: 5,
            width: 0,
            height: 0,
        };
        assert_eq!(
            db.stream_track_thumbnails(
                &[request, request],
                NonZeroUsize::MIN,
                NonZeroUsize::new(6).unwrap(),
                |_, result| {
                    assert!(Arc::ptr_eq(
                        &native,
                        result.as_ref().unwrap().as_ref().unwrap()
                    ));
                    std::ops::ControlFlow::Continue(())
                }
            ),
            2
        );
        db.tracks[0]
            .set_thumbnails_from_pixels(OwnedThumbnailPixels {
                pixels: vec![7, 8, 9, 10, 11, 12],
                width: 2,
                height: 1,
                layout: PixelLayout::Rgb,
            })
            .unwrap();
        assert_eq!(
            db.track_thumbnail(5, 0, 0).unwrap().unwrap().pixels,
            [7, 8, 9, 10, 11, 12]
        );
        assert_eq!(native.pixels, [20, 40, 60, 80, 100, 120]);
        db.tracks[0].remove_thumbnails();
        assert!(db.track_get_thumbnail(5, 0, 0).unwrap().is_none());
        assert!(db.track_thumbnail(5, 0, 0).unwrap().is_none());
    }

    #[test]
    fn track_thumbnail_pending_sources_without_mountpoint() {
        if std::env::var_os("RPODLIB_GDK_PIXBUF_PATH").is_none() {
            return;
        }
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 5,
            ..Default::default()
        });
        let bytes = include_bytes!("../tests/fixtures/thumbnail-tiny.png");
        db.tracks[0].set_thumbnails_from_data(bytes);
        let raw = db.track_thumbnail(5, -1, 3).unwrap().unwrap();
        assert_eq!((raw.width, raw.height), (9, 9));
        let scaled = db.track_thumbnail_shared(5, 6, 3).unwrap().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &scaled,
            &db.track_thumbnail_shared(5, 6, 3).unwrap().unwrap()
        ));
        assert_eq!((scaled.width, scaled.height), (6, 3));
        assert_eq!(scaled.pixels.len(), 54);
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/thumbnail-tiny.png"
        );
        assert!(db.tracks[0].set_thumbnails_from_file(path));
        let fit = db.track_thumbnail_shared(5, 6, 3).unwrap().unwrap();
        assert!(std::sync::Arc::ptr_eq(
            &fit,
            &db.track_thumbnail_shared(5, 6, 3).unwrap().unwrap()
        ));
        assert_eq!((fit.width, fit.height), (3, 3));
        assert_eq!(db.track_thumbnail(5, 0, 0).unwrap().unwrap(), raw);
        assert!(db.track_thumbnail(5, -2, 1).is_err());
        use std::{num::NonZeroUsize, ops::ControlFlow};
        let native = TrackThumbnailRequest {
            track_id: 5,
            width: 0,
            height: 0,
        };
        let scaled_request = TrackThumbnailRequest {
            track_id: 5,
            width: 6,
            height: 3,
        };
        let check = |db: &ItunesDb, request, budget, succeeds| {
            assert_eq!(
                db.stream_track_thumbnails(
                    &[request],
                    NonZeroUsize::MIN,
                    NonZeroUsize::new(budget).unwrap(),
                    |_, result| {
                        if succeeds {
                            assert!(
                                result.as_ref().unwrap().as_ref().unwrap().pixels.len() <= budget
                            );
                        } else {
                            assert!(result
                                .as_ref()
                                .unwrap_err()
                                .to_string()
                                .contains("RGB byte budget"));
                        }
                        ControlFlow::Continue(())
                    },
                ),
                1
            );
        };
        // File aspect-fit is smaller than the requested bounds, so it fits
        // a 27-byte budget. Native output is too large for that same budget.
        check(&db, scaled_request, 27, true);
        check(&db, native, 27, false);
        db.clear_artwork_cache();
        check(&db, scaled_request, 27, true);
        check(&db, native, 27, false);
        db.tracks[0].set_thumbnails_from_data(bytes);
        check(&db, scaled_request, 27, false);
        check(&db, scaled_request, 54, true);
        check(&db, scaled_request, 27, false);
        check(&db, native, 242, false);
        check(&db, native, 243, true);
    }

    #[test]
    fn remove_thumbnails_clears_fields() {
        let mut t = Track {
            artwork_size: 4096,
            artwork_count: 1,
            mhii_link: 7,
            has_artwork: 0x01,
            ..Default::default()
        };
        t.remove_thumbnails();
        assert_eq!(t.artwork_size, 0);
        assert_eq!(t.artwork_count, 0);
        assert_eq!(t.mhii_link, 0);
        assert_eq!(t.has_artwork, 0x02);
    }

    #[test]
    fn set_thumbnails_from_data_sets_fields() {
        let mut t = Track::default();
        let data = [0u8; 2048];
        let ok = t.set_thumbnails_from_data(&data);
        assert!(ok);
        assert_eq!(t.artwork_size, 2048);
        assert_eq!(t.artwork_count, 1);
        assert_eq!(t.has_artwork, 0x01);
        assert!(
            matches!(&t.pending_artwork, Some(crate::artwork::Thumb::Memory { data, .. }) if data == &vec![0; 2048])
        );
        assert!(t.has_thumbnails());
    }

    #[test]
    fn set_thumbnails_from_file_existing_file() {
        let path =
            std::env::temp_dir().join(format!("rpodlib-thumb-test-{}.jpg", std::process::id()));
        std::fs::write(&path, b"fakeimage").unwrap();
        let mut t = Track::default();
        let ok = t.set_thumbnails_from_file(path.to_str().unwrap());
        assert!(ok);
        assert_eq!(t.artwork_size, 9); // len("fakeimage")
        assert_eq!(t.artwork_count, 1);
        assert_eq!(t.has_artwork, 0x01);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn set_thumbnails_from_file_missing_file_calls_remove() {
        let mut t = Track {
            artwork_size: 999,
            artwork_count: 3,
            mhii_link: 5,
            has_artwork: 0x01,
            ..Default::default()
        };
        let ok = t.set_thumbnails_from_file("/does/not/exist.jpg");
        assert!(!ok);
        assert_eq!(t.artwork_size, 0);
        assert_eq!(t.artwork_count, 0);
        assert_eq!(t.has_artwork, 0x02);
    }

    #[test]
    fn filename_on_ipod_uses_direct_path_then_case_repair() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-itunesdb-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let actual_dir = root.join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&actual_dir).unwrap();
        let exact_file = actual_dir.join("exact.mp3");
        let repaired_file = actual_dir.join("Song.MP3");
        std::fs::write(&exact_file, b"").unwrap();
        std::fs::write(&repaired_file, b"").unwrap();

        let exact_track = Track {
            ipod_path: Some(":iPod_Control:Music:F00:exact.mp3".into()),
            ..Default::default()
        };
        assert_eq!(exact_track.filename_on_ipod(&root).unwrap(), exact_file);

        let repaired_track = Track {
            ipod_path: Some(":ipod_control:music:f00:song.mp3".into()),
            ..Default::default()
        };
        let requested_file = root
            .join("ipod_control")
            .join("music")
            .join("f00")
            .join("song.mp3");
        let expected_file = if requested_file.exists() {
            requested_file
        } else {
            repaired_file
        };
        assert_eq!(
            repaired_track.filename_on_ipod(&root).unwrap(),
            expected_file
        );

        let missing_track = Track {
            ipod_path: Some(":iPod_Control:Music:F00:missing.mp3".into()),
            ..Default::default()
        };
        assert!(missing_track.filename_on_ipod(&root).is_none());
        assert!(Track::default().filename_on_ipod(&root).is_none());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cp_get_dest_filename_reuses_existing_track_path() {
        let dir = tempdir_fixture();
        let actual_dir = dir.path().join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&actual_dir).unwrap();
        let existing = actual_dir.join("already.mp3");
        std::fs::write(&existing, b"track").unwrap();

        let track = Track {
            ipod_path: Some(":iPod_Control:Music:F00:already.mp3".into()),
            ..Default::default()
        };

        let got = ItunesDb::cp_get_dest_filename(Some(&track), dir.path(), "source.MP3")
            .expect("existing ipod_path should be reused");
        assert_eq!(got, existing);
    }

    #[test]
    fn cp_get_dest_filename_generates_unused_lowercase_suffix() {
        let dir = tempdir_fixture();
        let music = dir.path().join("iPod_Control").join("Music");
        std::fs::create_dir_all(music.join("F00")).unwrap();
        std::fs::create_dir_all(music.join("F01")).unwrap();

        let got = ItunesDb::cp_get_dest_filename(None, dir.path(), "Artist/Song.MP3")
            .expect("destination should be generated");
        assert!(
            got.starts_with(music.join("F00")) || got.starts_with(music.join("F01")),
            "destination should live below one Music/Fnn directory: {}",
            got.display()
        );
        let name = got.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("libgpod"));
        assert!(name.ends_with(".mp3"));
        assert!(!got.exists(), "generated destination must be unused");
    }

    #[test]
    fn cp_file_copies_bytes_to_destination() {
        let dir = tempdir_fixture();
        let source = dir.path().join("source.mp3");
        let dest = dir.path().join("dest.mp3");
        std::fs::write(&source, b"track bytes").unwrap();

        cp_file(&source, &dest).expect("copy should succeed");

        assert_eq!(std::fs::read(&dest).unwrap(), b"track bytes");
    }

    #[test]
    fn cp_file_removes_destination_on_error() {
        let dir = tempdir_fixture();
        let missing_source = dir.path().join("missing.mp3");
        let dest = dir.path().join("dest.mp3");
        std::fs::write(&dest, b"old bytes").unwrap();

        assert!(cp_file(&missing_source, &dest).is_err());

        assert!(
            !dest.exists(),
            "itdb_cp removes the destination path after copy failure"
        );
    }

    #[test]
    fn cp_file_fs_copies_local_to_device_fs() {
        use crate::device_fs::{DeviceFs, LocalFs};
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let source = dir.path().join("source.m4a");
        std::fs::write(&source, b"audio data").unwrap();
        let device_path = dir.path().join("device/music.m4a").to_string_lossy().into_owned();
        std::fs::create_dir_all(dir.path().join("device")).unwrap();

        cp_file_fs(&source, &fs, &device_path).expect("fs copy should succeed");
        assert_eq!(fs.read(&device_path).unwrap(), b"audio data");
    }

    #[test]
    fn cp_file_fs_removes_device_dest_on_error() {
        use crate::device_fs::{DeviceFs, LocalFs};
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let missing = dir.path().join("missing.m4a");
        let device_path = dir.path().join("device/out.m4a").to_string_lossy().into_owned();
        std::fs::create_dir_all(dir.path().join("device")).unwrap();
        fs.write(&device_path, b"old").unwrap();

        assert!(cp_file_fs(&missing, &fs, &device_path).is_err());
        assert!(!fs.exists(&device_path));
    }

    #[test]
    fn cp_get_dest_filename_fs_generates_unused_name() {
        use crate::device_fs::{DeviceFs, LocalFs};
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let root = dir.path().to_string_lossy().into_owned();
        // Set up iPod_Control/Music/F00
        let music = dir.path().join("iPod_Control/Music/F00");
        std::fs::create_dir_all(&music).unwrap();

        let dest = cp_get_dest_filename_fs(&fs, None, &root, "My Song.MP3").unwrap();
        assert!(dest.contains("libgpod"));
        assert!(dest.ends_with(".mp3"), "suffix should be lowercased: {dest}");
        assert!(dest.contains("/F00/"));
    }

    #[test]
    fn cp_track_to_ipod_fs_copies_and_finalizes() {
        use crate::device_fs::{DeviceFs, LocalFs};
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let root = dir.path().to_string_lossy().into_owned();
        let music = dir.path().join("iPod_Control/Music/F00");
        std::fs::create_dir_all(&music).unwrap();

        let mut db = ItunesDb::new();
        let mut track = Track::default();
        track.dbid = 42;
        db.add_track(track, None, false);
        let track_id = db.tracks[0].id;

        let source = dir.path().join("local.m4a");
        std::fs::write(&source, b"media bytes").unwrap();

        db.cp_track_to_ipod_fs(&fs, &root, track_id, &source).unwrap();
        let t = db.track_by_id(track_id).unwrap();
        assert!(t.transferred);
        assert_eq!(t.size, 11);
        assert!(t.ipod_path.is_some());
        let ipod_path = t.ipod_path.as_ref().unwrap();
        assert!(ipod_path.contains("libgpod"), "ipod_path: {ipod_path}");
        assert!(ipod_path.contains(":F00:"), "ipod_path should use colon separators: {ipod_path}");
    }

    #[test]
    fn finalize_copy_updates_track_transfer_fields() {
        let dir = tempdir_fixture();
        let actual_dir = dir.path().join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&actual_dir).unwrap();
        let dest = actual_dir.join("libgpod123456.m4a");
        std::fs::write(&dest, b"hello").unwrap();

        let mut track = Track::default();
        track
            .finalize_copy(dir.path(), &dest)
            .expect("copied destination should finalize");

        assert!(track.transferred);
        assert_eq!(track.size, 5);
        assert_eq!(track.filetype_marker, 0x4d34_4120); // "M4A "
        assert_eq!(
            track.ipod_path.as_deref(),
            Some(":iPod_Control:Music:F00:libgpod123456.m4a")
        );
    }

    #[test]
    fn finalize_copy_rejects_destination_outside_mountpoint() {
        let dir = tempdir_fixture();
        let other = tempdir_fixture();
        let dest = other.path().join("song.mp3");
        std::fs::write(&dest, b"hello").unwrap();

        let mut track = Track::default();
        assert!(track.finalize_copy(dir.path(), &dest).is_err());
        assert!(!track.transferred);
        assert!(track.ipod_path.is_none());
    }

    #[test]
    fn database_count_helpers_match_libgpod_contracts() {
        let db = ItunesDb {
            version: 1,
            tracks: vec![
                Track {
                    id: 1,
                    transferred: true,
                    ..Default::default()
                },
                Track {
                    id: 2,
                    transferred: false,
                    ..Default::default()
                },
                Track {
                    id: 3,
                    transferred: false,
                    ..Default::default()
                },
            ],
            playlists: vec![playlist(1, "Master", vec![1, 2, 3])],
            mhsd5_playlists: vec![],
            ..Default::default()
        };

        assert_eq!(db.tracks_number(), 3);
        assert_eq!(db.tracks_number_nontransferred(), 2);
        assert_eq!(db.playlists_number(), 1);
    }

    fn playlist(id: u64, name: &str, track_ids: Vec<u32>) -> Playlist {
        Playlist {
            id,
            name: name.into(),
            is_master: false,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids,
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        }
    }

    fn playlist_helper_db() -> ItunesDb {
        let mut master = playlist(1, "Master", vec![10, 20, 30]);
        master.is_master = true;
        let mut podcasts = playlist(2, "Podcasts", vec![20]);
        podcasts.is_podcast = true;
        ItunesDb {
            version: 1,
            tracks: vec![
                Track {
                    id: 10,
                    media_type: MEDIA_TYPE_AUDIOBOOK,
                    ..Default::default()
                },
                Track {
                    id: 20,
                    media_type: MEDIA_TYPE_AUDIOBOOK,
                    ..Default::default()
                },
                Track {
                    id: 30,
                    media_type: 0x0000_0001,
                    ..Default::default()
                },
            ],
            playlists: vec![
                master,
                playlist(4, "Books", vec![10, 20]),
                podcasts,
                playlist(5, "Mixed", vec![10, 30]),
            ],
            mhsd5_playlists: vec![],
            ..Default::default()
        }
    }

    #[test]
    fn playlist_new_matches_libgpod_defaults() {
        let normal = Playlist::new("Road", false);
        assert_eq!(normal.id, 0);
        assert_eq!(normal.name, "Road");
        assert_eq!(normal.sort_order, PLAYLIST_SORT_MANUAL);
        assert!(normal.timestamp > 0);
        assert!(!normal.is_spl);
        assert!(normal.spl_pref.is_none());
        assert!(normal.spl_rules.is_none());

        let smart = Playlist::new("Smart", true);
        assert_eq!(smart.id, 0);
        assert!(smart.is_spl);
        let pref = smart.spl_pref.as_ref().unwrap();
        assert!(pref.live_update);
        assert!(pref.check_rules);
        assert!(!pref.check_limits);
        assert_eq!(pref.limit_type, LimitType::Hours);
        assert_eq!(pref.limit_sort, LimitSort::Random);
        assert_eq!(pref.limit_value, 2);
        assert!(!pref.match_checked_only);

        let rules = smart.spl_rules.as_ref().unwrap();
        assert_eq!(rules.match_operator, SplMatch::And);
        assert_eq!(rules.rules.len(), 1);
        let rule = &rules.rules[0];
        assert_eq!(rule.field, SplField(FIELD_ARTIST));
        assert_eq!(rule.action, SplAction(ACTION_CONTAINS));
        assert!(matches!(&rule.value, SplRuleValue::String(s) if s.is_empty()));
    }

    #[test]
    fn add_playlist_assigns_id_and_inserts_at_position() {
        let mut db = playlist_helper_db();
        let mut pl = Playlist::new("Inserted", false);
        pl.sort_order = 0;
        pl.timestamp = 0;

        db.add_playlist(pl, Some(1));

        assert_eq!(db.playlists[1].name, "Inserted");
        assert_ne!(db.playlists[1].id, 0);
        assert_eq!(db.playlists[1].sort_order, PLAYLIST_SORT_MANUAL);
        assert!(db.playlists[1].timestamp > 0);
        assert!(db.playlist_exists(db.playlists[1].id));
    }

    #[test]
    fn add_playlist_preserves_existing_nonzero_id() {
        let mut db = playlist_helper_db();
        let mut pl = Playlist::new("Stable", false);
        pl.id = 0xabc;

        db.add_playlist(pl, None);

        assert_eq!(db.playlists.last().map(|p| p.id), Some(0xabc));
    }

    #[test]
    fn add_mhsd5_playlist_keeps_private_list_separate() {
        let mut db = playlist_helper_db();
        let mut pl = Playlist::new("Private", true);
        pl.mhsd5_type = Some(7);

        db.add_mhsd5_playlist(pl, None);

        assert_eq!(db.playlists_number(), 4);
        assert_eq!(db.mhsd5_playlists_number(), 1);
        assert_eq!(db.mhsd5_playlist_by_index(0).unwrap().name, "Private");
        assert_eq!(db.mhsd5_playlist_by_index(0).unwrap().mhsd5_type, Some(7));
    }

    #[test]
    fn move_and_remove_playlist_operate_on_normal_playlists() {
        let mut db = playlist_helper_db();

        assert!(db.move_playlist(5, Some(1)));
        assert_eq!(
            db.playlists.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![1, 5, 4, 2]
        );

        assert!(db.move_playlist(5, None));
        assert_eq!(
            db.playlists.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![1, 4, 2, 5]
        );

        let removed = db.remove_playlist(4).unwrap();
        assert_eq!(removed.name, "Books");
        assert!(!db.playlist_exists(4));
        assert!(!db.move_playlist(99, Some(0)));
        assert!(db.remove_playlist(99).is_none());
    }

    #[test]
    fn duplicate_for_add_deep_clones_and_resets_id() {
        let mut smart = Playlist::new("Original", true);
        smart.id = 22;
        smart.track_ids = vec![1, 2];

        let dup = smart.duplicate_for_add();

        assert_eq!(dup.id, 0);
        assert_eq!(dup.name, "Original");
        assert_eq!(dup.track_ids, vec![1, 2]);
        assert_eq!(dup.spl_rules.as_ref().unwrap().rules.len(), 1);
        assert_eq!(smart.id, 22);
    }

    #[test]
    fn add_default_spl_rule_inserts_at_position() {
        let mut smart = Playlist::new("Smart", true);
        let rule = SplRule {
            field: SplField(FIELD_ALBUM),
            action: SplAction(ACTION_CONTAINS),
            value: SplRuleValue::String("live".into()),
        };
        smart.add_spl_rule(rule, Some(0));

        let idx = smart.add_default_spl_rule(Some(1));

        let rules = &smart.spl_rules.as_ref().unwrap().rules;
        assert_eq!(idx, 1);
        assert_eq!(rules.len(), 3);
        assert_eq!(rules[0].field, SplField(FIELD_ALBUM));
        assert_eq!(rules[1].field, SplField(FIELD_ARTIST));
        assert_eq!(rules[1].action, SplAction(ACTION_CONTAINS));
        assert!(matches!(&rules[1].value, SplRuleValue::String(s) if s.is_empty()));
    }

    #[test]
    fn add_spl_rule_creates_rule_block_when_absent() {
        let mut playlist = Playlist::new("Manual", false);
        assert!(playlist.spl_rules.is_none());

        playlist.add_spl_rule(SplRule::new_default(), None);

        let rules = playlist.spl_rules.as_ref().unwrap();
        assert_eq!(rules.match_operator, SplMatch::And);
        assert_eq!(rules.rules.len(), 1);
        assert!(!playlist.is_spl);
    }

    #[test]
    fn remove_spl_rule_removes_by_index() {
        let mut smart = Playlist::new("Smart", true);
        smart.add_spl_rule(
            SplRule {
                field: SplField(FIELD_ALBUM),
                action: SplAction(ACTION_CONTAINS),
                value: SplRuleValue::String("studio".into()),
            },
            None,
        );

        let removed = smart.remove_spl_rule(0).unwrap();

        assert_eq!(removed.field, SplField(FIELD_ARTIST));
        assert_eq!(smart.spl_rules.as_ref().unwrap().rules.len(), 1);
        assert!(smart.remove_spl_rule(99).is_none());
    }

    #[test]
    fn copy_spl_rules_from_replaces_destination_rules() {
        let mut src = Playlist::new("Source", true);
        src.spl_pref.as_mut().unwrap().limit_value = 99;
        src.add_spl_rule(
            SplRule {
                field: SplField(FIELD_ALBUM),
                action: SplAction(ACTION_CONTAINS),
                value: SplRuleValue::String("live".into()),
            },
            None,
        );

        let mut dest = Playlist::new("Dest", true);
        dest.spl_pref.as_mut().unwrap().limit_value = 1;
        assert!(dest.copy_spl_rules_from(&src));

        assert_eq!(dest.spl_pref.as_ref().unwrap().limit_value, 99);
        assert_eq!(dest.spl_rules.as_ref().unwrap().rules.len(), 2);

        src.remove_spl_rule(1).unwrap();
        assert_eq!(src.spl_rules.as_ref().unwrap().rules.len(), 1);
        assert_eq!(
            dest.spl_rules.as_ref().unwrap().rules.len(),
            2,
            "copy_spl_rules_from deep-clones the source rules"
        );

        let normal = Playlist::new("Normal", false);
        assert!(!dest.copy_spl_rules_from(&normal));
    }

    #[test]
    fn playlist_lookup_helpers_match_libgpod_contracts() {
        let db = playlist_helper_db();

        assert_eq!(db.playlist_by_index(1).map(|p| p.id), Some(4));
        assert!(db.playlist_by_index(99).is_none());
        assert_eq!(
            db.playlist_by_id(2).map(|p| p.name.as_str()),
            Some("Podcasts")
        );
        assert_eq!(db.playlist_by_name("Books").map(|p| p.id), Some(4));
        assert!(
            db.playlist_by_name("books").is_none(),
            "lookup is exact/case-sensitive"
        );
        assert_eq!(db.master_playlist().map(|p| p.id), Some(1));
        assert_eq!(db.podcasts_playlist().map(|p| p.id), Some(2));
    }

    #[test]
    fn master_playlist_must_be_first_entry() {
        let db = ItunesDb {
            tracks: vec![],
            playlists: vec![playlist(9, "Regular", vec![])],
            mhsd5_playlists: vec![],
            ..Default::default()
        };
        assert!(db.master_playlist().is_none());
    }

    #[test]
    fn playlist_membership_helpers_use_master_when_playlist_missing() {
        let db = playlist_helper_db();
        let books = db.playlist_by_name("Books").unwrap();

        assert!(books.contains_track(10));
        assert!(!books.contains_track(30));
        assert!(db.playlist_contains_track(Some(books), 20));
        assert!(
            db.playlist_contains_track(None, 30),
            "None means master playlist"
        );
        assert_eq!(db.track_playlist_count(10), 2, "master playlist is skipped");
        assert_eq!(db.track_playlist_count(20), 2);
        assert_eq!(db.track_playlist_count(30), 1);
    }

    #[test]
    fn playlist_add_remove_track_ids() {
        let mut pl = playlist(1, "Queue", vec![1, 3]);
        pl.add_track(2, Some(1));
        assert_eq!(pl.track_ids, vec![1, 2, 3]);

        pl.add_track(4, None);
        assert_eq!(pl.track_ids, vec![1, 2, 3, 4]);
        assert!(pl.remove_track(2));
        assert_eq!(pl.track_ids, vec![1, 3, 4]);
        assert!(!pl.remove_track(99));
    }

    #[test]
    fn playlist_is_audiobooks_requires_nonempty_resolved_audiobook_tracks() {
        let db = playlist_helper_db();
        assert!(db.playlist_is_audiobooks(db.playlist_by_name("Books").unwrap()));
        assert!(!db.playlist_is_audiobooks(db.playlist_by_name("Mixed").unwrap()));

        let empty = playlist(10, "Empty", vec![]);
        assert!(!db.playlist_is_audiobooks(&empty));

        let dangling = playlist(11, "Dangling", vec![999]);
        assert!(!db.playlist_is_audiobooks(&dangling));
    }

    // -------------------------------------------------------------------------
    // Slice 23: ItunesDb::new, Track::duplicate, ItunesDb::unlink_track
    // -------------------------------------------------------------------------

    #[test]
    fn itunesdb_new_sets_libgpod_defaults() {
        let db = ItunesDb::new();
        assert_eq!(db.version, 0x13, "version must be 0x13 matching itdb_new()");
        assert_ne!(db.id, 0, "id must be randomly generated");
        assert_ne!(db.pid, 0, "pid must be randomly generated");
        assert_eq!(db.lang, 0x656e, "lang must be 0x656e ('en')");
        assert_eq!(db.platform, 1, "platform must be 1 (macOS)");
        assert_eq!(db.tz_offset, 0);
        assert!(db.genius_cuid.is_none());
        assert!(db.tracks.is_empty());
        assert!(db.playlists.is_empty());
        assert!(db.mhsd5_playlists.is_empty());
    }

    #[test]
    fn itunesdb_new_id_and_pid_are_distinct() {
        let db = ItunesDb::new();
        assert_ne!(
            db.id, db.pid,
            "id and pid within one new() call must differ"
        );
    }

    #[test]
    fn track_duplicate_deep_clones_all_string_fields() {
        let original = Track {
            id: 7,
            title: Some("Hello".into()),
            artist: Some("World".into()),
            album: Some("Album".into()),
            chapterdata: Some(crate::chapterdata::ChapterData {
                chapters: vec![crate::chapterdata::Chapter {
                    startpos: 1000,
                    chaptertitle: Some("Ch 1".into()),
                }],
            }),
            ..Default::default()
        };
        let dup = original.duplicate();
        assert_eq!(dup.id, 7);
        assert_eq!(dup.title, original.title);
        assert_eq!(dup.artist, original.artist);
        assert_eq!(dup.album, original.album);
        assert_eq!(dup.chapterdata.as_ref().unwrap().chapters[0].startpos, 1000);
    }

    #[test]
    fn unlink_track_removes_from_db_but_leaves_playlist_ids() {
        let mut db = ItunesDb {
            version: 1,
            tracks: vec![
                Track {
                    id: 1,
                    ..Default::default()
                },
                Track {
                    id: 2,
                    ..Default::default()
                },
            ],
            playlists: vec![{
                let mut pl = playlist(10, "All", vec![1, 2]);
                pl.is_master = true;
                pl
            }],
            mhsd5_playlists: vec![],
            ..Default::default()
        };

        let unlinked = db.unlink_track(1);
        assert!(unlinked.is_some());
        assert_eq!(unlinked.unwrap().id, 1);
        assert_eq!(db.tracks.len(), 1, "track removed from tracks list");
        assert_eq!(
            db.playlists[0].track_ids,
            vec![1, 2],
            "playlist still contains the now-absent ID (dangling)"
        );

        assert!(db.unlink_track(99).is_none(), "missing ID returns None");
    }

    #[test]
    fn parse_mhbd_stores_pid_lang_platform() {
        // Build a minimal mhbd with platform=2 (Windows), lang=0x6465 ('de'),
        // pid=0xDEAD_BEEF_CAFE_BABE, version=0x13, one empty mhsd type-1
        // section, and one empty mhsd type-2 section.
        let mut hdr = vec![0u8; 0x60];
        hdr[0..4].copy_from_slice(b"mhbd");
        let hdr_len: u32 = 0x60;
        hdr[4..8].copy_from_slice(&hdr_len.to_le_bytes()); // header_len
        hdr[8..12].copy_from_slice(&(0x60u32 + 2 * 0x10).to_le_bytes()); // total_len (unused)
        hdr[0x10..0x14].copy_from_slice(&0x13u32.to_le_bytes()); // version
        hdr[0x14..0x18].copy_from_slice(&2u32.to_le_bytes()); // mhsd_count
        hdr[0x18..0x20].copy_from_slice(&0xBEEF_CAFEu64.to_le_bytes()); // id (8 bytes)
        hdr.resize(0x60, 0);
        hdr[0x20..0x22].copy_from_slice(&2u16.to_le_bytes()); // platform = Windows
        hdr[0x46..0x48].copy_from_slice(&0x6465u16.to_le_bytes()); // lang = 'de'
        hdr[0x48..0x50].copy_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_le_bytes()); // pid

        // Append mhsd type-1 (track list, empty mhlt with 0 tracks).
        // mhsd: magic(4) + hdr_len(4) + total_len(4) + type(4)
        // mhlt: magic(4) + hdr_len(4) + total_len(4) + track_count(4)
        let mhlt = {
            let mut b = vec![0u8; 0x10];
            b[0..4].copy_from_slice(b"mhlt");
            b[4..8].copy_from_slice(&0x10u32.to_le_bytes());
            b[8..12].copy_from_slice(&0x10u32.to_le_bytes());
            b[12..16].copy_from_slice(&0u32.to_le_bytes());
            b
        };
        let mhsd1 = {
            let total = 0x10u32 + mhlt.len() as u32;
            let mut b = vec![0u8; 0x10];
            b[0..4].copy_from_slice(b"mhsd");
            b[4..8].copy_from_slice(&0x10u32.to_le_bytes());
            b[8..12].copy_from_slice(&total.to_le_bytes());
            b[12..16].copy_from_slice(&1u32.to_le_bytes());
            b.extend_from_slice(&mhlt);
            b
        };
        // mhsd type-2 (playlist list, empty mhlp with 0 playlists).
        let mhlp = {
            let mut b = vec![0u8; 0x10];
            b[0..4].copy_from_slice(b"mhlp");
            b[4..8].copy_from_slice(&0x10u32.to_le_bytes());
            b[8..12].copy_from_slice(&0x10u32.to_le_bytes());
            b[12..16].copy_from_slice(&0u32.to_le_bytes());
            b
        };
        let mhsd2 = {
            let total = 0x10u32 + mhlp.len() as u32;
            let mut b = vec![0u8; 0x10];
            b[0..4].copy_from_slice(b"mhsd");
            b[4..8].copy_from_slice(&0x10u32.to_le_bytes());
            b[8..12].copy_from_slice(&total.to_le_bytes());
            b[12..16].copy_from_slice(&2u32.to_le_bytes());
            b.extend_from_slice(&mhlp);
            b
        };

        let mut data = hdr;
        data.extend_from_slice(&mhsd1);
        data.extend_from_slice(&mhsd2);

        let db = ItunesDb::parse(&data).unwrap();
        assert_eq!(db.version, 0x13);
        assert_eq!(db.platform, 2, "Windows platform");
        assert_eq!(db.lang, 0x6465, "German language code");
        assert_eq!(db.pid, 0xDEAD_BEEF_CAFE_BABE, "library persistent ID");
        assert!(db.genius_cuid.is_none());
    }

    // ---- Serialize / round-trip tests (Slice 24) ----

    /// Helper: build a minimal master playlist for round-trip tests.
    fn make_master_playlist(track_ids: Vec<u32>) -> Playlist {
        Playlist {
            id: 1,
            name: "Library".to_owned(),
            is_master: true,
            is_podcast: false,
            sort_order: PLAYLIST_SORT_MANUAL,
            timestamp: 0,
            track_ids,
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        }
    }

    #[test]
    fn round_trip_empty_db() {
        let mut db = ItunesDb::new();
        db.add_playlist(make_master_playlist(vec![]), None);
        let bytes = db.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");
        assert_eq!(parsed.tracks.len(), 0);
        assert_eq!(parsed.playlists.len(), 1);
    }

    #[test]
    fn round_trip_with_tracks() {
        let mut db = ItunesDb::new();
        let track = Track {
            id: 99,
            title: Some("Test Song".into()),
            artist: Some("Test Artist".into()),
            album: Some("Test Album".into()),
            sample_rate: 44100,
            duration_ms: 12345,
            dbid: 0xABCD,
            ..Default::default()
        };
        db.tracks.push(track);
        db.add_playlist(make_master_playlist(vec![99]), None);

        let bytes = db.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");

        assert_eq!(parsed.tracks.len(), 1);
        let t = &parsed.tracks[0];
        assert_eq!(t.title.as_deref(), Some("Test Song"));
        assert_eq!(t.artist.as_deref(), Some("Test Artist"));
        assert_eq!(t.album.as_deref(), Some("Test Album"));
        assert_eq!(t.duration_ms, 12345);
        assert_eq!(t.sample_rate, 44100);
    }

    /// Each `mhip` of the playlist section of `section_type`, by playlist: bytes 12 to 36 as numbers.
    fn written_entries(bytes: &[u8], section_type: u32) -> Vec<(bool, Vec<[u32; 6]>)> {
        let r = Reader::from_bytes(bytes).unwrap();
        let number = |at: usize| r.u32_at(at).unwrap() as usize;
        let section = find_mhsd(&r, section_type, number(4), number(0x14)).unwrap();
        let list = section + number(section + 4);
        let mut at = list + number(list + 4);
        let playlists = (0..number(list + 8)).map(|_| {
            assert!(r.check_magic(at, b"mhyp"));
            let (start, end) = (at, at + number(at + 8));
            at += number(at + 4);
            for _ in 0..number(start + 12) {
                at += number(at + 8);
            }
            let entries = (0..number(start + 16)).map(|_| {
                assert!(r.check_magic(at, b"mhip"));
                let fields = std::array::from_fn(|i| number(at + 12 + 4 * i) as u32);
                at += number(at + 8);
                fields
            });
            let entries = entries.collect();
            assert_eq!(at, end);
            (number(start + 20) == 1, entries)
        });
        let playlists = playlists.collect();
        assert_eq!(at, section + number(section + 8));
        playlists
    }

    fn db_with_podcasts() -> ItunesDb {
        let mut db = ItunesDb::new();
        for (id, album) in [(100, None), (200, Some("Show A")), (300, Some("Show B")), (400, Some("Show A"))] {
            db.tracks.push(Track {
                id,
                dbid: id.into(),
                album: album.map(str::to_owned),
                ..Default::default()
            });
        }
        db.add_playlist(make_master_playlist(vec![100, 200, 300, 400]), None);
        let mut mine = Playlist::new("Mine", false);
        mine.track_ids = vec![300, 100, 300];
        db.add_playlist(mine, None);
        let mut podcasts = Playlist::new("Podcasts", false);
        podcasts.is_podcast = true;
        podcasts.track_ids = vec![200, 300, 400];
        db.add_playlist(podcasts, None);
        db
    }

    #[test]
    fn playlist_entries_are_written_as_libgpod_does_in_both_sections() {
        let bytes = db_with_podcasts().serialize().unwrap();
        // Child count, group flag, group id, track, timestamp, group of the entry.
        let plain = |tracks: &[u32]| tracks.iter().map(|id| [1, 0, 0, *id, 0, 0]).collect::<Vec<_>>();
        let (master, mine) = ((true, plain(&[1, 2, 3, 4])), (false, plain(&[3, 1, 3])));
        assert_eq!(
            written_entries(&bytes, 2),
            [master.clone(), mine.clone(), (false, plain(&[2, 3, 4]))]
        );
        // Podcasts are grouped by show here; the ids follow those of the tracks.
        let grouped = vec![
            [1, 256, 5, 0, 0, 0],
            [1, 0, 6, 2, 0, 5],
            [1, 0, 7, 4, 0, 5],
            [1, 256, 8, 0, 0, 0],
            [1, 0, 9, 3, 0, 8],
        ];
        assert_eq!(written_entries(&bytes, 3), [master, mine, (false, grouped)]);
    }

    /// Type and bytes of each `mhod` of a playlist of the section of type 2.
    fn written_mhods(bytes: &[u8], playlist: usize) -> Vec<(u32, Vec<u8>)> {
        let r = Reader::from_bytes(bytes).unwrap();
        let number = |at: usize| r.u32_at(at).unwrap() as usize;
        let section = find_mhsd(&r, 2, number(4), number(0x14)).unwrap();
        let mut at = section + number(section + 4);
        at += number(at + 4);
        for _ in 0..playlist {
            at += number(at + 8);
        }
        let count = number(at + 12);
        at += number(at + 4);
        (0..count)
            .map(|_| {
                assert!(r.check_magic(at, b"mhod"));
                let mhod = bytes[at..at + number(at + 8)].to_vec();
                at += mhod.len();
                (u32::from_le_bytes(mhod[12..16].try_into().unwrap()), mhod)
            })
            .collect()
    }

    fn numbers(bytes: &[u8]) -> Vec<u32> {
        bytes
            .chunks_exact(4)
            .map(|four| u32::from_le_bytes(four.try_into().unwrap()))
            .collect()
    }

    /// An iPod showed the tracks but did not play them while the first of these was 0.
    #[test]
    fn strings_say_that_they_are_utf_16() {
        let mut db = db_with_podcasts();
        db.tracks[0].ipod_path = Some(":iPod_Control:Music:F00:A.mp3".into());
        db.tracks[0].artist = Some("Someone".into());
        let bytes = db.serialize().unwrap();
        let mut strings = 0;
        for at in 0..bytes.len() - 40 {
            let kind = u32::from_le_bytes(bytes[at + 12..at + 16].try_into().unwrap());
            if &bytes[at..at + 4] == b"mhod" && (kind < 32 || kind >= 200) {
                let fields = numbers(&bytes[at + 8..at + 40]);
                assert_eq!(fields[0], fields[5] + 40);
                assert_eq!((fields[4], fields[6], fields[7]), (1, 1, 0), "type {kind}");
                strings += 1;
            }
        }
        assert!(strings > 10, "{strings}");
    }

    #[test]
    fn sections_are_written_as_libgpod_does() {
        let mut db = db_with_podcasts();
        db.genius_cuid = Some("0123".into());
        let bytes = db.serialize().unwrap();
        let r = Reader::from_bytes(&bytes).unwrap();
        let number = |at: usize| r.u32_at(at).unwrap() as usize;
        let (mut at, mut kinds) = (number(4), Vec::new());
        for _ in 0..number(0x14) {
            assert_eq!(number(at + 4), 96);
            kinds.push(number(at + 12));
            // Sections without content have an empty list.
            if [6, 10].contains(&number(at + 12)) {
                assert_eq!(number(at + 8), 96 + 92);
                assert!(r.check_magic(at + 96, b"mhlt"));
                assert_eq!((number(at + 100), number(at + 104)), (92, 0));
            }
            at += number(at + 8);
        }
        assert_eq!(at, bytes.len());
        kinds.sort();
        assert_eq!(kinds, [1, 2, 3, 4, 5, 6, 8, 9, 10]);
        assert_eq!(ItunesDb::parse(&bytes).unwrap().genius_cuid.as_deref(), Some("0123"));
    }

    #[test]
    fn playlists_have_view_settings_and_the_main_one_sorting_indexes() {
        let mut db = ItunesDb::new();
        for (id, title, artist, album, disc, number) in [
            (1, "b", "The Band", "Z", 2, 1),
            (2, "Élan", "abba", "Y", 1, 2),
            (3, "10 more", "Zed", "Y", 1, 1),
            (4, "a", "", "Z", 1, 9),
            (5, "A podcast", "Nobody", "Show", 1, 1),
        ] {
            db.tracks.push(Track {
                id,
                dbid: id.into(),
                title: Some(title.into()),
                artist: Some(artist.into()).filter(|s: &String| !s.is_empty()),
                album: Some(album.into()),
                disc_number: disc,
                track_number: number,
                ..Default::default()
            });
        }
        // The index counts the members of this playlist.
        db.add_playlist(make_master_playlist(vec![1, 2, 3, 4]), None);
        let mut mine = Playlist::new("Mine", false);
        mine.track_ids = vec![1];
        db.add_playlist(mine, None);
        let bytes = db.serialize().unwrap();

        let kinds = |list: &[(u32, Vec<u8>)]| list.iter().map(|m| m.0).collect::<Vec<_>>();
        let mine = written_mhods(&bytes, 1);
        assert_eq!(kinds(&mine), [1, 100]);
        assert_eq!(mine[1].1.len(), 648);
        assert_eq!(numbers(&mine[1].1)[10..15], [0x010084, 5, 9, 3, 0x120001]);

        let main = written_mhods(&bytes, 0);
        assert_eq!(kinds(&main), [1, 100, 52, 53, 52, 53, 52, 53, 52, 53, 52, 53]);
        let index = |at: usize| {
            let (order, jumps) = (numbers(&main[at].1), numbers(&main[at + 1].1));
            assert_eq!((order[6], order[7]), (jumps[6], 4));
            assert_eq!(jumps[7] as usize, (jumps.len() - 10) / 3);
            let letter = |n: u32| char::from_u32(n).unwrap();
            let jumps = jumps[10..].chunks(3).map(|j| (letter(j[0]), j[1], j[2]));
            (order[6], order[18..].to_vec(), jumps.collect::<Vec<_>>())
        };
        assert_eq!(index(2), (3, vec![2, 3, 0, 1], vec![('0', 0, 1), ('A', 1, 1), ('B', 2, 1), ('É', 3, 1)]));
        assert_eq!(index(4), (5, vec![3, 1, 0, 2], vec![('0', 0, 1), ('A', 1, 1), ('B', 2, 1), ('Z', 3, 1)]));
        assert_eq!(index(6), (4, vec![2, 1, 3, 0], vec![('Y', 0, 2), ('Z', 2, 2)]));
        assert_eq!(index(8), (7, vec![3, 1, 0, 2], vec![('0', 0, 4)]));
        assert_eq!(index(10), (0x12, vec![2, 1, 3, 0], vec![('0', 0, 4)]));
    }

    #[test]
    fn positions_of_entries_are_as_long_as_in_libgpod() {
        let bytes = db_with_podcasts().serialize().unwrap();
        let positions: Vec<_> = (0..bytes.len() - 16)
            .filter(|&at| &bytes[at..at + 4] == b"mhip")
            .map(|at| numbers(&bytes[at + 76..at + 88]))
            .filter(|mhod| mhod[2] != 0 && mhod[1] == 24)
            .collect();
        assert!(positions.iter().filter(|mhod| mhod[2] == 44).count() >= 20);
    }

    #[test]
    fn round_trip_playlist_members() {
        let parsed = ItunesDb::parse(&db_with_podcasts().serialize().unwrap()).unwrap();
        let members = |db: &ItunesDb| db.playlists.iter().map(|p| p.track_ids.clone()).collect::<Vec<_>>();
        assert_eq!(members(&parsed), [vec![1, 2, 3, 4], vec![3, 1, 3], vec![2, 4, 3]]);
        let again = ItunesDb::parse(&parsed.serialize().unwrap()).unwrap();
        assert_eq!(members(&again), members(&parsed));
    }

    #[test]
    fn members_that_are_no_track_are_not_written() {
        let mut db = db_with_podcasts();
        // 2 is no track here, but becomes the id of another one in the file.
        db.playlists[1].track_ids = vec![2, 0, 300];
        db.playlists[2].track_ids = vec![2, 200];
        let parsed = ItunesDb::parse(&db.serialize().unwrap()).unwrap();
        assert_eq!(parsed.playlists[1].track_ids, [3]);
        assert_eq!(parsed.playlists[2].track_ids, [2]);
    }

    #[test]
    fn round_trip_track_ids_reassigned() {
        let mut db = ItunesDb::new();
        for i in 1u32..=3 {
            db.tracks.push(Track {
                id: i * 100, // non-sequential IDs
                dbid: i as u64,
                ..Default::default()
            });
        }
        let bytes = db.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");

        assert_eq!(parsed.tracks.len(), 3);
        assert_eq!(parsed.tracks[0].id, 1);
        assert_eq!(parsed.tracks[1].id, 2);
        assert_eq!(parsed.tracks[2].id, 3);
    }

    #[test]
    fn round_trip_checked_bit_inverted() {
        let mut db_checked = ItunesDb::new();
        db_checked.tracks.push(Track {
            id: 1,
            checked: true,
            dbid: 1,
            ..Default::default()
        });
        db_checked.add_playlist(make_master_playlist(vec![1]), None);

        let bytes = db_checked.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");
        assert!(parsed.tracks[0].checked, "checked=true should round-trip");

        let mut db_unchecked = ItunesDb::new();
        db_unchecked.tracks.push(Track {
            id: 1,
            checked: false,
            dbid: 2,
            ..Default::default()
        });
        db_unchecked.add_playlist(make_master_playlist(vec![1]), None);

        let bytes2 = db_unchecked.serialize().expect("serialize should succeed");
        let parsed2 = ItunesDb::parse(&bytes2).expect("parse should succeed");
        assert!(
            !parsed2.tracks[0].checked,
            "checked=false should round-trip"
        );
    }

    #[test]
    fn serialize_mhbd_magic() {
        let db = ItunesDb::new();
        let bytes = db.serialize().expect("serialize should succeed");
        assert_eq!(&bytes[0..4], b"mhbd", "should start with mhbd magic");
        assert!(bytes.len() >= 244, "should be at least mhbd header size");
    }

    #[test]
    fn round_trip_smart_playlist_pref_and_rules() {
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 42,
            title: Some("Smart Match".into()),
            artist: Some("ABBA".into()),
            checked: true,
            dbid: 42,
            ..Default::default()
        });
        db.add_playlist(make_master_playlist(vec![42]), None);

        let mut smart = Playlist::new("ABBA Picks", true);
        smart.id = 7;
        smart.spl_pref = Some(SplPref {
            live_update: true,
            check_rules: true,
            check_limits: true,
            limit_type: LimitType::Songs,
            limit_sort: LimitSort::LowestRating,
            limit_value: 12,
            match_checked_only: true,
        });
        smart.spl_rules = Some(SplRules {
            unk004: 0xCAFE,
            match_operator: SplMatch::And,
            rules: vec![SplRule {
                field: SplField(FIELD_ARTIST),
                action: SplAction(ACTION_IS_STRING),
                value: SplRuleValue::String("ABBA".into()),
            }],
        });
        db.add_playlist(smart, None);

        let bytes = db.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");
        let smart = parsed
            .playlist_by_name("ABBA Picks")
            .expect("smart playlist");

        assert!(smart.is_spl);
        let pref = smart.spl_pref.as_ref().expect("SPL pref should survive");
        assert!(pref.live_update);
        assert!(pref.check_rules);
        assert!(pref.check_limits);
        assert_eq!(pref.limit_type, LimitType::Songs);
        assert_eq!(pref.limit_sort, LimitSort::LowestRating);
        assert_eq!(pref.limit_value, 12);
        assert!(pref.match_checked_only);

        let rules = smart.spl_rules.as_ref().expect("SPL rules should survive");
        assert_eq!(rules.unk004, 0xCAFE);
        assert_eq!(rules.match_operator, SplMatch::And);
        assert_eq!(rules.rules.len(), 1);
        let rule = &rules.rules[0];
        assert_eq!(rule.field, SplField(FIELD_ARTIST));
        assert_eq!(rule.action, SplAction(ACTION_IS_STRING));
        let SplRuleValue::String(s) = &rule.value else {
            panic!("expected string SPL rule");
        };
        assert_eq!(s, "ABBA");
    }

    #[test]
    fn round_trip_mhsd5_playlist_type_without_members() {
        let mut db = ItunesDb::new();
        let mut private = Playlist::new("Rentals", true);
        private.id = 99;
        private.track_ids = vec![1, 2, 3];
        private.mhsd5_type = Some(6);
        db.add_mhsd5_playlist(private, None);

        let bytes = db.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");

        assert_eq!(parsed.mhsd5_playlists_number(), 1);
        let private = parsed.mhsd5_playlist_by_index(0).unwrap();
        assert_eq!(private.name, "Rentals");
        assert_eq!(private.mhsd5_type, Some(6));
        assert!(private.is_spl);
        assert!(
            private.track_ids.is_empty(),
            "libgpod writes type-5 playlist mhip_count as zero"
        );
    }

    #[test]
    fn playlist_is_mpl_and_is_podcasts_read_flags() {
        let master = Playlist {
            is_master: true,
            is_podcast: false,
            ..Playlist::new("Master", false)
        };
        assert!(master.is_mpl());
        assert!(!master.is_podcasts());

        let pods = Playlist {
            is_master: false,
            is_podcast: true,
            ..Playlist::new("Podcasts", false)
        };
        assert!(!pods.is_mpl());
        assert!(pods.is_podcasts());
    }

    #[test]
    fn set_mpl_and_set_podcasts_write_flags() {
        let mut pl = Playlist::new("Test", false);
        assert!(!pl.is_mpl());
        assert!(!pl.is_podcasts());

        pl.set_mpl();
        assert!(pl.is_master);
        assert!(pl.is_mpl());

        let mut pl2 = Playlist::new("Pods", false);
        pl2.set_podcasts();
        assert!(pl2.is_podcast);
        assert!(pl2.is_podcasts());
    }

    #[test]
    fn playlist_by_id_mut_allows_in_place_modification() {
        let mut db = ItunesDb::new();
        let pl = Playlist {
            id: 42,
            ..Playlist::new("Editable", false)
        };
        db.playlists.push(pl);

        let found = db.playlist_by_id_mut(42).unwrap();
        found.set_mpl();
        assert!(db.playlists[0].is_master);

        assert!(db.playlist_by_id_mut(99).is_none());
    }

    #[test]
    fn write_file_round_trips_database() {
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            title: Some("File Round-Trip".into()),
            dbid: 0x1234,
            ..Default::default()
        });
        db.add_playlist(make_master_playlist(vec![1]), None);

        let dir = std::env::temp_dir();
        let path = dir.join("rpodlib_write_file_test.itdb");
        db.write_file(&path).expect("write_file should succeed");

        let parsed = ItunesDb::parse_file(&path).expect("parse_file should read back");
        assert_eq!(parsed.tracks.len(), 1);
        assert_eq!(parsed.tracks[0].title.as_deref(), Some("File Round-Trip"));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn write_file_produces_mhbd_header() {
        let db = ItunesDb::new();
        let dir = std::env::temp_dir();
        let path = dir.join("rpodlib_write_file_magic_test.itdb");
        db.write_file(&path).expect("write_file should succeed");

        let bytes = std::fs::read(&path).expect("should be readable");
        assert_eq!(
            &bytes[0..4],
            b"mhbd",
            "written file should start with mhbd magic"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn write_compressed_file_round_trips_and_sets_header() {
        let dir = tempdir_fixture();
        let path = dir.path().join("iTunesCDB");
        let mut db = ItunesDb::new();
        db.add_track(
            Track {
                title: Some("Compressed track".into()),
                ..Track::default()
            },
            None,
            false,
        );
        db.write_compressed_file(&path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"mhbd");
        assert_eq!(bytes[0xa8], 1);
        assert_eq!(
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,
            bytes.len()
        );
        let parsed = ItunesDb::parse_file(&path).unwrap();
        assert_eq!(parsed.tracks[0].title.as_deref(), Some("Compressed track"));
    }

    #[test]
    fn prepared_album_and_artist_ids_match_binary_records() {
        let mut db = ItunesDb::new();
        db.tracks = vec![
            Track {
                id: 1,
                dbid: 10,
                album: Some("Album".into()),
                artist: Some("Artist".into()),
                ..Track::default()
            },
            Track {
                id: 2,
                dbid: 11,
                album: Some("Album".into()),
                artist: Some("Artist".into()),
                ..Track::default()
            },
        ];
        let (bytes, ids) = db.serialize_prepared().unwrap();
        assert_eq!(ids.album_sql_ids[0], ids.album_sql_ids[1]);
        assert_eq!(ids.artist_sql_ids[0], ids.artist_sql_ids[1]);
        assert_eq!(ids.composer_sql_ids[0], ids.composer_sql_ids[1]);
        for (tag, header, id) in [
            (b"mhia", 88u32, ids.album_sql_ids[0]),
            (b"mhii", 80u32, ids.artist_sql_ids[0]),
        ] {
            let pos = bytes.windows(4).position(|bytes| bytes == tag).unwrap();
            assert_eq!(
                u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()),
                header
            );
            assert_eq!(
                u64::from_le_bytes(bytes[pos + 20..pos + 28].try_into().unwrap()),
                id
            );
            assert_ne!(
                u32::from_le_bytes(bytes[pos + 12..pos + 16].try_into().unwrap()),
                0
            );
        }
        assert_eq!(ItunesDb::parse(&bytes).unwrap().tracks.len(), 2);
    }

    #[test]
    fn artwork_ids_associate_by_dbid_then_sparse_link() {
        use std::sync::Arc;
        let mut db = ItunesDb::new();
        db.tracks = vec![
            Track {
                dbid: 10,
                mhii_link: 99,
                has_artwork: 1,
                ..Track::default()
            },
            Track {
                dbid: 11,
                mhii_link: 123,
                has_artwork: 1,
                ..Track::default()
            },
            Track {
                dbid: 12,
                ..Track::default()
            },
        ];
        let images = vec![
            Arc::new(crate::artwork::Artwork {
                id: 33,
                dbid: 10,
                ..Default::default()
            }),
            Arc::new(crate::artwork::Artwork {
                id: 99,
                dbid: 12,
                ..Default::default()
            }),
        ];
        db.associate_artwork_ids(&images);
        assert_eq!(db.tracks[0].artwork_id, 99);
        assert_eq!(db.tracks[1].artwork_id, 0);
        assert_eq!(db.tracks[1].has_artwork, 2);
        assert_eq!(db.tracks[2].artwork_id, 99);
    }

    #[test]
    fn associate_itunesdb_artwork_matches_c_edge_cases() {
        use std::sync::Arc;
        // Mirrors mhfd_associate_itunesdb_artwork: duplicate dbids resolve to
        // the last track (g_hash_table_insert overwrite), a sparse mhii_link
        // overrides the dbid-derived association, and a dangling mhii_link
        // clears the track exactly like itdb_track_remove_thumbnails.
        let mut db = ItunesDb::new();
        db.tracks = vec![
            Track {
                dbid: 10,
                mhii_link: 50,
                has_artwork: 1,
                artwork_size: 1234,
                artwork_count: 2,
                ..Track::default()
            },
            Track {
                dbid: 10, // duplicate dbid: last track wins in both models
                has_artwork: 1,
                ..Track::default()
            },
            Track {
                dbid: 11,
                mhii_link: 999, // dangling link
                has_artwork: 1,
                artwork_size: 77,
                artwork_count: 1,
                ..Track::default()
            },
            Track {
                dbid: 12,
                has_artwork: 1,
                ..Track::default()
            },
        ];
        let images = vec![
            Arc::new(crate::artwork::Artwork {
                id: 50,
                dbid: 10,
                ..Default::default()
            }),
            Arc::new(crate::artwork::Artwork {
                id: 60,
                dbid: 12,
                ..Default::default()
            }),
            Arc::new(crate::artwork::Artwork {
                id: 70,
                dbid: 424_242, // no matching track: ignored
                ..Default::default()
            }),
        ];
        db.associate_itunesdb_artwork(&images);
        // Track 0: dbid link would give id 50, mhii_link 50 agrees.
        assert_eq!(db.tracks[0].artwork_id, 50);
        assert_eq!(db.tracks[0].has_artwork, 1);
        // Track 1: duplicate dbid wins the legacy link, no mhii_link.
        assert_eq!(db.tracks[1].artwork_id, 50);
        // Track 2: dangling mhii_link -> remove_thumbnails clears everything.
        assert_eq!(db.tracks[2].artwork_id, 0);
        assert_eq!(db.tracks[2].mhii_link, 0);
        assert_eq!(db.tracks[2].artwork_size, 0);
        assert_eq!(db.tracks[2].artwork_count, 0);
        assert_eq!(db.tracks[2].has_artwork, 2);
        // Track 3: legacy dbid link only.
        assert_eq!(db.tracks[3].artwork_id, 60);
    }

    #[test]
    fn associate_itunesdb_artwork_sparse_link_overrides_dbid() {
        use std::sync::Arc;
        // A sparse mhii_link pointing at a different record than the dbid
        // match replaces the association (C: track->artwork->id !=
        // mhii_link -> track->artwork = duplicate of the linked record).
        let mut db = ItunesDb::new();
        db.tracks = vec![Track {
            dbid: 10,
            mhii_link: 60,
            has_artwork: 1,
            ..Track::default()
        }];
        let images = vec![
            Arc::new(crate::artwork::Artwork {
                id: 50,
                dbid: 10,
                ..Default::default()
            }),
            Arc::new(crate::artwork::Artwork {
                id: 60,
                dbid: 12,
                ..Default::default()
            }),
        ];
        db.associate_itunesdb_artwork(&images);
        assert_eq!(db.tracks[0].artwork_id, 60);
        assert_eq!(db.tracks[0].mhii_link, 60);
    }

    #[test]
    fn mountpoint_parse_loads_artwork_ids() {
        use std::sync::Arc;
        let dir = tempdir_fixture();
        let control = dir.path().join("iPod_Control");
        let itunes = control.join("iTunes");
        let artwork_dir = control.join("Artwork");
        std::fs::create_dir_all(&itunes).unwrap();
        std::fs::create_dir_all(&artwork_dir).unwrap();
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            dbid: 42,
            has_artwork: 1,
            ..Track::default()
        });
        db.write_file(&itunes.join("iTunesDB")).unwrap();
        let mut artdb = crate::photodb::PhotoDb::new();
        artdb.photos.push(Arc::new(crate::artwork::Artwork {
            id: 40,
            ..Default::default()
        }));
        std::fs::write(
            artwork_dir.join("ArtworkDB"),
            crate::artworkdb::serialize_photo_db(&artdb).unwrap(),
        )
        .unwrap();
        let parsed = ItunesDb::parse_from_mountpoint(dir.path()).unwrap();
        assert_eq!(parsed.tracks[0].artwork_id, 40);
    }

    #[test]
    fn sqlite_chapter_blob_contains_payload_without_mhod_header() {
        let mut chapters = ChapterData::new();
        chapters.add_chapter(500, "Intro");
        let blob = sqlite_chapter_blob(&chapters);
        assert_eq!(&blob[..12], &[0; 12]);
        assert_eq!(&blob[16..20], b"sean");
        assert_eq!(
            u32::from_be_bytes(blob[12..16].try_into().unwrap()) as usize,
            blob.len() - 12
        );
        assert!(blob
            .windows(10)
            .any(|bytes| bytes == [0, 73, 0, 110, 0, 116, 0, 114, 0, 111]));
    }

    #[test]
    fn rename_post_write_files_renames_play_counts() {
        let dir = tempdir_fixture();
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        // Create a "Play Counts" file.
        let plc = itunes_dir.join("Play Counts");
        std::fs::write(&plc, b"data").unwrap();

        ItunesDb::rename_post_write_files(dir.path()).expect("rename should succeed");

        assert!(!plc.exists(), "Play Counts should have been renamed");
        assert!(
            itunes_dir.join("Play Counts.bak").exists(),
            "Play Counts.bak should exist"
        );
    }

    #[test]
    fn rename_post_write_files_removes_otg_and_shuffle() {
        let dir = tempdir_fixture();
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        let otg = itunes_dir.join("OTGPlaylistInfo");
        let shu = itunes_dir.join("iTunesShuffle");
        let ist = itunes_dir.join("iTunesStats");
        std::fs::write(&otg, b"o").unwrap();
        std::fs::write(&shu, b"s").unwrap();
        std::fs::write(&ist, b"i").unwrap();

        ItunesDb::rename_post_write_files(dir.path()).expect("rename should succeed");

        assert!(!otg.exists(), "OTGPlaylistInfo should be removed");
        assert!(!shu.exists(), "iTunesShuffle should be removed");
        assert!(!ist.exists(), "iTunesStats should be removed");
    }

    #[test]
    fn rename_post_write_files_ok_when_no_files_present() {
        let dir = tempdir_fixture();
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        // No ancillary files — should succeed without error.
        ItunesDb::rename_post_write_files(dir.path())
            .expect("rename with no files should still succeed");
    }

    // -----------------------------------------------------------------------
    // Slice 35: parse_from_mountpoint / write_to_mountpoint
    // -----------------------------------------------------------------------

    #[test]
    fn parse_from_mountpoint_roundtrip() {
        // Build a minimal mountpoint tree with iTunesDB.
        let dir = tempdir_fixture();
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();
        let db_path = itunes_dir.join("iTunesDB");

        let mut db = ItunesDb::new();
        db.add_playlist(
            Playlist {
                id: 1,
                name: "iPod".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );
        db.write_file(&db_path).unwrap();

        let parsed = ItunesDb::parse_from_mountpoint(dir.path())
            .expect("parse_from_mountpoint should succeed");
        assert_eq!(parsed.playlists.len(), 1);
        assert_eq!(parsed.mountpoint.as_deref(), Some(dir.path()));
    }

    #[test]
    fn parse_from_mountpoint_missing_db_returns_error() {
        let dir = tempdir_fixture();
        // No iTunes directory created — should fail gracefully.
        let result = ItunesDb::parse_from_mountpoint(dir.path());
        assert!(result.is_err(), "should error when no iTunesDB is present");
    }

    #[test]
    fn device_fs_parse_write_roundtrip() {
        use crate::device_fs::LocalFs;
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let root = dir.path().to_string_lossy().into_owned();

        // Build a minimal device tree: iPod_Control/iTunes/iTunesDB
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        let mut db = ItunesDb::new();
        db.add_playlist(
            Playlist {
                id: 1,
                name: "iPod".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );

        // Write via DeviceFs, then read back via DeviceFs.
        db.write_to_device_fs(&fs, &root).unwrap();
        let parsed = ItunesDb::parse_from_device_fs(&fs, &root).unwrap();
        assert_eq!(parsed.playlists.len(), 1);
        assert_eq!(parsed.playlists[0].name, "iPod");
        assert!(parsed.playlists[0].is_master);
    }

    #[test]
    fn device_fs_parse_missing_db_errors() {
        use crate::device_fs::LocalFs;
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let root = dir.path().to_string_lossy().into_owned();
        let result = ItunesDb::parse_from_device_fs(&fs, &root);
        assert!(result.is_err());
    }

    #[test]
    fn device_fs_write_compressed_roundtrip() {
        use crate::device_fs::LocalFs;
        let dir = tempdir_fixture();
        let fs = LocalFs::new();
        let root = dir.path().to_string_lossy().into_owned();

        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        let mut db = ItunesDb::new();
        db.add_playlist(
            Playlist {
                id: 1,
                name: "Test".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );

        db.write_compressed_to_device_fs(&fs, &root).unwrap();
        // The compressed file should exist as iTunesCDB and parse back.
        let parsed = ItunesDb::parse_from_device_fs(&fs, &root).unwrap();
        assert_eq!(parsed.playlists.len(), 1);
        assert_eq!(parsed.playlists[0].name, "Test");
    }

    #[test]
    #[allow(unsafe_code)]
    fn mountpoint_import_reports_playcounts_outcome_and_warning() {
        let dir = tempdir_fixture();
        let itunes = dir.path().join("iPod_Control/iTunes");
        std::fs::create_dir_all(&itunes).unwrap();
        let mut original = ItunesDb::new();
        original.tracks.push(Track {
            play_count: 7,
            ..Track::new()
        });
        std::fs::write(itunes.join("iTunesDB"), original.serialize().unwrap()).unwrap();
        let imported = ItunesDb::parse_from_mountpoint_with_status(dir.path()).unwrap();
        assert!(matches!(
            imported.playcounts,
            PlayCountsImportStatus::NoUsableSource
        ));
        let path = itunes.join("Play Counts");
        let mut counts = vec![0u8; 0x60 + 0x0c];
        counts[..4].copy_from_slice(b"mhdp");
        counts[4..8].copy_from_slice(&0x60u32.to_le_bytes());
        counts[8..12].copy_from_slice(&0x0cu32.to_le_bytes());
        counts[12..16].copy_from_slice(&1u32.to_le_bytes());
        counts[0x60..0x64].copy_from_slice(&2u32.to_le_bytes());
        std::fs::write(&path, &counts).unwrap();
        let imported = ItunesDb::parse_from_mountpoint_with_status(dir.path()).unwrap();
        assert!(matches!(
            imported.playcounts,
            PlayCountsImportStatus::Merged(crate::playcounts::PlayCountsSource::PlayCounts)
        ));
        assert_eq!(imported.database.tracks[0].play_count, 9);
        let mount = std::ffi::CString::new(dir.path().to_str().unwrap()).unwrap();
        let (mut status, mut warning) = (99, std::ptr::null_mut());
        // SAFETY: the string and outputs are valid; each returned handle is freed.
        unsafe {
            let db = crate::ffi::rpodlib_itunesdb_parse_from_mountpoint_with_status(
                mount.as_ptr(),
                &mut status,
                &mut warning,
            );
            assert!(!db.is_null());
            assert_eq!(status, 1);
            assert!(warning.is_null());
            crate::ffi::rpodlib_itunesdb_free(db);
            let db = crate::ffi::rpodlib_itunesdb_parse_from_mountpoint_with_status(
                mount.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert!(!db.is_null());
            crate::ffi::rpodlib_itunesdb_free(db);
        }
        counts[12..16].copy_from_slice(&2u32.to_le_bytes());
        std::fs::write(&path, &counts).unwrap();
        let imported = ItunesDb::parse_from_mountpoint_with_status(dir.path()).unwrap();
        assert!(
            matches!(imported.playcounts, PlayCountsImportStatus::Failed(ref error) if error.kind() == ErrorKind::PlayCounts)
        );
        assert_eq!(imported.database.tracks[0].play_count, 7);
        assert_eq!(
            ItunesDb::parse_from_mountpoint(dir.path()).unwrap().tracks[0].play_count,
            7
        );

        // SAFETY: pointers and strings are valid, and owned results are freed once.
        unsafe {
            let db = crate::ffi::rpodlib_itunesdb_parse_from_mountpoint_with_status(
                mount.as_ptr(),
                &mut status,
                &mut warning,
            );
            assert!(!db.is_null());
            assert_eq!(status, -1);
            assert!(!warning.is_null());
            assert!(std::ffi::CStr::from_ptr(warning)
                .to_str()
                .unwrap()
                .contains("Play Counts"));
            crate::ffi::rpodlib_string_free(warning);
            crate::ffi::rpodlib_itunesdb_free(db);
            let db = crate::ffi::rpodlib_itunesdb_parse_from_mountpoint_with_status(
                std::ptr::null(),
                &mut status,
                &mut warning,
            );
            assert!(db.is_null());
            assert_eq!(status, -2);
            assert!(warning.is_null());
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn mountpoint_imports_consecutive_otg_files_and_reports_failures() {
        let dir = tempdir_fixture();
        let itunes = dir.path().join("iPod_Control/iTunes");
        std::fs::create_dir_all(&itunes).unwrap();
        let mut original = ItunesDb::new();
        original.tracks = vec![Track::new(), Track::new()];
        std::fs::write(itunes.join("iTunesDB"), original.serialize().unwrap()).unwrap();
        let otg = |indexes: &[u32], reversed: bool| {
            let mut data = Vec::new();
            data.extend_from_slice(if reversed { b"ophm" } else { b"mhpo" });
            let mut put = |n: u32| {
                data.extend_from_slice(&if reversed {
                    n.to_be_bytes()
                } else {
                    n.to_le_bytes()
                })
            };
            put(20);
            put(4);
            put(indexes.len() as u32);
            put(0);
            for &index in indexes {
                put(index);
            }
            data
        };
        std::fs::write(itunes.join("otgplaylistinfo"), otg(&[1, 0, 1], false)).unwrap();
        std::fs::write(itunes.join("OTGPlaylistInfo_1"), otg(&[], false)).unwrap();
        std::fs::write(itunes.join("OTGPlaylistInfo_2"), otg(&[0], true)).unwrap();
        std::fs::write(itunes.join("OTGPlaylistInfo_4"), otg(&[1], false)).unwrap();
        let imported = ItunesDb::parse_from_mountpoint_with_status(dir.path()).unwrap();
        assert_eq!(
            (imported.otg.files_read, imported.otg.playlists_added),
            (3, 2)
        );
        assert!(imported.otg.failure.is_none());
        let db = imported.database;
        assert_eq!(
            db.playlist_by_name("OTG Playlist 1").unwrap().track_ids,
            vec![db.tracks[1].id, db.tracks[0].id, db.tracks[1].id]
        );
        assert!(db.playlist_by_name("OTG Playlist 2").is_none());
        assert_eq!(
            db.playlist_by_name("OTG Playlist 3").unwrap().track_ids,
            vec![db.tracks[0].id]
        );
        assert!(db.playlist_by_name("OTG Playlist 4").is_none());

        std::fs::write(itunes.join("OTGPlaylistInfo_2"), otg(&[2], false)).unwrap();
        let imported = ItunesDb::parse_from_mountpoint_with_status(dir.path()).unwrap();
        assert_eq!(
            (imported.otg.files_read, imported.otg.playlists_added),
            (2, 1)
        );
        assert!(imported
            .otg
            .failure
            .as_ref()
            .unwrap()
            .path
            .ends_with("OTGPlaylistInfo_2"));
        assert!(imported
            .database
            .playlist_by_name("OTG Playlist 1")
            .is_some());
        assert!(imported
            .database
            .playlist_by_name("OTG Playlist 3")
            .is_none());

        let mount = std::ffi::CString::new(dir.path().to_str().unwrap()).unwrap();
        let (mut pc_status, mut otg_status, mut files, mut playlists) = (99, 99, 99, 99);
        let (mut pc_warning, mut otg_warning) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: all pointers are valid and each owned result is freed once.
        unsafe {
            let db = crate::ffi::rpodlib_itunesdb_parse_from_mountpoint_with_import_status(
                mount.as_ptr(),
                &mut pc_status,
                &mut pc_warning,
                &mut otg_status,
                &mut files,
                &mut playlists,
                &mut otg_warning,
            );
            assert!(!db.is_null());
            assert_eq!((pc_status, otg_status, files, playlists), (0, -1, 2, 1));
            assert!(pc_warning.is_null());
            assert!(!otg_warning.is_null());
            assert!(std::ffi::CStr::from_ptr(otg_warning)
                .to_str()
                .unwrap()
                .contains("OTGPlaylistInfo_2"));
            crate::ffi::rpodlib_string_free(otg_warning);
            crate::ffi::rpodlib_itunesdb_free(db);
        }
        std::fs::remove_file(itunes.join("otgplaylistinfo")).unwrap();
        let imported = ItunesDb::parse_from_mountpoint_with_status(dir.path()).unwrap();
        assert_eq!(
            (imported.otg.files_read, imported.otg.playlists_added),
            (0, 0)
        );
        assert!(imported.otg.failure.is_none());
    }

    #[test]
    fn write_to_mountpoint_writes_and_renames() {
        let dir = tempdir_fixture();
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        // Leave a Play Counts file to verify rename_post_write_files runs.
        let plc = itunes_dir.join("Play Counts");
        std::fs::write(&plc, b"dummy").unwrap();

        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        db.add_playlist(
            Playlist {
                id: 1,
                name: "iPod".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );
        db.write_to_mountpoint()
            .expect("write_to_mountpoint should succeed");

        let db_path = itunes_dir.join("iTunesDB");
        assert!(db_path.exists(), "iTunesDB should have been written");
        let parsed = ItunesDb::parse_file(&db_path).expect("should parse the written DB");
        assert_eq!(parsed.playlists.len(), 1);
        // Play Counts should have been renamed.
        assert!(
            !plc.exists(),
            "Play Counts should have been renamed to .bak"
        );
        assert!(itunes_dir.join("Play Counts.bak").exists());
    }

    #[test]
    fn write_to_mountpoint_requires_mountpoint() {
        let db = ItunesDb::default();
        // No mountpoint — must return an error.
        assert!(db.write_to_mountpoint().is_err());
    }

    #[test]
    fn compressed_mountpoint_write_creates_signed_companions_and_runs_device_sql() {
        let dir = tempdir_fixture();
        let control = dir.path().join("iPod_Control");
        let itunes = control.join("iTunes");
        let device = control.join("Device");
        std::fs::create_dir_all(&itunes).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>SQLiteDB</key><true/><key>DBVersion</key><integer>5</integer>
            <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
            <key>com.apple.mobile.iTunes.SQLMusicLibraryPostProcessCommands</key><dict>
            <key>SQLCommands</key><dict><key>marker</key><string>CREATE TABLE test_marker (value INTEGER);</string></dict>
            <key>UserVersionCommandSets</key><dict><key>9</key><dict><key>Commands</key><array><string>marker</string></array></dict></dict>
            </dict></dict></plist>"#).unwrap();
        std::fs::write(itunes.join("Play Counts"), b"counts").unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        db.tracks.push(Track {
            id: 1,
            dbid: 42,
            title: Some("Track".into()),
            ipod_path: Some(":iPod_Control:Music:F00:Song.mp3".into()),
            ..Track::default()
        });
        db.playlists.push(Playlist {
            id: 7,
            name: "Device".into(),
            is_master: true,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids: vec![1],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        });
        db.write_to_mountpoint().unwrap();
        let cdb = std::fs::read(itunes.join("iTunesCDB")).unwrap();
        assert_eq!(cdb[0xa8], 1);
        assert_eq!(ItunesDb::parse(&cdb).unwrap().tracks.len(), 1);
        assert_eq!(std::fs::metadata(itunes.join("iTunesDB")).unwrap().len(), 0);
        let library_dir = itunes.join("iTunes Library.itlp");
        assert!(library_dir.join("Locations.itdb.cbk").is_file());
        let conn = rusqlite::Connection::open(library_dir.join("Library.itdb")).unwrap();
        let count: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name='test_marker'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert!(itunes.join("Play Counts.bak").exists());
        assert!(!std::fs::read_dir(&itunes).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".rpodlib-stage-")));
    }

    #[test]
    fn compressed_write_rejects_unassigned_artwork_before_touching_device() {
        let dir = tempdir_fixture();
        let control = dir.path().join("iPod_Control");
        let itunes = control.join("iTunes");
        let device = control.join("Device");
        std::fs::create_dir_all(&itunes).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(
            device.join("SysInfoExtended"),
            r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>SQLiteDB</key><true/><key>DBVersion</key><integer>5</integer>
            <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
            </dict></plist>"#,
        )
        .unwrap();
        std::fs::write(itunes.join("iTunesCDB"), b"original").unwrap();
        std::fs::write(itunes.join("Play Counts"), b"counts").unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        db.tracks.push(Track {
            id: 1,
            dbid: 42,
            has_artwork: 1,
            artwork_id: 0,
            ..Track::default()
        });
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(itunes.join("iTunesCDB")).unwrap(),
            b"original"
        );
        assert!(itunes.join("Play Counts").exists());
        assert!(!itunes.join("iTunes Library.itlp").exists());
    }

    #[test]
    fn serialize_for_device_selects_compression() {
        use crate::device::{DeviceCapabilities, IpodGeneration};
        let db = ItunesDb::new();
        let plain = db
            .serialize_for_device(&DeviceCapabilities::new(IpodGeneration::Video1))
            .unwrap();
        let compressed = db
            .serialize_for_device(&DeviceCapabilities::new(IpodGeneration::Touch1))
            .unwrap();
        assert_eq!(plain[0xa8], 0);
        assert_eq!(compressed[0xa8], 1);
        assert_eq!(ItunesDb::parse(&compressed).unwrap().id, db.id);
    }

    #[test]
    fn mountpoint_writer_generates_shuffle_companion() {
        let dir = tempdir_fixture();
        let itunes = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes).unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        db.sysinfo = Some(crate::device::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA546\n",
        ));
        let expected = db.serialize_itunessd(true).unwrap();
        db.write_to_mountpoint().unwrap();
        assert_eq!(std::fs::read(itunes.join("iTunesSD")).unwrap(), expected);
        assert!(itunes.join("iTunesDB").exists());
    }

    #[test]
    fn sqlite_device_write_fails_without_modifying_existing_files() {
        let dir = tempdir_fixture();
        let control = dir.path().join("iPod_Control");
        let itunes = control.join("iTunes");
        let device = control.join("Device");
        std::fs::create_dir_all(&itunes).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"),
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>SQLiteDB</key><true/></dict></plist>").unwrap();
        std::fs::write(itunes.join("iTunesDB"), b"original").unwrap();
        std::fs::write(itunes.join("Play Counts"), b"counts").unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(std::fs::read(itunes.join("iTunesDB")).unwrap(), b"original");
        assert!(itunes.join("Play Counts").exists());
        assert!(!itunes.join("iTunesCDB").exists());
    }

    // -----------------------------------------------------------------------
    // Slice 36: cp_track_to_ipod
    // -----------------------------------------------------------------------

    #[test]
    fn cp_track_to_ipod_copies_and_finalizes() {
        let dir = tempdir_fixture();
        let music_dir = dir.path().join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&music_dir).unwrap();

        // Write a tiny source file.
        let src = dir.path().join("song.mp3");
        std::fs::write(&src, b"audio_data").unwrap();

        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        let track = Track {
            id: 1,
            title: Some("Test".into()),
            transferred: false,
            ..Track::default()
        };
        db.tracks.push(track);

        db.cp_track_to_ipod(1, &src)
            .expect("cp_track_to_ipod should succeed");

        let t = db.track_by_id(1).unwrap();
        assert!(t.transferred);
        assert!(t.ipod_path.is_some(), "ipod_path should be set");
        assert_eq!(t.size, 10);
    }

    #[test]
    fn cp_track_to_ipod_noop_when_transferred() {
        let dir = tempdir_fixture();
        let src = dir.path().join("song.mp3");
        std::fs::write(&src, b"x").unwrap();

        let mut db = ItunesDb::new();
        db.mountpoint = Some(dir.path().to_owned());
        db.tracks.push(Track {
            id: 1,
            transferred: true,
            ..Track::default()
        });

        // Should return Ok without touching the filesystem.
        db.cp_track_to_ipod(1, &src)
            .expect("no-op copy should succeed");
    }

    #[test]
    fn cp_track_to_ipod_requires_mountpoint() {
        let dir = tempdir_fixture();
        let src = dir.path().join("x.mp3");
        std::fs::write(&src, b"x").unwrap();

        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            transferred: false,
            ..Track::default()
        });

        assert!(db.cp_track_to_ipod(1, &src).is_err());
    }

    // -----------------------------------------------------------------------
    // Slice 37: ChapterData MHOD serialization
    // -----------------------------------------------------------------------

    #[test]
    fn chapterdata_mhod_round_trip() {
        use crate::chapterdata::ChapterData;

        let mut db = ItunesDb::new();
        let mut cd = ChapterData::new();
        cd.add_chapter(1000, "Intro");
        cd.add_chapter(60_000, "Chapter 1");
        let track = Track {
            id: 1,
            title: Some("Audiobook".into()),
            chapterdata: Some(cd.clone()),
            transferred: true,
            ..Track::default()
        };
        db.tracks.push(track);
        db.add_playlist(
            Playlist {
                id: 1,
                name: "iPod".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![1],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );
        let bytes = db.serialize().expect("serialize should succeed");
        let parsed = ItunesDb::parse(&bytes).expect("parse should succeed");

        let t = &parsed.tracks[0];
        let parsed_cd = t
            .chapterdata
            .as_ref()
            .expect("chapterdata should survive round-trip");
        assert_eq!(parsed_cd.chapters.len(), 2);
        assert_eq!(parsed_cd.chapters[0].startpos, 1000);
        assert_eq!(parsed_cd.chapters[0].chaptertitle.as_deref(), Some("Intro"));
        assert_eq!(parsed_cd.chapters[1].startpos, 60_000);
        assert_eq!(
            parsed_cd.chapters[1].chaptertitle.as_deref(),
            Some("Chapter 1")
        );
    }

    #[test]
    fn chapterdata_mhod_unicode_title() {
        use crate::chapterdata::ChapterData;

        let mut db = ItunesDb::new();
        let mut cd = ChapterData::new();
        cd.add_chapter(500, "第一章"); // Japanese: "Chapter 1"
        let track = Track {
            id: 1,
            chapterdata: Some(cd),
            transferred: true,
            ..Track::default()
        };
        db.tracks.push(track);
        db.add_playlist(
            Playlist {
                id: 1,
                name: "iPod".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![1],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );
        let bytes = db.serialize().unwrap();
        let parsed = ItunesDb::parse(&bytes).unwrap();
        let t = &parsed.tracks[0];
        let cd = t.chapterdata.as_ref().unwrap();
        assert_eq!(cd.chapters[0].chaptertitle.as_deref(), Some("第一章"));
    }

    // -----------------------------------------------------------------------
    // Slice 38: iTunesSD write path
    // -----------------------------------------------------------------------

    fn minimal_shuffle_db() -> ItunesDb {
        let mut db = ItunesDb {
            version: 0x13,
            ..ItunesDb::default()
        };
        let track = Track {
            id: 1,
            title: Some("Track One".into()),
            artist: Some("Artist A".into()),
            album: Some("Album X".into()),
            ipod_path: Some(":Music:F00:track1.mp3".into()),
            start_time_ms: 0,
            stop_time_ms: 180_000,
            volume: 0,
            filetype: Some("MPEG audio file".into()),
            dbid: 0xABCD1234_u64,
            transferred: true,
            ..Track::default()
        };
        db.tracks.push(track);
        db.add_playlist(
            Playlist {
                id: 42,
                name: "iPod".into(),
                is_master: true,
                is_podcast: false,
                sort_order: PLAYLIST_SORT_MANUAL,
                timestamp: 0,
                track_ids: vec![1],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            None,
        );
        db
    }

    #[test]
    fn itunessd_new_format_has_bdhs_magic() {
        let db = minimal_shuffle_db();
        let bytes = db
            .serialize_itunessd(false)
            .expect("serialize should succeed");
        assert_eq!(&bytes[0..4], b"bdhs", "file must start with bdhs magic");
    }

    #[test]
    fn itunessd_new_format_bdhs_size_is_64() {
        let db = minimal_shuffle_db();
        let bytes = db.serialize_itunessd(false).unwrap();
        let bdhs_size = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        assert_eq!(bdhs_size, 64, "bdhs header must be exactly 64 bytes");
    }

    #[test]
    fn itunessd_new_format_trackcnt_in_bdhs() {
        let db = minimal_shuffle_db();
        let bytes = db.serialize_itunessd(false).unwrap();
        let trackcnt = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        assert_eq!(trackcnt, 1, "bdhs track count must match track list length");
    }

    #[test]
    fn itunessd_new_format_hths_follows_bdhs() {
        let db = minimal_shuffle_db();
        let bytes = db.serialize_itunessd(false).unwrap();
        // hths must start at offset 64 (immediately after bdhs).
        assert_eq!(&bytes[64..68], b"hths", "hths must immediately follow bdhs");
        // bdhs[36] must hold the absolute offset of hths.
        let hths_offset = u32::from_le_bytes(bytes[36..40].try_into().unwrap());
        assert_eq!(hths_offset, 64, "bdhs[36] must point to hths");
    }

    #[test]
    fn itunessd_new_format_rths_magic_and_path() {
        let db = minimal_shuffle_db();
        let bytes = db.serialize_itunessd(false).unwrap();
        // hths header: 4 magic + 4 size + 4 trackcnt + 8 unknown + 4 track[0] offset = 24 bytes.
        // hths starts at 64, so first track offset field is at 64 + 20 = 84.
        let track0_off = u32::from_le_bytes(bytes[84..88].try_into().unwrap()) as usize;
        assert_eq!(
            &bytes[track0_off..track0_off + 4],
            b"rths",
            "first track must have rths magic"
        );
        // Path starts at rths + 4 magic + 4 size + 4 start + 4 stop + 4 volume + 4 filetype = rths+24.
        let path_start = track0_off + 24;
        let path_bytes = &bytes[path_start..path_start + 22]; // ":Music:F00:track1.mp3" → "/Music/F00/track1.mp3" = 21 chars
                                                              // The ':' characters should have been replaced by '/'.
        assert!(
            !path_bytes.contains(&b':'),
            "iPod path colons must be replaced with slashes in rths"
        );
        assert!(
            path_bytes.starts_with(b"/Music/F00/track1.mp3"),
            "rths path must match ipod_path with colons converted to slashes"
        );
    }

    #[test]
    fn itunessd_new_format_skip_flag_is_inverted() {
        let mut db = minimal_shuffle_db();
        db.tracks[0].skip_when_shuffling = true;
        let bytes = db.serialize_itunessd(false).unwrap();
        // Find rths for track 0.
        let track0_off = u32::from_le_bytes(bytes[84..88].try_into().unwrap()) as usize;
        // skip_when_shuffling byte is at rths + 4 + 4*5 + 256 + 4 = rths + 284.
        let skip_byte = bytes[track0_off + 284];
        // skip_when_shuffling=true → byte 0 (inverted: "don't skip" = false in iTunesSD).
        assert_eq!(
            skip_byte, 0,
            "skip=true in Track must write 0 in iTunesSD (inverted)"
        );

        db.tracks[0].skip_when_shuffling = false;
        let bytes2 = db.serialize_itunessd(false).unwrap();
        let skip_byte2 = bytes2[track0_off + 284];
        assert_eq!(
            skip_byte2, 1,
            "skip=false in Track must write 1 in iTunesSD (inverted)"
        );
    }

    #[test]
    fn itunessd_2g_format_starts_with_track_count() {
        let db = minimal_shuffle_db();
        let bytes = db
            .serialize_itunessd(true)
            .expect("2G serialize should succeed");
        // First 3 bytes = track count as 24-bit BE.
        let count = ((bytes[0] as u32) << 16) | ((bytes[1] as u32) << 8) | bytes[2] as u32;
        assert_eq!(count, 1, "2G header track count must be 1");
        // Bytes 3..6 = 0x010600.
        assert_eq!(bytes[3], 0x01);
        assert_eq!(bytes[4], 0x06);
        assert_eq!(bytes[5], 0x00);
    }

    #[test]
    fn itunessd_write_file_creates_itunessd() {
        let dir = tempdir_fixture();
        let itunes_dir = dir.path().join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();
        let sd_path = itunes_dir.join("iTunesSD");

        let db = minimal_shuffle_db();
        db.write_itunessd_file(&sd_path, false)
            .expect("write_itunessd_file should succeed");

        assert!(sd_path.exists(), "iTunesSD must exist after write");
        let bytes = std::fs::read(&sd_path).unwrap();
        assert_eq!(
            &bytes[0..4],
            b"bdhs",
            "written iTunesSD must start with bdhs"
        );
    }

    fn tempdir_fixture() -> std::sync::Arc<TempDirGuard> {
        std::sync::Arc::new(TempDirGuard::new())
    }

    struct TempDirGuard {
        path: std::path::PathBuf,
    }

    impl TempDirGuard {
        fn new() -> Self {
            use std::time::{SystemTime, UNIX_EPOCH};
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .subsec_nanos();
            let path = std::env::temp_dir().join(format!("rpodlib_test_{}", ts));
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.path).ok();
        }
    }

    // spl_update_all_inplace / spl_update_live_inplace tests (Slice 60)

    fn make_spl_db_for_update() -> ItunesDb {
        let artist_rule = SplRule {
            field: SplField(0x04),         // ITDB_SPLFIELD_ARTIST
            action: SplAction(0x01000002), // ACTION_CONTAINS
            value: SplRuleValue::String("Artist".into()),
        };
        let mut db = ItunesDb::new();
        db.tracks = vec![
            Track {
                id: 1,
                artist: Some("Artist A".into()),
                transferred: true,
                ..Default::default()
            },
            Track {
                id: 2,
                artist: Some("Artist B".into()),
                transferred: true,
                ..Default::default()
            },
            Track {
                id: 3,
                artist: Some("Other".into()),
                transferred: true,
                ..Default::default()
            },
        ];
        db.playlists = vec![
            Playlist {
                id: 10,
                name: "MPL".into(),
                is_master: true,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![1, 2, 3],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            },
            Playlist {
                id: 20,
                name: "Smart".into(),
                is_master: false,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![],
                is_spl: true,
                spl_pref: Some(SplPref {
                    live_update: true,
                    check_rules: true,
                    check_limits: false,
                    limit_type: LimitType::Songs,
                    limit_sort: LimitSort::SongName,
                    limit_value: 10,
                    match_checked_only: false,
                }),
                spl_rules: Some(SplRules {
                    unk004: 0,
                    match_operator: SplMatch::And,
                    rules: vec![artist_rule.clone()],
                }),
                mhsd5_type: None,
            },
            Playlist {
                id: 30,
                name: "SmartNoLive".into(),
                is_master: false,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![],
                is_spl: true,
                spl_pref: Some(SplPref {
                    live_update: false,
                    check_rules: true,
                    check_limits: false,
                    limit_type: LimitType::Songs,
                    limit_sort: LimitSort::SongName,
                    limit_value: 10,
                    match_checked_only: false,
                }),
                spl_rules: Some(SplRules {
                    unk004: 0,
                    match_operator: SplMatch::And,
                    rules: vec![artist_rule],
                }),
                mhsd5_type: None,
            },
        ];
        db
    }

    #[test]
    fn spl_update_all_inplace_populates_all_spls() {
        let mut db = make_spl_db_for_update();
        assert_eq!(db.playlist_by_id(20).unwrap().track_ids.len(), 0);
        assert_eq!(db.playlist_by_id(30).unwrap().track_ids.len(), 0);

        let count = db.spl_update_all_inplace();
        assert_eq!(count, 2); // both smart playlists updated

        let ids20 = &db.playlist_by_id(20).unwrap().track_ids;
        assert_eq!(ids20.len(), 2);
        assert!(ids20.contains(&1));
        assert!(ids20.contains(&2));

        let ids30 = &db.playlist_by_id(30).unwrap().track_ids;
        assert_eq!(ids30.len(), 2);
    }

    #[test]
    fn spl_update_all_inplace_leaves_normal_playlists_unchanged() {
        let mut db = make_spl_db_for_update();
        db.spl_update_all_inplace();
        assert_eq!(db.playlist_by_id(10).unwrap().track_ids, vec![1, 2, 3]);
    }

    #[test]
    fn spl_update_live_inplace_only_updates_live_playlists() {
        let mut db = make_spl_db_for_update();
        let count = db.spl_update_live_inplace();
        assert_eq!(count, 1); // only playlist 20 has live_update = true

        // playlist 20 (live_update=true) is updated
        let ids20 = &db.playlist_by_id(20).unwrap().track_ids;
        assert_eq!(ids20.len(), 2);

        // playlist 30 (live_update=false) is NOT updated
        assert_eq!(db.playlist_by_id(30).unwrap().track_ids.len(), 0);
    }

    // init_ipod / create_directories tests

    #[test]
    fn set_mountpoint_refreshes_sysinfo_and_retains_it_on_detach() {
        let td = TempDirGuard::new();
        let first = td.path().join("first");
        let second = td.path().join("second");
        let first_device = first.join("iPod_Control/Device");
        let second_device = second.join("iPod_Control/Device");
        std::fs::create_dir_all(&first_device).unwrap();
        std::fs::create_dir_all(&second_device).unwrap();
        std::fs::write(first_device.join("SysInfo"), b"ModelNumStr: MA350\n").unwrap();
        std::fs::write(second_device.join("SysInfo"), b"ModelNumStr: MA623\n").unwrap();
        std::fs::write(
            second_device.join("SysInfoExtended"),
            include_bytes!("../tests/fixtures/sysinfo/ipod_classic_6g.xml"),
        )
        .unwrap();

        let mut db = ItunesDb::new();
        db.set_mountpoint(Some(first.clone()));
        assert_eq!(
            db.sysinfo.as_ref().unwrap().get("ModelNumStr"),
            Some("MA350")
        );
        db.set_mountpoint(Some(second.clone()));
        assert_eq!(
            db.sysinfo.as_ref().unwrap().get("ModelNumStr"),
            Some("MA623")
        );
        assert_eq!(
            db.sysinfo.as_ref().unwrap().get_uuid(),
            Some("0x0001234567890123")
        );
        std::fs::write(second_device.join("SysInfo"), b"ModelNumStr: MA146\n").unwrap();
        db.set_mountpoint(Some(second));
        assert_eq!(
            db.sysinfo.as_ref().unwrap().get("ModelNumStr"),
            Some("MA146")
        );
        db.set_mountpoint(None);
        assert_eq!(
            db.sysinfo.as_ref().unwrap().get("ModelNumStr"),
            Some("MA146")
        );
        std::fs::remove_file(first_device.join("SysInfo")).unwrap();
        db.set_mountpoint(Some(first));
        assert!(db.sysinfo.is_none());
    }

    #[test]
    fn mountpoint_playcounts_use_device_timezone() {
        let td = TempDirGuard::new();
        let device = td.path().join("iPod_Control/Device");
        let itunes = td.path().join("iPod_Control/iTunes");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&itunes).unwrap();
        let mut prefs = vec![0u8; 2924];
        prefs[0xb22..0xb24].copy_from_slice(&540i16.to_le_bytes());
        std::fs::write(device.join("preferences"), prefs).unwrap();
        let shift = crate::tzinfo::timezone_for_mountpoint(td.path());
        assert_eq!(shift, 3600);
        let mut db = ItunesDb::new();
        let mut track = Track::new();
        track.time_modified = 5000;
        db.tracks.push(track);
        std::fs::write(itunes.join("iTunesDB"), db.serialize().unwrap()).unwrap();
        let mut counts = vec![0u8; 0x60 + 0x1c];
        counts[0..4].copy_from_slice(b"mhdp");
        counts[4..8].copy_from_slice(&0x60u32.to_le_bytes());
        counts[8..12].copy_from_slice(&0x1cu32.to_le_bytes());
        counts[12..16].copy_from_slice(&1u32.to_le_bytes());
        counts[0x60..0x64].copy_from_slice(&1u32.to_le_bytes());
        counts[0x64..0x68].copy_from_slice(&(2_082_844_800u32 + 5000).to_le_bytes());
        std::fs::write(itunes.join("Play Counts"), counts).unwrap();
        let parsed = ItunesDb::parse_from_mountpoint(td.path()).unwrap();
        assert_eq!(parsed.tracks[0].time_played, 1400);
        assert_eq!(parsed.tracks[0].time_modified, 1400);
        parsed.write_to_mountpoint().unwrap();
        let reloaded = ItunesDb::parse_from_mountpoint(td.path()).unwrap();
        assert_eq!(reloaded.tracks[0].time_played, 1400);
        assert_eq!(reloaded.tracks[0].time_modified, 1400);
    }

    #[test]
    fn mountpoint_itunesstats_uses_shadow_database_version() {
        let td = TempDirGuard::new();
        let device = td.path().join("iPod_Control/Device");
        let itunes = td.path().join("iPod_Control/iTunes");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&itunes).unwrap();
        std::fs::write(
            device.join("SysInfoExtended"),
            b"<plist><dict><key>ShadowDBVersion</key><integer>1</integer></dict></plist>",
        )
        .unwrap();
        let mut db = ItunesDb::new();
        db.tracks.push(Track::new());
        std::fs::write(itunes.join("iTunesDB"), db.serialize().unwrap()).unwrap();
        let mut stats = vec![0u8; 24];
        stats[0] = 1;
        stats[6] = 18;
        stats[18] = 7;
        std::fs::write(itunes.join("iTunesStats"), stats).unwrap();
        let loaded = ItunesDb::parse_from_mountpoint(td.path()).unwrap();
        assert_eq!(loaded.tracks[0].recent_playcount, 7);
    }

    #[test]
    fn init_ipod_creates_control_dir() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        assert!(
            td.path().join("iPod_Control").exists(),
            "iPod_Control must be created"
        );
    }

    #[test]
    fn init_ipod_creates_music_and_itunes_dirs() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        let ctrl = td.path().join("iPod_Control");
        assert!(ctrl.join("Music").is_dir());
        assert!(ctrl.join("iTunes").is_dir());
    }

    #[test]
    fn init_ipod_creates_music_subdirs() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        let music = td.path().join("iPod_Control").join("Music");
        let capacity = crate::storage::storage_info(td.path())
            .ok()
            .map(|info| info.capacity);
        let expected = music_directory_count(0, capacity);
        for i in 0..expected {
            assert!(
                music.join(format!("F{i:02}")).is_dir(),
                "music subdir F{i:02} must exist"
            );
        }
        assert!(!music.join(format!("F{expected:02}")).exists());
    }

    #[test]
    fn init_ipod_unknown_model_has_artwork_and_photos() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        let ctrl = td.path().join("iPod_Control");
        assert!(
            ctrl.join("Artwork").is_dir(),
            "Artwork dir must exist for unknown model"
        );
        assert!(
            td.path().join("Photos").join("Thumbs").is_dir(),
            "Photos/Thumbs must exist for unknown model"
        );
    }

    #[test]
    fn init_ipod_unknown_model_has_calendars_contacts_notes() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        for name in &["Calendars", "Contacts", "Notes"] {
            assert!(
                td.path().join(name).is_dir(),
                "{name} must exist for non-iPhone model"
            );
        }
    }

    #[test]
    fn init_ipod_creates_itunesdb() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        let itunesdb = td
            .path()
            .join("iPod_Control")
            .join("iTunes")
            .join("iTunesDB");
        assert!(itunesdb.exists(), "iTunesDB must be written");
        let bytes = std::fs::read(&itunesdb).unwrap();
        assert_eq!(&bytes[0..4], b"mhbd", "iTunesDB must start with mhbd magic");
    }

    #[test]
    fn init_ipod_writes_sysinfo_when_model_supplied() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), Some("MA450"), None).unwrap();
        let sysinfo_path = td
            .path()
            .join("iPod_Control")
            .join("Device")
            .join("SysInfo");
        assert!(
            sysinfo_path.exists(),
            "SysInfo must be written when model_number is set"
        );
        let contents = std::fs::read_to_string(&sysinfo_path).unwrap();
        assert!(
            contents.contains("ModelNumStr: MA450"),
            "SysInfo must contain ModelNumStr"
        );
    }

    #[test]
    fn init_ipod_idempotent_when_db_exists() {
        let td = TempDirGuard::new();
        init_ipod(td.path(), None, None).unwrap();
        // Second call must not fail and must not overwrite the existing DB.
        let db_path = td
            .path()
            .join("iPod_Control")
            .join("iTunes")
            .join("iTunesDB");
        let first_mtime = std::fs::metadata(&db_path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        init_ipod(td.path(), None, None).unwrap();
        let second_mtime = std::fs::metadata(&db_path).unwrap().modified().unwrap();
        assert_eq!(
            first_mtime, second_mtime,
            "iTunesDB must not be overwritten on second init_ipod call"
        );
    }

    #[cfg(feature = "iphone")]
    #[test]
    fn init_ipod_device_is_iphone_family_false_by_default() {
        let db = ItunesDb::new();
        assert!(
            !db.device_is_iphone_family(),
            "new ItunesDb without sysinfo must not be iphone family"
        );
    }
}
