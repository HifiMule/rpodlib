# gtkpod-libgpod Migration Notes

## Scope

This Rust project starts with device capability discovery because it has a
bounded surface and feeds several higher-risk decisions in libgpod:

- serial and FireWire GUID discovery
- firmware, family, DB, and shadow DB version discovery
- SQLite and podcast capability checks
- cover art, photo, and chapter image format discovery
- fallback artwork/photo/chapter-image tables when `SysInfoExtended` is absent
- model-number and serial-number identity lookup
- device path discovery under mounted iPod filesystems

Out of scope for the current slices:

- iTunesDB binary read/write
- artwork thumbnail packing and decoding
- hash58/hash72/hashAB generation
- SQLite database generation
- device I/O, callouts, and libimobiledevice integration
- C ABI compatibility wrappers

## Source Map

| C source | Rust module |
| --- | --- |
| `gtkpod-libgpod/src/itdb_plist.c` | `src/plist.rs` |
| `gtkpod-libgpod/src/itdb_sysinfo_extended_parser.c` | `src/sysinfo.rs` |
| `gtkpod-libgpod/src/itdb_device.h` artwork/thumb declarations | `src/sysinfo.rs` |
| `gtkpod-libgpod/src/itdb_device.c` artwork fallback tables | `src/device.rs` |
| `gtkpod-libgpod/src/itdb_device.c` device capability helpers | `src/device.rs` |
| `gtkpod-libgpod/src/itdb_device.c` `ipod_info_table` | `src/ipod_info.rs` |
| `gtkpod-libgpod/src/itdb_device.c` serial suffix mapping | `src/ipod_info.rs` |
| `gtkpod-libgpod/src/itdb.h` `Itdb_IpodModel` | `src/ipod_info.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` path helpers | `src/paths.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` filename conversion / `itdb_filename_on_ipod` | `src/paths.rs`, `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_photoalbum.c` photo path helpers | `src/paths.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` read path (`mhbd`→`mhit`/`mhyp`) | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb.h` `Itdb_Track`, `Itdb_Playlist`, `Itdb_iTunesDB` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_chapterdata.c` chapter data model | `src/chapterdata.rs` |
| `gtkpod-libgpod/src/itdb.h` `Itdb_Chapter`, `Itdb_Chapterdata` | `src/chapterdata.rs` |
| `gtkpod-libgpod/src/itdb_tzinfo.c` Preferences file reader | `src/tzinfo.rs` |
| `gtkpod-libgpod/src/itdb_tzinfo_data.h` city-index table | `src/tzinfo.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` MHOD_ID_CHAPTERDATA parser | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_track.c` `itdb_track_by_id`, `itdb_track_id_tree_*` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_tracks_number*`, `itdb_playlists_number` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` sort comparators (`compTitle` … `compLowestRating`) | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` playlist lookup/membership helpers | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` playlist construction/add/move/remove | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_zlib.c` `itdb_zlib_check_decompress_fimp` (inflate path) | `src/zlib.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `mhsd` type-5 playlist read path | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `process_OTG_file` | `src/itunesdb.rs` |

## Parity Decisions

- The plist parser supports the same core types as libgpod: dictionaries,
  arrays, strings, integers, reals, booleans, and base64 data.
- Date values remain unsupported, matching the documented limitation in
  `itdb_plist.c`.
- Arrays skip unknown element tags, preserving the old SysInfoExtended quirk
  where `<key>` values could appear inside arrays.
- Artwork format lists preserve libgpod's observable reverse order because the
  C parser used `g_list_prepend`.
- Hardcoded fallback artwork slices are stored directly in that observable
  order. The C tables are declared in the opposite order and reversed while
  building `GList` results.
- Unknown or missing `PixelFormat` entries are skipped, as in
  `g_value_to_image_format`.
- `AlignRowBytes` sets `row_bytes_alignment` to `4` when
  `RowBytesAlignment` is absent or zero.
- `SysInfoExtended` format lists take precedence over generation fallbacks,
  matching `itdb_device_get_*_formats`.
- SQLite support follows `SysInfoExtended` when present and uses the libgpod
  generation fallback only when sysinfo is absent.
- Sparse artwork support follows libgpod's combined behavior: a true sysinfo
  value wins, otherwise generation fallback can still report support.
- Shadow DB version support mirrors `itdb_device_get_shadowdb_version`: nonzero
  `SysInfoExtended` values take precedence, zero falls back by generation, and
  unknown nonzero values are preserved as raw libgpod values.
- Path discovery mirrors libgpod's component-by-component case repair and
  control-directory priority: `iTunes_Control`, then `iPod_Control`, then
  `iTunes/iTunes_Control`.
- Filename conversion mirrors `itdb_filename_fs2ipod` / `itdb_filename_ipod2fs`:
  platform path separators become `:` for iTunesDB storage, and `:` becomes the
  platform path separator for filesystem lookups.
- `Track::filename_on_ipod` mirrors `itdb_filename_on_ipod`: it returns `None`
  when `ipod_path` is missing or the target file does not exist, tries the
  direct converted path first, then falls back to component-by-component
  case repair. On case-insensitive filesystems this may return the requested
  casing, matching libgpod's exact-first `g_file_test` branch.
- `iTunesDB` discovery checks `iTunesCDB` first, matching libgpod's compressed
  database preference.
- Music directory counting stops at the first missing `Fnn` entry and uses the
  same case-insensitive path lookup as `itdb_get_path`.
- `ModelNumStr` lookup trims one leading alphabetic character, matching
  `get_ipod_info_from_model_number`.
- Serial lookup uses the last three serial bytes and then exact model-number
  lookup. Duplicate serial suffixes keep the later mapping, matching GLib hash
  insertion behavior.
- Identity resolution prefers `SysInfoExtended` serial lookup, then falls back
  to `ModelNumStr`, then returns the libgpod invalid/unknown sentinels.
- Podcast support and iPhone-family detection follow `SysInfoExtended` when
  present and otherwise use libgpod's generation fallback switches.

## iTunesCDB Decompression Parity Decisions

- Only the inflate (read) path is ported; the compress (write) path is out of scope.
- The compression flag lives at offset `0xa8` in the mhbd header; a value of `1`
  signals zlib-compressed payload, `0` means plain.
- The header boundary (mhbd `header_size` at offset `4`) must be at least `0xa9`
  bytes so that offset `0xa8` falls inside the header; smaller values are rejected.
- `total_size` (mhbd offset `8`) gives the full compressed file length; the
  compressed payload spans `data[header_size..total_size]`, matching the C
  `cSize - headerSize` arithmetic.
- The payload is RFC 1950 zlib format (two-byte zlib header + deflate stream +
  Adler-32 trailer), matching the C `inflateInit` (not `inflateInit2`).
- The compression flag in the returned buffer is cleared to `0`, matching the
  C in-place `*(guint8*)(cts->contents+0xa8) = 0` update.
- The mhbd `total_size` field (offset `8`) in the decompressed buffer is NOT
  updated, matching C behaviour where only `cts->length` is set.
- `ItunesDb::parse` auto-detects the compression flag and decompresses
  transparently; callers do not need a separate `parse_cdb` entry point.

## Timezone Parity Decisions

- `read_prefs_timezone` reads a little-endian `i16` from the iPod `Preferences`
  file at the generation-specific byte offset, mirroring
  `itdb_device_set_timezone_info`.
- File-size dispatch: 2892 bytes → 4G (offset 0xB10), 2924 bytes → 5G video
  (0xB22), 2952/2956/2960 bytes → nano 3G / iPod classic / nano 4G (0xB70).
- 4G conversion subtracts the GMT sentinel 0x19, applies half-hour steps, and
  adds one hour for the DST bit, matching `raw_timezone_to_utc_shift_4g`.
- 5G conversion treats the value as minutes east of Tokyo (UTC+8) and adjusts
  by −8 h, matching `raw_timezone_to_utc_shift_5g`.
- 6G conversion looks up the city index in the same city table as
  `itdb_tzinfo_data.h` (entries with empty `tz_name`, i.e. "Victoria" 0x95,
  are omitted) and parses the TZif v1 file at `/usr/share/zoneinfo/<tz_name>`,
  matching `raw_timezone_to_utc_shift_6g` and `parse_tzdata`.
- `parse_tzif` is called with `start == end == now`, so the DST-detection path
  (`second_transition`) is never taken; only the standard offset applies, which
  is what libgpod wants for timestamp correction.
- The final ±12-hour range guard mirrors the C code; out-of-range values cause
  `read_prefs_timezone` to return `None`.
- The host-timezone fallback (used when the device Preferences file is absent
  or unrecognised) is left to callers; `read_prefs_timezone` returns `None`
  instead of falling back.

## iTunesDB Parity Decisions

- The read path ports `mhbd` → `mhsd` (types 1, 2, 3) → `mhlt`/`mhlp` →
  `mhit`/`mhyp`/`mhip` from `itdb_itunesdb.c`.
- Smart playlists (mhsd type 5) and genius data (type 9) are skipped; the
  public structs do not expose SPL rule fields.
- Play Counts file merging, hash72 extraction, and zlib decompression are out of
  scope; `ItunesDb::parse` operates on raw (uncompressed) bytes only.
- Playlist track ordering reproduces libgpod's sort-then-prepend idiom: mhip
  entries are sorted ascending by the `track_pos` value in their attached
  MHOD type-100 entry, matching the observable list order in libgpod.
- UTF-16 strings are always decoded as little-endian regardless of the file
  endianness flag, matching `fixup_little_utf16` in the C code.
- The iTunes ≤4.7 mhip bug (`total_len == header_len`) is handled by computing
  the true end from the mhod extents rather than using the stored total.
- Timestamps are converted from Mac OS classic epoch (1904-01-01) to Unix
  epoch; zero Mac timestamps produce negative Unix values.
- The `checked` field sense is inverted from the binary format (0=checked → `true`).
- Gapless fields (`pregap`, `samplecount`, `postgap`) are extracted when
  `header_len >= 0xf4`, matching the iTunes 4.7.1+ block in `get_mhit`.
- `gapless_data`, `gapless_track_flag`, and `gapless_album_flag` are extracted
  when `header_len >= 0x148`, matching the iTunes 6+ block.
- `mhii_link` (sparse-artwork back-reference for fat-nano / iPod Classic) is
  extracted when `header_len >= 0x184`.
- `recent_playcount` comes from Play Counts file merging, which is out of scope;
  the field is not present in `Track`.

## Track Lookup and Playlist Sorting Parity Decisions

- `track_by_id` is a linear O(n) scan matching `itdb_track_by_id`; returns
  `None` instead of `NULL` for a missing ID.
- `track_id_map` builds a `BTreeMap<u32, &Track>` matching the GTree created
  by `itdb_track_id_tree_create` / queried by `itdb_track_id_tree_by_id`.
  The caller owns the map; it borrows from the `ItunesDb`.
- `sorted_playlist_tracks` resolves the playlist's `track_ids` slice through
  the map before sorting, silently skipping any ID that does not resolve (the
  same as libgpod ignoring dangling member references).
- String comparators (`Title`, `Album`, `Artist`, `Genre`) treat a missing
  field (`None`) as an empty string `""`, preserving the lexicographic order
  while avoiding panics on optional fields.
- Numeric comparators use `.cmp()` rather than the raw integer subtraction
  used in the C `comp*` functions; this avoids signed overflow on
  `time_added` / `time_played` values that span the full `i64` range.
- Playlist lookup helpers mirror libgpod's observable contracts:
  `master_playlist` only returns the first playlist when it is marked master,
  `podcasts_playlist` scans for the first Podcasts playlist, name lookup is
  exact and case-sensitive, and membership checks use the master playlist when
  no playlist is supplied.
- `track_playlist_count` skips playlist index 0, matching
  `itdb_playlist_contain_track_number` excluding the master playlist.
- `playlist_is_audiobooks` returns false for empty playlists and dangling track
  IDs; otherwise every referenced track must carry the `ITDB_MEDIATYPE_AUDIOBOOK`
  bit.
- Tracks parsed from an iTunesDB are marked `transferred = true`, matching
  `get_mhit()` setting `track->transferred = TRUE`; newly constructed Rust
  tracks default to false, so `tracks_number_nontransferred()` counts pending
  additions the same way as `itdb_tracks_number_nontransferred()`.

## ChapterData Parity Decisions

- `ChapterData` holds an ordered `Vec<Chapter>` matching the `GList *chapters`
  field of `Itdb_Chapterdata`.
- A zero `startpos` is coerced to `1` on insertion, mirroring the
  `itdb_chapterdata_add_chapter` special-case.
- Chapter data MHOD (type 17) is parsed from the iTunesDB binary and wired
  into `Track::chapterdata`.  The QuickTime atom hierarchy (`sean` → `chap` →
  `name`) is walked; chapter title strings are decoded as big-endian UTF-16,
  matching `fixup_big_utf16` in the C code.  The `unk024`/`unk028`/`unk032`
  fields in the MHOD payload are not exposed in the public API.

## Next Slices

1. ~~Add a golden corpus of `SysInfoExtended` fixtures and compare Rust dumps to
   the C `test-sysinfo-extended-parsing` format~~ — **done** (`tests/sysinfo_golden.rs`,
   `tests/fixtures/sysinfo/`). Two synthetic fixtures cover Nano 3G and Classic 6G
   device profiles. `SysInfoProperties::dump()` produces the same `"key: value\n"`
   format as `itdb_sysinfo_properties_dump`. Run `UPDATE_SNAPSHOTS=1 cargo test
   --test sysinfo_golden` to regenerate golden files against real device XML.
2. ~~Add a golden corpus of `iTunesDB` fixtures and verify parser output against
   known values~~ — **done** (`tests/itunesdb_golden.rs`). Eleven synthetic tests
   cover the full mhbd → mhsd → mhlt/mhlp → mhit/mhyp/mhip chain: UTF-8 and
   UTF-16 LE string MHODs, Mac-to-Unix timestamp conversion, `checked` bit
   inversion, sample-rate extraction from `sr_packed`, master-playlist sentinel,
   named-playlist MHOD_TITLE, and ascending-position track ordering.
3. ~~Port `itdb_tzinfo.c` timezone-shift reading~~ — **done** (`src/tzinfo.rs`).
4. ~~Parse chapter data from the iTunesDB binary (MHOD chapter type)~~ — **done**
   (`src/itunesdb.rs`, `Track::chapterdata`).
5. ~~Add C ABI wrappers~~ — **done** (`src/ffi.rs`, `include/rpodlib.h`).
   Exposes IpodInfo lookup, generation-based capability queries, all path
   helpers, and timezone reading.  `Cargo.toml` produces both `cdylib` and
   `rlib` targets.  All `unsafe` blocks are isolated to `src/ffi.rs` behind
   `#[allow(unsafe_code)]`; the rest of the crate keeps `#![deny(unsafe_code)]`.
   The `rpodlib_read_prefs_timezone` return value is seconds (not raw half-hour
   units); `INT32_MIN` signals an absent or unrecognised Preferences file.
6. ~~Wire `SysInfoProperties` into the FFI capability layer~~ — **done**
   (`src/ffi.rs`, `include/rpodlib.h`).  Adds the opaque `RpodlibSysInfo *`
   handle with `rpodlib_sysinfo_parse(xml, len)` / `rpodlib_sysinfo_free`, plus
   the `rpodlib_device_caps_*` family (supports_artwork/photo/chapter_image/
   video/podcast/sqlite/sparse_artwork, is_shuffle, is_iphone_family,
   shadow_db_version).  Passing `NULL` for sysinfo falls back to
   generation-only answers identical to `rpodlib_generation_*`.
7. ~~Port track ID lookup and playlist sort orders~~ — **done** (`src/itunesdb.rs`).
   Adds `ItunesDb::track_by_id` (O(n) linear scan), `ItunesDb::track_id_map`
   (O(log n) `BTreeMap`), `SortOrder` enum (12 variants), and
   `ItunesDb::sorted_playlist_tracks`.  Golden tests cover all sort orders and
   both lookup methods.
8. ~~Port zlib-compressed iTunesDB (iTunesCDB)~~ — **done** (`src/zlib.rs`).
   `ItunesDb::parse` auto-detects the compression flag at offset `0xa8` and
   transparently inflates the payload using `flate2::ZlibDecoder` before
   parsing.  Four golden tests cover: auto-decompression, field-level value
   verification, uncompressed flag-zero pass-through, and round-trip parity
   between compressed and uncompressed builds of the same database.

9. ~~C FFI wrappers for ItunesDb/Track/Playlist/SortOrder~~ — **done**
   (`src/ffi.rs`, `include/rpodlib.h`).
   Adds four new opaque handle types (`RpodlibItunesDb`, `RpodlibTrack`,
   `RpodlibPlaylist`, `RpodlibTrackList`) and 35 new exported functions:
   - Lifecycle: `rpodlib_itunesdb_parse`, `rpodlib_itunesdb_free`
   - Track/playlist accessors: `rpodlib_itunesdb_track_count`,
     `rpodlib_itunesdb_track_at`, `rpodlib_itunesdb_track_by_id`,
     `rpodlib_itunesdb_playlist_count`, `rpodlib_itunesdb_playlist_at`
   - Sorted list: `rpodlib_itunesdb_sorted_playlist_tracks`,
     `rpodlib_track_list_count`, `rpodlib_track_list_at`,
     `rpodlib_track_list_free` (with `RPODLIB_SORT_*` constants for all 12
     `SortOrder` variants)
   - Track field getters: `id`, `title`, `artist`, `album`, `album_artist`,
     `composer`, `genre`, `ipod_path`, `duration_ms`, `play_count`,
     `time_added`, `time_played`, `rating`, `year`, `bitrate`, `track_number`
   - Playlist field getters: `id`, `name`, `is_master`, `is_podcast`,
     `track_count`, `track_id_at`
   All `unsafe` entry points catch panics.  `RpodlibTrack` and
   `RpodlibPlaylist` are borrowed from the owning `RpodlibItunesDb`; the
   database must outlive the sorted list.

## Smart Playlist Parity Decisions

- `SplAction::is_known` mirrors `itdb_spl_action_known()`: all documented
  integer/string/date/binary actions return true, and libgpod's two
  `BINARY_UNKNOWN` action codes are treated as recognised even though their
  field/action category remains unknown.
- `is_spl` is set to `true` when either MHOD type 50 (`MHOD_SPLPREF`) or type 51
  (`MHOD_SPLRULES`) is present in the mhyp, matching the C `plitem->is_spl = TRUE`
  assignments.
- `SplPref` fields are parsed from the little-endian payload immediately following
  the 24-byte MHOD header.  The `limitsort_opposite` flag at payload+13 is ORed into
  `limitsort` as the high bit (0x80000000), matching the `ItdbLimitSort` note in `itdb.h`.
- The `SLst` block uses big-endian byte order throughout, including the header and all
  per-rule integer fields, matching the comment "for some reason the SLst part is the
  only part of the iTunesDB with big-endian encoding" in `get_mhod()`.
- The SLst header is exactly 136 bytes (hardcoded in the C code); `unk004`, `numrules`,
  and `match_operator` are at offsets +4, +8, +12 within the block.
- Per-rule fields: `field` and `action` at the rule start; then 44 bytes of padding;
  then a `length` u32 BE giving either the UTF-16 BE string byte count (string fields)
  or `0x44` (68 bytes, all other types).
- String rule payloads are decoded as big-endian UTF-16, matching `fixup_big_utf16`.
- The field-type classification (`SplField::field_type()`) and date-conversion trigger
  (`spl_date_needs_conversion`) mirror `itdb_splr_get_field_type()` and the
  `at == ITDB_SPLAT_DATE || at == ITDB_SPLAT_RANGE_DATE` check in `get_mhod()`.
- For DATE fields with IS_INT / IS_NOT_INT / IS_GREATER_THAN / IS_NOT_GREATER_THAN /
  IS_LESS_THAN / IS_NOT_LESS_THAN / IS_IN_THE_RANGE / IS_NOT_IN_THE_RANGE actions,
  `fromvalue` and `tovalue` are converted from Mac epoch to Unix epoch (lower 32 bits
  only), matching the C `device_time_mac_to_time_t` call.
- Smart playlists from `mhsd` type 5 are parsed after the normal type-2/type-3
  playlist section, matching `parse_fimp()`. They are stored in
  `ItunesDb::mhsd5_playlists` instead of `ItunesDb::playlists`, matching
  libgpod's private `mhsd5_playlists` list.
- The extended `mhyp` header subtype at offset `0x50` is exposed as
  `Playlist::mhsd5_type` only for type-5 playlists.

## PlayCounts File Parity Decisions

- Three file formats are supported, in priority order matching `playcounts_init()`:
  1. `"Play Counts"` binary (`mhdp`/`pdhm` magic) — positional merge by track order.
  2. `"iTunesStats"` binary (Shuffle-specific) — positional merge.
  3. `"PlayCounts.plist"` XML — merge by `track.dbid` (via `persistentID` key).
- The `mhdp` parser accepts both little-endian (`mhdp`) and big-endian (`pdhm`) files,
  toggling all integer reads uniformly, matching `fcontents_set_reversed`.
- Files smaller than `0x60` bytes are treated as empty (no entries), matching the C
  guard `filestat.st_size >= 0x60`.
- Entry lengths `0x0c` / `0x10` / `0x14` / `0x1c` are all supported; `rating` requires
  entry_length >= `0x10`, skip fields require `0x1c`.
- `Track::recent_playcount` and `Track::recent_skipcount` are set to per-entry counts;
  `play_count` and `skip_count` are incremented.
- `time_played` and `bookmark_time_ms` are only updated when the file entry's values
  are non-zero, matching the C `if (playcount->time_played)` / `if
  (playcount->bookmark_time)` guards.
- `mark_unplayed` is set to `true` when `playcount != 0`, matching
  `track->mark_unplayed = 0x01`.
- When a file entry carries a rating different from `track.rating`, the old value is
  saved to `app_rating` before overwriting, matching C behaviour.
- The iTunesStats new format (32-bit entries, `entry_num` at offset 0) is detected
  heuristically: if the first entry's `entry_length` is ≥ 32 and the file is large
  enough to hold all entries, the new format is assumed; otherwise the old Shuffle 2G
  format (24-bit counts, `entry_num` as u24 at offset 0) is used.

## On-The-Go Playlist Parity Decisions

- `ItunesDb::add_otg_playlist` ports `process_OTG_file()` for already-loaded
  `OTGPlaylistInfo*` bytes. File discovery and automatic numbering remain with
  callers.
- The parser accepts normal `mhpo` and reversed-endian `ophm` headers, matching
  libgpod's retry with `fcontents_set_reversed(TRUE)`.
- Header lengths below `0x14` and entry lengths below `0x04` are rejected; longer
  headers and entries are accepted with extra bytes ignored.
- OTG entries are zero-based indexes into `ItunesDb::tracks`, matching
  `g_list_nth_data(fimp->itdb->tracks, num)`. Dangling indexes are rejected.
- Empty OTG files add no playlist. Non-empty files append a normal manual-sort
  playlist named by the caller, or `"OTG Playlist"` when no name is supplied.

## Completed Slices

10. ~~Smart playlist rule parsing~~ — **done** (`src/itunesdb.rs`).
    Adds `SplPref`, `SplRule`, `SplRules`, and related enums; extends `Playlist`
    with `is_spl`, `spl_pref`, `spl_rules`.  Golden tests in
    `tests/spl_playcounts_golden.rs`.

11. ~~PlayCounts file merging~~ — **done** (`src/playcounts.rs`).
    Adds `parse_play_counts`, `parse_itunesstats`, `parse_playcounts_plist`,
    `merge_playcounts`, and `merge_playcounts_by_dbid`.  Extends `Track` with
    `recent_playcount` and `recent_skipcount`.

12. ~~Smart playlist evaluation~~ — **done** (`src/itunesdb.rs`).
    Adds `SplRule::eval` (mirrors `itdb_splr_eval()`), `ItunesDb::playlist_by_id`,
    and `ItunesDb::spl_update` (mirrors `itdb_spl_update()`).  All six field type
    branches are covered: String, Int, Boolean, Date, Playlist, BinaryAnd.
    String comparisons use Unicode case folding (`.to_lowercase()`), matching
    `g_utf8_casefold`.  IS_IN_THE_LAST / IS_NOT_IN_THE_LAST use
    `SystemTime::now()` in place of `time(NULL)`.  The limit phase reproduces the
    C sort-then-take loop with `LimitType` (Songs/Minutes/Hours/MB/GB) and all 13
    `LimitSort` variants.  Golden tests added to `tests/spl_playcounts_golden.rs`:
    20 unit tests covering eval for every field type + branch, plus 8 integration
    tests for `spl_update` (no-rules, check_rules=false, AND/OR match, checked-only,
    limit-songs, limit-minutes, non-SPL early-exit).

13. ~~SPL batch update, playlist shuffle, and rule validation~~ — **done** (`src/itunesdb.rs`).
    Adds `SplActionType` enum and `SplRule::action_type()` (mirrors
    `itdb_splr_get_action_type()`), `SplRule::validate()` (mirrors
    `itdb_splr_validate()`, normalises `Numeric` sub-fields — fromdate/fromunits/
    todate/tounits/tovalue — to the canonical form for the rule's resolved action
    type), `Playlist::shuffle()` (Fisher-Yates, mirrors `itdb_playlist_randomize()`),
    `ItunesDb::spl_update_all()` (mirrors `itdb_spl_update_all()`, returns
    `HashMap<u64, Vec<&Track>>`), and `ItunesDb::spl_update_live()` (mirrors
    `itdb_spl_update_live()`, restricts to playlists with `live_update=true`).
    `SplActionType` is re-exported from the crate root.  22 golden tests added to
    `tests/spl_playcounts_golden.rs`: 10 `action_type` coverage tests (all field-
    type branches), 5 `validate` tests (Int-single, RangeInt, InTheLast, String
    no-op, invalid returns false), 2 `shuffle` tests (reorders, single-element noop),
    and 5 `spl_update_all/live` integration tests.

14. ~~Playlist lookup and membership helpers~~ — **done** (`src/itunesdb.rs`,
    `src/ffi.rs`, `include/rpodlib.h`).
    Adds `ItunesDb::playlist_by_index`, `playlist_by_name`, `master_playlist`,
    `podcasts_playlist`, `playlist_contains_track`, `track_playlist_count`, and
    `playlist_is_audiobooks`, plus `Playlist::contains_track`, `add_track`, and
    `remove_track`.  FFI now exposes playlist lookup by ID/name, master and
    Podcasts playlist discovery, non-master membership counts, and audiobook
    playlist checks.  Unit tests cover libgpod's index-0 master invariant,
    exact name matching, `NULL`-playlist membership fallback, master-skip
    membership counts, empty/dangling audiobook behavior, and playlist track-ID
    add/remove ordering.

15. ~~Track transferred-state and count helpers~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `Track::transferred`, `ItunesDb::tracks_number`,
    `tracks_number_nontransferred`, and `playlists_number`. Parsed tracks are
    marked transferred; newly added/default tracks remain non-transferred until
    caller-side sync code marks them. FFI exposes
    `rpodlib_itunesdb_nontransferred_track_count` and
    `rpodlib_track_transferred`.

16. ~~Parse `mhsd` type-5 smart/system playlists~~ — **done**
    (`src/itunesdb.rs`, `tests/itunesdb_golden.rs`).
    Adds `ItunesDb::mhsd5_playlists`, `mhsd5_playlists_number`,
    `mhsd5_playlist_by_index`, and `Playlist::mhsd5_type`.  The normal
    playlist list and `playlists_number()` remain unchanged, preserving
    libgpod's split between public playlists and private type-5 playlists.
    Golden coverage builds a synthetic type-5 section with an extended `mhyp`
    header, title MHOD, and SPL pref MHOD.

17. ~~Parse On-The-Go playlist files~~ — **done**
    (`src/itunesdb.rs`, `tests/itunesdb_golden.rs`).
    Adds `ItunesDb::add_otg_playlist`, which parses one `OTGPlaylistInfo*`
    `mhpo` file, resolves entries by track index, appends a normal playlist for
    non-empty files, and rejects dangling references. Golden tests cover normal
    little-endian files, reversed-endian files, empty files, dangling track
    indexes, and short header/entry validation.

18. ~~Playlist lifecycle helpers~~ — **done** (`src/itunesdb.rs`).
    Adds `Playlist::new`, `Playlist::duplicate_for_add`,
    `ItunesDb::add_playlist`, `add_mhsd5_playlist`, `move_playlist`,
    `remove_playlist`, and `playlist_exists`.  New smart playlists receive
    libgpod's defaults (`live_update=true`, `check_rules=true`,
    `limit_type=Hours`, `limit_sort=Random`, `limit_value=2`, and one
    `Artist contains ""` rule). Adding a playlist assigns a unique ID when
    the incoming ID is zero and fills missing manual-sort/timestamp defaults.
    Type-5 playlists stay in the private `mhsd5_playlists` list and are not
    counted by `playlists_number()`.

19. ~~Smart playlist rule lifecycle helpers~~ — **done** (`src/itunesdb.rs`).
    Adds `Playlist::add_spl_rule`, `add_default_spl_rule`,
    `remove_spl_rule`, and `copy_spl_rules_from`, mirroring
    `itdb_splr_add`, `itdb_splr_add_new`, `itdb_splr_remove`, and
    `itdb_spl_copy_rules`. Rust removes rules by vector index rather than raw
    pointer identity; insertion uses `None` for libgpod's append-at-end
    sentinel. Rule-copying deep-clones the source SPL preferences and rules
    while leaving playlist identity, members, and title untouched.

20. ~~C ABI accessors for private `mhsd` type-5 playlists~~ — **done**
    (`src/ffi.rs`, `include/rpodlib.h`). Adds
    `rpodlib_itunesdb_mhsd5_playlist_count`,
    `rpodlib_itunesdb_mhsd5_playlist_at`, and
    `rpodlib_playlist_mhsd5_type`, preserving libgpod's separation between
    normal playlists and the private `mhsd5_playlists` list. The subtype
    getter returns `-1` for `NULL` or normal playlists so C callers can
    distinguish absent type-5 metadata from a concrete subtype.

21. ~~Smart playlist action recognition~~ — **done** (`src/itunesdb.rs`,
    `src/ffi.rs`, `include/rpodlib.h`, `tests/spl_playcounts_golden.rs`).
    Adds `SplAction::is_known` and `rpodlib_spl_action_known`, matching
    `itdb_spl_action_known()` for every libgpod-recognised action code,
    including `BINARY_UNKNOWN1` and `BINARY_UNKNOWN2`. Unknown action values
    return false; field/action compatibility remains the job of
    `SplRule::action_type()`.

22. ~~Track filename conversion and on-device path resolution~~ — **done**
    (`src/paths.rs`, `src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `filename_fs_to_ipod`, `filename_ipod_to_fs`, and
    `Track::filename_on_ipod`, plus C ABI wrappers
    `rpodlib_filename_fs_to_ipod`, `rpodlib_filename_ipod_to_fs`, and
    `rpodlib_track_filename_on_ipod`. Tests cover colon/slash conversion,
    direct path lookup, case-repair fallback, missing paths, and C ABI null
    handling.
