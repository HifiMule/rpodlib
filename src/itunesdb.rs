//! Read-only iTunesDB binary parser.
//!
//! Ports the read path from `gtkpod-libgpod/src/itdb_itunesdb.c`.
//! Handles the `mhbd` → `mhsd` → `mhlt`/`mhlp` → `mhit`/`mhyp`/`mhip` chain.
//!
//! Out of scope: write path, artwork thumbnails, hash72.

use crate::paths::{filename_ipod_to_fs, resolve_path};
use crate::{chapterdata::ChapterData, Error, ErrorKind, Result};
use std::cmp::Reverse;
use std::path::{Path, PathBuf};

/// Seconds between the Mac OS classic epoch (1904-01-01) and Unix epoch.
const MAC_EPOCH_DIFF: i64 = 2_082_844_800;
/// Manual playlist order. Matches `ITDB_PSO_MANUAL` in `itdb.h`.
const PLAYLIST_SORT_MANUAL: u32 = 1;

fn mac_to_unix(t: u32) -> i64 {
    t as i64 - MAC_EPOCH_DIFF
}

fn itunes_err(msg: impl Into<String>) -> Error {
    Error::parse(ErrorKind::ItunesDb, msg)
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
            })
        } else if data[..4] == reversed_magic {
            Some(Self {
                data,
                reversed: true,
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
    pub rating: u8,
    pub app_rating: u8,
    pub bpm: u16,
    pub artwork_count: u16,
    /// Unknown field at binary offset 126.  Always 0xffff for MP3/AAC,
    /// 0x0001 for Audible, 0x0000 for WAV and unrecognised formats.
    pub unk126: u16,
    pub artwork_size: u32,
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
#[derive(Debug)]
pub struct ItunesDb {
    pub version: u32,
    pub id: u64,
    /// Timezone offset in seconds from UTC.
    pub tz_offset: i32,
    pub tracks: Vec<Track>,
    pub playlists: Vec<Playlist>,
    /// Smart/system playlists from `mhsd` type 5.
    ///
    /// Mirrors libgpod's private `mhsd5_playlists` list and is intentionally
    /// not counted by [`ItunesDb::playlists_number`].
    pub mhsd5_playlists: Vec<Playlist>,
}

impl ItunesDb {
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
        // Compression flag: offset 0xa8 == 1 means the payload is zlib-compressed.
        let decompressed;
        let data = if data.len() > 0xa8 && data[0xa8] == 1 {
            decompressed = crate::zlib::decompress_itunesdb(data)?;
            decompressed.as_slice()
        } else {
            data
        };
        let reader = Reader::from_bytes(data).ok_or_else(|| itunes_err("missing mhbd magic"))?;
        parse_mhbd(&reader)
    }

    /// Read an iTunesDB file from disk and parse it.
    pub fn parse_file(path: &Path) -> Result<Self> {
        let data = std::fs::read(path)?;
        Self::parse(&data)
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

fn unix_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Track {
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

    /// Clear all artwork thumbnail metadata on this track.
    ///
    /// Mirrors `itdb_track_remove_thumbnails()` in `itdb_track.c`.
    pub fn remove_thumbnails(&mut self) {
        self.artwork_size = 0;
        self.artwork_count = 0;
        self.mhii_link = 0;
        self.has_artwork = 0x02; // 0x02 = "no artwork present"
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
        let relative = fs_path.trim_start_matches(std::path::MAIN_SEPARATOR);
        let direct = mountpoint.join(relative);
        if direct.exists() {
            return Some(direct);
        }

        let components = ipod_path.split(':').take(10);
        resolve_path(mountpoint, components)
    }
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
// Top-level parser — mirrors parse_fimp() in itdb_itunesdb.c
// ---------------------------------------------------------------------------

fn parse_mhbd(r: &Reader<'_>) -> Result<ItunesDb> {
    // mhbd header layout (offsets from file start):
    //   +0x04  header_len   u32  — length of just the mhbd header
    //   +0x10  version      u32
    //   +0x14  mhsd_count   u32  — number of mhsd sections that follow
    //   +0x18  id           u64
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
    let tz_offset = r.i32_at(0x6c).unwrap_or(0);

    // Locate mhsd sections by type (find_mhsd in the C code).
    let mhsd_1 = find_mhsd(r, 1, mhbd_hlen, mhsd_count)
        .ok_or_else(|| itunes_err("mhsd type 1 (track list) not found"))?;
    let mhsd_3 = find_mhsd(r, 3, mhbd_hlen, mhsd_count);
    let mhsd_2 = find_mhsd(r, 2, mhbd_hlen, mhsd_count);
    let mhsd_5 = find_mhsd(r, 5, mhbd_hlen, mhsd_count);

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

    Ok(ItunesDb {
        version,
        id,
        tz_offset,
        tracks,
        playlists,
        mhsd5_playlists,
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
    let compilation = r.u8_at(seek + 30).unwrap_or(0) != 0;
    let rating = r.u8_at(seek + 31).unwrap_or(0);
    let time_modified = mac_to_unix(r.u32_at(seek + 32).unwrap_or(0));
    let size = r.u32_at(seek + 36).unwrap_or(0);
    let duration_ms = r.u32_at(seek + 40).unwrap_or(0);
    let track_number = r.u32_at(seek + 44).unwrap_or(0);
    let track_count = r.u32_at(seek + 48).unwrap_or(0);
    let year = r.u32_at(seek + 52).unwrap_or(0);
    let bitrate = r.u32_at(seek + 56).unwrap_or(0);
    let sr_packed = r.u32_at(seek + 60).unwrap_or(0);
    let sample_rate = (sr_packed >> 16) as u16;
    let volume = r.i32_at(seek + 64).unwrap_or(0);
    let start_time_ms = r.u32_at(seek + 68).unwrap_or(0);
    let stop_time_ms = r.u32_at(seek + 72).unwrap_or(0);
    let sound_check = r.u32_at(seek + 76).unwrap_or(0);
    let play_count = r.u32_at(seek + 80).unwrap_or(0);
    let play_count2 = r.u32_at(seek + 84).unwrap_or(0);
    let time_played = mac_to_unix(r.u32_at(seek + 88).unwrap_or(0));
    let disc_number = r.u32_at(seek + 92).unwrap_or(0);
    let disc_count = r.u32_at(seek + 96).unwrap_or(0);
    let drm_user_id = r.u32_at(seek + 100).unwrap_or(0);
    let time_added = mac_to_unix(r.u32_at(seek + 104).unwrap_or(0));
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
    let time_released = mac_to_unix(r.u32_at(seek + 140).unwrap_or(0));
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
            mac_to_unix(r.u32_at(seek + 160).unwrap_or(0)),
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
                    fromvalue = mac_to_unix(fromvalue as u32) as u64;
                    tovalue = mac_to_unix(tovalue as u32) as u64;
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
    let timestamp = mac_to_unix(r.u32_at(seek + 24).unwrap_or(0));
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
                track_positions.push((track_id, pos));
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
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_to_unix_known_values() {
        // Mac epoch 0 → Unix timestamp -2082844800 (before Unix epoch)
        assert_eq!(mac_to_unix(0), -2_082_844_800);
        // Exactly the Unix epoch itself
        assert_eq!(mac_to_unix(2_082_844_800), 0);
        // A real timestamp: 2009-01-01 00:00:00 UTC
        // Mac epoch: 1230768000 + 2082844800 = 3313612800 → Unix: 1230768000
        assert_eq!(mac_to_unix(3_313_612_800), 1_230_768_000);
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
            id: 0,
            tz_offset: 0,
            tracks: vec![],
            playlists: vec![],
            mhsd5_playlists: vec![],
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
            id: 0,
            tz_offset: 0,
            tracks: vec![Track {
                id: 1,
                ..Default::default()
            }],
            playlists: vec![],
            mhsd5_playlists: vec![],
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
    fn database_count_helpers_match_libgpod_contracts() {
        let db = ItunesDb {
            version: 1,
            id: 0,
            tz_offset: 0,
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
            id: 0,
            tz_offset: 0,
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
            version: 1,
            id: 0,
            tz_offset: 0,
            tracks: vec![],
            playlists: vec![playlist(9, "Regular", vec![])],
            mhsd5_playlists: vec![],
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
}
