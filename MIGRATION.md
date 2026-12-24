# gtkpod-libgpod Migration Notes

## Scope

This Rust project started with device capability discovery because it has a
bounded surface and feeds several higher-risk decisions in libgpod.  The active
migration scope now includes:

- serial and FireWire GUID discovery
- firmware, family, DB, and shadow DB version discovery
- SQLite and podcast capability checks
- cover art, photo, and chapter image format discovery
- thumbnail image record interpretation (`mhni`) and thumbnail byte-order helpers
- artwork metadata lifecycle (`Artwork`, `Thumb`, `IpodThumbItem`)
- thumbnail pixel packing and native .ithmb decoding to tightly packed RGB
- PhotoDB/ArtworkDB binary parse + serialize (`parse_photo_db`, `serialize_photo_db`)
- iTunesDB checksum primitives, starting with hash58 write support
- fallback artwork/photo/chapter-image tables when `SysInfoExtended` is absent
- model-number and serial-number identity lookup
- device path discovery under mounted iPod filesystems
- iTunesDB binary read/write, playlist/track helpers, copy/finalize flows,
  shuffle database writing, play-count merging, and chapter data
- flat `SysInfo` key/value store (`/iPod_Control/Device/SysInfo`) — `FlatSysInfo`
- iPhone/iPod touch sync session management (`iphone` feature, `src/iphone.rs`)
  using `jkcoxson/idevice` as the libimobiledevice replacement
- Device filesystem abstraction (`src/device_fs.rs`) with `LocalFs` and
  AFC-backed `AfcFs` implementations of the `DeviceFs` trait, plus `*_fs`
  path helpers in `src/paths.rs`
- iPhone device enumeration (`iphone::list_connected_devices`) and
  high-level `IpodDevice::open_fs(udid)` that holds the sync lock + AFC
  filesystem + parsed iTunesDB together
- DeviceFs-based track copy (`cp_file_fs`, `cp_get_dest_filename_fs`,
  `ItunesDb::cp_track_to_ipod_fs`) for pushing local files to an iPhone
- DeviceFs-based artwork sync (`IpodDevice::sync_artwork_fs`,
  `GeneratedArtwork::install_new_fs`, `MergedArtwork::install_fs`,
  `merge_existing_artwork_fs`)
- DeviceFs-based SQLite companion install (`install_staged_to_device_fs`)
  for uploading locally staged companion databases to an iPhone
- C ABI wrappers for the migrated Rust surface

Remaining out of scope:

- experimental thumbnail formats
- SQLite database generation
- complete libgpod C ABI parity beyond the explicitly migrated wrappers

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
| `gtkpod-libgpod/src/itdb_chapterdata.c` C ABI (`itdb_chapterdata_new/free/duplicate/add_chapter/unlink_chapter/remove_chapter/remove_chapters`, `itdb_chapter_new/duplicate/free`) | `src/ffi.rs` |
| `gtkpod-libgpod/src/itdb.h` `Itdb_Chapter`, `Itdb_Chapterdata` | `src/chapterdata.rs` |
| `gtkpod-libgpod/src/itdb_tzinfo.c` Preferences file reader | `src/tzinfo.rs` |
| `gtkpod-libgpod/src/itdb_tzinfo_data.h` city-index table | `src/tzinfo.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` MHOD_ID_CHAPTERDATA parser | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_track.c` `itdb_track_new`, `itdb_track_add`, `itdb_track_remove`, `itdb_track_unlink`, `itdb_track_duplicate`, `itdb_track_by_id`, `itdb_track_id_tree_*` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_tracks_number*`, `itdb_playlists_number` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` sort comparators (`compTitle` … `compLowestRating`) | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` playlist lookup/membership helpers including `itdb_playlist_add_track` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` playlist construction/add/move/remove | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `playcounts_init` | `src/playcounts.rs` |
| `gtkpod-libgpod/src/itdb_zlib.c` `itdb_zlib_check_decompress_fimp` (inflate path) | `src/zlib.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `mhsd` type-5 playlist read path | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `process_OTG_file` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` write path (`mk_mhbd`, `mk_mhlt`, `mk_mhit`, `mk_mhod`, `mk_mhlp`, `mk_mhyp`, `mk_mhip`, `mk_mhla`, `mk_mhia`, `mk_mhli`, `mk_mhii`) | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_write_file` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_rename_files` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_cp_get_dest_filename`, `itdb_cp`, `itdb_cp_finalize` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_device.c` `itdb_device_get_checksum_type` | `src/device.rs` |
| `gtkpod-libgpod/src/db-image-parser.c` `ipod_image_new_from_mhni`, image format lookup | `src/image.rs` |
| `gtkpod-libgpod/src/itdb_thumb.c` `itdb_thumb_get_byteorder` | `src/image.rs` |
| `gtkpod-libgpod/src/itdb_artwork.c` `itdb_artwork_new`, `itdb_artwork_free`, `itdb_artwork_duplicate`, `itdb_artwork_remove_thumbnails` | `src/artwork.rs` |
| `gtkpod-libgpod/src/itdb_artwork.c` `itdb_artwork_set_thumbnail`, `itdb_artwork_set_thumbnail_from_data` | `src/artwork.rs`, `src/ffi.rs` |
| `gtkpod-libgpod/src/itdb_thumb.h` `Itdb_Thumb`, `Itdb_Thumb_Ipod_Item` | `src/artwork.rs` |
| `gtkpod-libgpod/src/itdb_thumb.c` `itdb_thumb_new_from_file`, `itdb_thumb_new_from_data`, `itdb_thumb_ipod_new`, `itdb_thumb_free`, `itdb_thumb_duplicate`, `itdb_thumb_get_rotation`, `itdb_thumb_set_rotation`, `itdb_thumb_ipod_add`, `itdb_thumb_ipod_get_item_by_type`, `itdb_thumb_ipod_get_thumbs`, `itdb_thumb_ipod_get_filename`, `itdb_thumb_new_item_from_ipod` | `src/artwork.rs` |
| `gtkpod-libgpod/src/rijndael.c` AES-128 CBC encrypt/decrypt | `src/aes.rs` |
| `gtkpod-libgpod/src/itdb_hash58.c` hash58 key/HMAC/write path | `src/hash.rs` |
| `gtkpod-libgpod/src/itdb_hash72.c` iTunesDB SHA-1 normalization | `src/hash.rs` |
| `gtkpod-libgpod/src/itdb_hash72.c` `hash_generate`, `hash_extract`, `Hash78Info`, `itdb_hash72_extract_hash_info`, `itdb_hash72_compute_hash_for_sha1`, `itdb_hash72_write_hash` | `src/hash.rs` |
| `gtkpod-libgpod/src/itdb_hashAB.c` iTunesDB SHA-1 normalization | `src/hash.rs` |
| `gtkpod-libgpod/src/itdb_hashAB.c` `itdb_hashAB_write_hash` (stub) | `src/hash.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_parse` (mountpoint entry point) | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_write` (mountpoint write entry point) | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_cp_track_to_ipod` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_itunesdb.c` `itdb_chapterdata_build_chapter_blob_internal` | `src/itunesdb.rs` |
| `gtkpod-libgpod/src/itdb_playlist.c` `itdb_playlist_by_nr` | `src/itunesdb.rs`, `src/ffi.rs` |
| `gtkpod-libgpod/src/itdb_track.c` `itdb_track_set_thumbnails` (track-metadata side) | `src/itunesdb.rs`, `src/ffi.rs` |
| `gtkpod-libgpod/src/itdb_track.c` `itdb_track_set_thumbnails_from_data` (track-metadata side) | `src/itunesdb.rs`, `src/ffi.rs` |
| `gtkpod-libgpod/src/itdb_photoalbum.c` `itdb_photodb_new`, `itdb_photodb_create`, `itdb_photodb_free`, `itdb_get_max_photo_id`, `itdb_photodb_photoalbum_new`, `itdb_photodb_photoalbum_free`, `itdb_photodb_photoalbum_create`, `itdb_photodb_photoalbum_add`, `itdb_photodb_photoalbum_remove`, `itdb_photodb_photoalbum_unlink`, `itdb_photodb_photoalbum_add_photo`, `itdb_photodb_photoalbum_by_name`, `itdb_photodb_remove_photo` | `src/photodb.rs` |
| `gtkpod-libgpod/src/db-artwork-parser.c` PhotoDB parse path | `src/artworkdb.rs` |
| `gtkpod-libgpod/src/db-artwork-writer.c` PhotoDB write path | `src/artworkdb.rs` |
| `gtkpod-libgpod/src/itdb_track.c` `itdb_track_has_thumbnails`, `itdb_track_remove_thumbnails` | `src/itunesdb.rs`, `src/ffi.rs` |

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
- `ItunesDb::cp_get_dest_filename` mirrors `itdb_cp_get_dest_filename` for
  caller-supplied mountpoints: an existing resolved `Track.ipod_path` wins;
  otherwise a fresh unused `libgpodNNNNNN.ext` path is selected under a random
  consecutive `Music/Fnn` directory, preserving the source suffix in lowercase.
- `Track::finalize_copy` mirrors `itdb_cp_finalize`: it requires the copied
  destination to exist below the mountpoint, marks the track transferred, sets
  byte size, derives the four-byte uppercase `filetype_marker` from the suffix,
  and stores the mount-relative destination in colon-separated iPod path form.
- `cp_file` mirrors `itdb_cp`: it streams bytes from the source to the chosen
  destination, creates or truncates the destination, and removes the destination
  path when any copy step fails.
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
- Checksum type selection mirrors `itdb_device_get_checksum_type`: a present
  `SysInfoExtended.DBVersion` takes precedence (`0..=2` none, `3` hash58,
  `4` hash72, `5` hashAB, other values unknown), otherwise generation fallback
  selects hash58/hash72/hashAB for the same model families as libgpod.
- `aes128_cbc_encrypt` / `aes128_cbc_decrypt` port `rijndael.c` exactly: the
  last partial block is zero-padded before encrypt/decrypt (matching the C
  `aes_encrypt`/`aes_decrypt` zero-fill), and the output length equals the
  input length rounded up to the nearest 16-byte boundary.
- `hash72_generate` and `hash72_extract` use the same fixed AES key as libgpod
  (`0x618ca10d…`), embedded as `HASH72_AES_KEY`.
- `hash72_read_hash_info` (private helper) deletes the HashInfo file on UUID
  mismatch, matching libgpod's `g_unlink` call.
- `write_hash_ab` uses the bundled `wasm/calcHashAB.wasm` port of
  `libhashab.so`'s `calcHashAB`, with the same fixed
  `ABCDEFGHIJKLMNOPQRSTUVW` random byte string as libgpod.

## Track Constructor Parity Decisions

- `Track::new()` mirrors `itdb_track_new()`: creates a zero-initialised track
  and sets `visible = true` (matching `track->visible = 1`).  Artwork and the
  private `priv` sub-object have no Rust equivalents and are omitted; `chapterdata`
  defaults to `None`.
- `ItunesDb::add_track` now assigns a unique non-zero `id` when the incoming
  `track.id == 0`.  The C code leaves `id` at its zeroed value and reassigns
  all IDs sequentially at write time; the Rust code assigns a provisional `id`
  immediately so callers can use it for playlist membership before serialization.
  The serialize path still reassigns IDs sequentially (1-based), preserving
  write-time ID semantics.
- `rpodlib_itunesdb_add_track` returns the assigned track `id` (always ≥ 1)
  on success and `0` on null input, giving C callers a stable key for
  `rpodlib_itunesdb_playlist_add_track` and the existing getter functions.
- `rpodlib_itunesdb_playlist_add_track` mirrors `itdb_playlist_add_track()`:
  adds a track by ID to a playlist by ID; validates both IDs before inserting
  and returns `0` if either is missing.  The C function accepts a pointer and
  updates `track->itdb`; the Rust version has no back-pointer on `Track`.

## iTunesSD (iPod Shuffle) Write Parity Decisions

- `serialize_itunessd(is_2g_shuffle)` selects between the old 24-bit Shuffle 2G format
  and the newer bdhs/hths/rths/hphs/lphs format, mirroring `is_shuffle_2g()` in the C
  code.  Callers derive `is_2g_shuffle` from `DeviceCapabilities::shadow_db_version() == 1`
  (matching `ITDB_SHADOW_DB_V1`).
- The bdhs header is always 64 bytes; `fix_header` (not `fix_short_header`) writes its
  size at `bdhs+8` rather than `bdhs+4`.  The hths/rths/hphs/lphs headers use
  `fix_short_header` (size at `header+4`).
- Absolute file offsets for track list (`bdhs+36`) and playlist list (`bdhs+40`) are
  backfilled during hths/hphs construction, matching the C `put32lint_seek` calls.
- Track ordering mirrors `prepare_itdb_for_write()`: master-playlist members appear first
  (in MPL order), then non-MPL tracks in their original `self.tracks` order.
- Per-track album_id and artist_id are assigned sequentially at write time using the same
  first-seen grouping logic as `serialize()`.
- `skip_when_shuffling` is inverted in rths records (1 = skip, opposite of the iTunesDB
  bit sense), matching the C comment "This field has the exact opposite value as in the
  iTunesDB".  The 2G format does NOT invert the field.
- Playlist track indices in lphs reference 0-based positions in the MPL-ordered track
  list, mirroring C's `while (id != ctr->dbid) tracknum++` loop.  Tracks are identified
  by `dbid` when non-zero, falling back to `id` for tracks without a unique dbid.
- Non-standard (audiobook + podcast) track counts in bdhs and lphs match the
  `ITDB_MEDIATYPE_AUDIOBOOK | ITDB_MEDIATYPE_PODCAST` check in the C code.
- Only `self.playlists` (not `mhsd5_playlists`) appear in the iTunesSD, matching
  libgpod's public playlist list.
- Dangling playlist `track_ids` are silently skipped in lphs; the written member count
  reflects only resolved indices (C cannot have dangling pointers but the parity is
  equivalent for clean databases).
- `write_itunessd_file` uses a `.tmp` sibling rename for atomic replacement, matching
  `write_file`'s strategy.
- `write_shuffle_to_mountpoint` mirrors `itdb_shuffle_write()`: writes `iTunesSD` then
  calls `rename_post_write_files`, but omits `itdb_fsync()` (out of scope).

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

## Slice 24: iTunesDB Write Path (ItunesDb::serialize)

Implemented `ItunesDb::serialize(&self) -> crate::Result<Vec<u8>>` in `src/itunesdb.rs`,
mirroring `itdb_write_file_internal` from `gtkpod-libgpod/src/itdb_itunesdb.c`.

**New struct fields:**

- `Track`: `type1: u8` (VBR flag, mhit +0x1C), `type2: u8` (format flag, mhit +0x1D),
  `sample_rate_low: u16` (low 16 bits of packed sample-rate field).
- `ItunesDb`: `id_0x24: u64` (unknown ID at mhbd +0x24, written into mhbd header and
  each mhit at +0x124).

**New private helpers:**

- `unix_to_mac(t: i64) -> u32`: inverse of `mac_to_unix`, adds `MAC_EPOCH_DIFF`.
- `Writer` struct: byte-level append-only buffer with seek-back fill via
  `fill_u32_le_at`.
- `write_string_mhod`: emits a UTF-16 LE string MHOD (types 1–31), 40-byte header
  plus UTF-16 payload.
- `write_mhod100`: emits a playlist-position MHOD (type 100), 32 bytes total.
- `write_playlist_mhsd`: emits mhsd + mhlp + (mhyp + mhip records) for one playlist
  section.

**Serialize output order (mhsd count = 8; 9 with genius_cuid):**

1. mhbd header (244 bytes)
2. mhsd type 1 → mhlt → mhit records (one per track, 584-byte fixed header + string MHODs)
3. mhsd type 3 → mhlp → ALL playlists (preferred by parser over type 2)
4. mhsd type 2 → empty mhlp (format compat stub)
5. mhsd type 5 → mhsd5_playlists
6. mhsd type 4 → mhla → one mhia per unique album_id
7. mhsd type 8 → mhli → one mhii per unique artist_id
8. mhsd type 6 → empty stub (total = hdr_size = 40)
9. mhsd type 10 → empty stub
10. (optional) mhsd type 9 → genius CUID bytes

**Parity decisions:**

- All playlists are written to mhsd type 3. The Rust parser prefers type 3 over type 2,
  so type 2 is written as an empty stub for format compatibility. Real iTunesDB files
  use one or the other; we always provide type 3 for reliable round-trip.
- mhlt and mhlp headers are exactly 92 bytes (`magic + hdr_size + count + 80 zeros`);
  there is no total_size field in these section-list headers, unlike mhsd/mhit/mhyp.
- Track IDs are reassigned sequentially (1-based) at write time without mutating `self`.
- Album/artist/composer grouping IDs are computed at write time from unique key groups.
- Mac timestamps use `unix_to_mac`: identity inverse of the read-path `mac_to_unix`.
- `checked` bit is inverted on write: `0` = checked, `1` = unchecked.
- mhit fixed header is exactly 0x248 (584) bytes, followed by per-track string MHODs.
- Hash72/hashAB checksums and zlib compression are NOT written (zeros in header).
- The `0x808080808080LL` magic at mhit +0x134 is written as LE u64 `0x0000_8080_8080_8080`.
- Five new round-trip tests added: `round_trip_empty_db`, `round_trip_with_tracks`,
  `round_trip_track_ids_reassigned`, `round_trip_checked_bit_inverted`,
  `serialize_mhbd_magic`.

## Slice 25: Smart Playlist and mhsd5 Write Parity

Extended playlist serialization in `src/itunesdb.rs` to preserve smart playlist
metadata on write.

**Parity decisions:**

- Smart playlists now emit MHOD type 50 (`SplPref`) and type 51 (`SplRules`)
  when those fields are present, matching libgpod's `write_playlist` path.
- The embedded `SLst` block for smart rules is written big-endian, including
  per-rule fields and values, matching `mk_mhod`.
- Date rules with absolute-date action types convert Unix timestamps back to
  Mac epoch values before writing; parsing converts them back to Unix.
- Rule validation is applied on a cloned rule before writing so Rust callers do
  not see mutation from serialization.
- `LimitSort` values preserve the high-bit "opposite" flag via the same split
  byte fields as libgpod.
- `mhsd` type-5 playlists now use the 108-byte `mhyp` header, preserve
  `mhsd5_type`, and write zero `mhip` entries, matching libgpod's private
  playlist section behavior.
- Added round-trip tests for smart playlist pref/rule preservation and mhsd5
  playlist subtype preservation.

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
- `read_prefs_timezone` returns `None` when preferences cannot be used.
  PhotoDB pending-photo timestamps then use the host timezone: the current
  local offset on Unix and the CRT standard-time offset on Windows, matching
  the respective libgpod branches. Other callers must apply their own fallback.

## iTunesDB Parity Decisions

- The read path ports `mhbd` → `mhsd` (types 1, 2, 3) → `mhlt`/`mhlp` →
  `mhit`/`mhyp`/`mhip` from `itdb_itunesdb.c`.
- Normal smart playlists and private `mhsd` type-5 playlists are parsed into
  typed `SplPref`/`SplRules` fields.
- Genius data (mhsd type 9) is parsed as a raw CUID string.
- Hash72/hashAB extraction remains out of scope. `ItunesDb::parse` auto-detects
  and inflates compressed `iTunesCDB` input, but serialization still writes an
  uncompressed database.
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
- `recent_playcount` and `recent_skipcount` are populated by the Play Counts
  merge helpers, not by the iTunesDB parser itself.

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
- A standalone `Chapter::default()` starts at zero with no title, matching
  `itdb_chapter_new`. `ChapterData::unlink_chapter` moves the selected chapter
  out by index. The C wrapper returns an owned handle that survives collection
  destruction. Free each detached or duplicated handle with `rpodlib_chapter_free`.
- Chapter data MHOD (type 17) is parsed from the iTunesDB binary and wired
  into `Track::chapterdata`.  The QuickTime atom hierarchy (`sean` → `chap` →
  `name`) is walked; chapter title strings are decoded as big-endian UTF-16,
  matching `fixup_big_utf16` in the C code.  The `unk024`/`unk028`/`unk032`
  fields in the MHOD payload are not exposed in the public API.

## Slice 41: Smart Playlist FFI, playlist randomize, chapterdata duplicate

Added the remaining C ABI surface for smart playlists, playlist shuffling, and
chapter data duplication.

**New FFI functions (24 total):**

- `rpodlib_itunesdb_spl_update(db, playlist_id) -> *mut RpodlibTrackList`
  Evaluates a smart playlist's rules against all tracks in the database and
  returns an owned `RpodlibTrackList` (free with `rpodlib_track_list_free`).
- `rpodlib_itunesdb_playlist_randomize(db, playlist_id) -> int`
  Shuffles the playlist's `track_ids` in-place using Fisher-Yates.
- `rpodlib_chapterdata_duplicate(cd) -> *mut RpodlibChapterData`
  Deep-copies a `ChapterData`; mirrors `itdb_chapterdata_duplicate`.
- `rpodlib_playlist_is_spl`, `rpodlib_playlist_spl_live_update`,
  `rpodlib_playlist_spl_check_rules`, `rpodlib_playlist_spl_check_limits`,
  `rpodlib_playlist_spl_limit_type`, `rpodlib_playlist_spl_limit_sort`,
  `rpodlib_playlist_spl_limit_value`, `rpodlib_playlist_spl_match_checked_only`,
  `rpodlib_playlist_spl_match_operator`: read-only SPL preference accessors.
- `rpodlib_playlist_spl_rule_count`, `rpodlib_playlist_spl_rule_field`,
  `rpodlib_playlist_spl_rule_action`, `rpodlib_playlist_spl_rule_field_type`,
  `rpodlib_playlist_spl_rule_action_type`, `rpodlib_playlist_spl_rule_fromvalue`,
  `rpodlib_playlist_spl_rule_tovalue`, `rpodlib_playlist_spl_rule_fromdate`,
  `rpodlib_playlist_spl_rule_todate`, `rpodlib_playlist_spl_rule_fromunits`,
  `rpodlib_playlist_spl_rule_tounits`, `rpodlib_playlist_spl_rule_string`:
  per-rule read accessors; string returned by `_rule_string` must be freed with
  `rpodlib_string_free`.

**New header constants:**
`RPODLIB_SPLFT_*` (field types, matching `ItdbSPLFieldType`),
`RPODLIB_SPLAT_*` (action types, matching `ItdbSPLActionType`),
`RPODLIB_SPLMATCH_AND/OR`, `RPODLIB_LIMITTYPE_*`.

**Parity decisions:**

- `rpodlib_itunesdb_spl_update` is read-only (does not mutate `track_ids`),
  matching the Rust `ItunesDb::spl_update` semantics. C callers that need the
  computed list can consume it as a `RpodlibTrackList` using the existing
  `rpodlib_track_list_*` accessors.
- `rpodlib_itunesdb_spl_update_all` and `rpodlib_itunesdb_spl_update_live` are
  omitted from the C ABI; C callers can iterate playlists and call
  `rpodlib_itunesdb_spl_update` per playlist for equivalent behavior.
- `RPODLIB_SPLFT_*` and `RPODLIB_SPLAT_*` constants match the `ItdbSPLFieldType`
  and `ItdbSPLActionType` enum values from `itdb.h` (1-based, not 0-based).
- `rpodlib_playlist_spl_limit_sort` returns the raw `LimitSort::as_u32()` value
  (including the 0x80000000 high bit for "opposite" variants), matching
  libgpod's `limitsort_opposite` encoding in `itdb.h`.
- `rpodlib_playlist_spl_limit_type` returns -1 on absent SPL prefs (since 0 is
  not a valid limit type code). All boolean SPL pref accessors return 0 on
  absent prefs (safe no-op default).
- Numeric rule accessors (`_fromvalue`, `_tovalue`, etc.) return 0 for
  String-type rules and for NULL/absent inputs. C callers should check
  `rpodlib_playlist_spl_rule_field_type` or
  `rpodlib_playlist_spl_rule_action_type` first.
- `rpodlib_chapterdata_duplicate` reuses Rust's `#[derive(Clone)]` on
  `ChapterData`; the deep-copy is semantically identical to
  `itdb_chapterdata_duplicate`'s `g_list_prepend`-based chapter cloning.
- `LimitType::as_u8()` and `LimitSort::as_u32()` and `SplMatch::as_u32()` are
  promoted to `pub(crate)` to enable FFI use without exposing raw wire formats
  beyond the crate boundary.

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
- `merge_playcounts_from_dir` mirrors the file-discovery wrapper around those
  parsers: lookup uses libgpod's case-repair behavior, the first present file
  wins, and a too-small higher-priority file is treated as empty without
  falling through to lower-priority files.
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
- Mountpoint iTunesStats imports use the device shadow database version to select
  the old or new layout; standalone imports try a complete new-format parse first.

## On-The-Go Playlist Parity Decisions

- `ItunesDb::add_otg_playlist` ports `process_OTG_file()` for already-loaded
  `OTGPlaylistInfo*` bytes. Mountpoint parsing discovers the base file and
  consecutive `_1`, `_2`, ... files, stopping at the first missing file or
  error. Numbering advances for empty files, and case repair is used.
- `ItunesDbImport::otg` reports successful file and playlist counts and the
  failing path and error, if any. The C `..._with_import_status` entry point
  reports both play-count and OTG outcomes. As with the existing byte parser,
  a malformed OTG file adds no partial playlist; earlier valid files remain.
  This differs from libgpod, which can retain a partial failing playlist.
- The parser accepts normal `mhpo` and reversed-endian `ophm` headers, matching
  libgpod's retry with `fcontents_set_reversed(TRUE)`.
- Header lengths below `0x14` and entry lengths below `0x04` are rejected; longer
  headers and entries are accepted with extra bytes ignored.
- OTG entries are zero-based indexes into `ItunesDb::tracks`, matching
  `g_list_nth_data(fimp->itdb->tracks, num)`. Dangling indexes are rejected.
- Empty OTG files add no playlist. Non-empty files append a normal manual-sort
  playlist named by the caller, or `"OTG Playlist"` when no name is supplied.

## Database Constructor Parity Decisions

- `ItunesDb::new()` mirrors `itdb_new()`: sets `version=0x13`, generates random
  `id` and `pid` using XorShift64 seeded from the system nanosecond clock.
- `id` and `pid` are guaranteed to differ within one `new()` call by seeding
  the second call's exclusion set with the already-generated `id`, matching the
  spirit of libgpod's two independent `g_random_int()` pairs.
- The three `priv` fields that libgpod's write path reads — `platform` (mhbd
  offset `0x20`), `lang` (`0x46`), `pid` (`0x48`) — are now parsed from the
  binary and stored on `ItunesDb`.  Fields absent from a short header default
  to `platform=1`, `lang=0x656e`, `pid=0`.
- `genius_cuid` is parsed from `mhsd` type 9 as a UTF-8 string of length
  `mhsd_total − mhsd_hdr_len`.  Non-UTF-8 payloads are silently discarded,
  matching libgpod's `g_utf8_validate` guard before handing strings to callers.
- `Track::duplicate()` is a thin alias for `.clone()`.  Rust's `#[derive(Clone)]`
  already deep-copies all `Option<String>` and `Option<ChapterData>` fields,
  so there is no semantic difference from `itdb_track_duplicate()` beyond the
  absence of a back-pointer (Rust tracks have no `itdb` field).
- `ItunesDb::unlink_track()` mirrors `itdb_track_unlink()`: removes from the
  tracks `Vec` but does not update any playlist's `track_ids`.  The `track->itdb
  = NULL` side-effect has no Rust equivalent since `Track` has no back-pointer.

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

23. ~~Database constructor, private mhbd fields, and track unlink~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `ItunesDb::new()` (mirrors `itdb_new()`: version `0x13`, random
    non-colliding `id` and `pid`, `lang=0x656e`, `platform=1`),
    `ItunesDb::Default` (all-zero base for test struct literals),
    `Track::duplicate()` (mirrors `itdb_track_duplicate()`, delegates to
    `.clone()` since `Track: Clone`), and `ItunesDb::unlink_track()` (mirrors
    `itdb_track_unlink()`: removes from `tracks` vec but leaves playlist
    `track_ids` entries intact, returning the unlinked `Track`).  Adds three
    previously-unread mhbd header fields — `platform` (offset `0x20`), `lang`
    (`0x46`), `pid` (`0x48`) — and parses `genius_cuid` from `mhsd` type 9.
    FFI adds `rpodlib_itunesdb_new` and `rpodlib_itunesdb_unlink_track`.
    Five unit tests cover default values, `id`/`pid` non-collision, deep
    clone fidelity, unlink semantics (dangling playlist IDs preserved), and
    parsed `platform`/`lang`/`pid` field values.

25. ~~Playlist type predicates, setters, and lifecycle FFI wrappers~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `Playlist::is_mpl()` and `Playlist::is_podcasts()` (mirrors
    `itdb_playlist_is_mpl()` / `itdb_playlist_is_podcasts()`; aliases for
    `is_master` / `is_podcast` fields), `Playlist::set_mpl()` (mirrors
    `itdb_playlist_set_mpl()`, sets `is_master = true`), and
    `Playlist::set_podcasts()` (mirrors `itdb_playlist_set_podcasts()`,
    sets `is_podcast = true`).  Adds `ItunesDb::playlist_by_id_mut`
    (crate-private helper for in-place mutation).  FFI adds
    `rpodlib_playlist_is_mpl` and `rpodlib_playlist_is_podcasts` (named
    aliases for the existing `is_master`/`is_podcast` predicates),
    `rpodlib_itunesdb_set_playlist_mpl` and
    `rpodlib_itunesdb_set_playlist_podcasts` (set flags via DB ID lookup),
    `rpodlib_itunesdb_remove_playlist` (mirrors both `itdb_playlist_remove`
    and `itdb_playlist_unlink` — Rust ownership transfer unifies the C
    free/no-free distinction), and `rpodlib_itunesdb_move_playlist` (mirrors
    `itdb_playlist_move`).  Five unit tests cover predicate reads, setter
    writes, mutable lookup, FFI null-safety, and remove/move round-trips.

26. ~~Database file write and post-write file cleanup~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `ItunesDb::write_file(path: &Path) -> Result<()>` (mirrors
    `itdb_write_file()` from `itdb_itunesdb.c`: serializes via
    `ItunesDb::serialize` and writes atomically via a `.tmp` sibling
    renamed into place) and `ItunesDb::rename_post_write_files(mountpoint:
    &Path) -> Result<()>` (mirrors `itdb_rename_files()`: locates the iTunes
    control directory, renames `"Play Counts"` → `"Play Counts.bak"`, and
    removes `"OTGPlaylistInfo"`, `"iTunesShuffle"`, and `"iTunesStats"` when
    present; absent files are silently skipped; the first I/O error is
    returned).  FFI adds `rpodlib_itunesdb_write_file(db, path) -> int` and
    `rpodlib_rename_post_write_files(mountpoint) -> int`, both returning `1`
    on success and `0` on NULL input or failure.  Five unit tests cover:
    `write_file` content round-trip, `mhbd` magic in the written file, Play
    Counts rename, OTGPlaylistInfo/iTunesShuffle/iTunesStats removal, and
    no-op success when no ancillary files are present.

27. ~~Device checksum type selection~~ — **done**
    (`src/device.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `ChecksumType`, `IpodGeneration::checksum_type_without_sysinfo`,
    and `DeviceCapabilities::checksum_type`, matching libgpod's
    `itdb_device_get_checksum_type` precedence rules. FFI exposes
    `rpodlib_generation_checksum_type` and `rpodlib_device_caps_checksum_type`
    with libgpod-compatible integer values (`-1` unknown, `0` none, `1`
    hash58, `2` hash72, `3` hashAB). Four tests cover generation fallback,
    `DBVersion` precedence, unknown generations, and NULL-sysinfo parity.

28. ~~Copy destination selection and post-copy track finalization~~ — **done**
    (`src/itunesdb.rs`).
    Adds `ItunesDb::cp_get_dest_filename` (mirrors
    `itdb_cp_get_dest_filename`) and `Track::finalize_copy` (mirrors
    `itdb_cp_finalize`). Destination selection reuses an existing resolvable
    `ipod_path`, otherwise chooses an unused `libgpodNNNNNN.ext` filename below
    a random `Music/Fnn` directory and lowercases the source suffix. Finalization
    validates that the copied file exists below the mountpoint, then updates
    `transferred`, `size`, uppercase four-byte `filetype_marker`, and the
    colon-separated `ipod_path`. Four unit tests cover existing-path reuse,
    generated unused destinations, metadata updates, and rejection of files
    outside the mountpoint.

29. ~~C ABI wrappers for copy destination and post-copy finalization~~ — **done**
    (`src/ffi.rs`, `include/rpodlib.h`).
    Adds `rpodlib_itunesdb_cp_get_dest_filename`, returning an owned destination
    path for a borrowed optional track plus explicit mountpoint/source filename,
    and `rpodlib_itunesdb_track_finalize_copy`, which mutates an existing track
    by ID through the owning database after a copied file lands on the iPod.
    The ABI requires an explicit mountpoint because `rpodlib` does not yet model
    libgpod's mutable device mountpoint. Two FFI tests cover generated lowercase
    copy destinations, NULL-input handling, transfer-state updates, and
    colon-separated `ipod_path` finalization.

30. ~~C ABI wrapper for raw copy helper~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `cp_file` and `rpodlib_cp`, mirroring `itdb_cp`: bytes are streamed
    from source to destination, the destination is created or truncated, and the
    destination path is removed on copy failure. Tests cover successful byte
    copying, destination cleanup after failure, and ABI NULL-input handling.

31. ~~Play Counts file discovery wrapper~~ — **done** (`src/playcounts.rs`,
    `src/lib.rs`).
    Adds `PlayCountsSource` and `merge_playcounts_from_dir`, mirroring
    `playcounts_init()` over an already-resolved iTunes directory. The helper
    searches `"Play Counts"`, `"iTunesStats"`, and `"PlayCounts.plist"` with
    case-repair path lookup, merges the first usable source into a mutable
    track slice, returns which source was used, and preserves libgpod's
    no-fallback behavior when a higher-priority file exists but is too small.
    Three tests cover source priority with case repair, tiny-file fallback
    blocking, and plist merging by `dbid`.

33. ~~Public time-conversion helpers~~ — **done** (`src/itunesdb.rs`, `src/ffi.rs`,
    `include/rpodlib.h`).
    Adds `time_get_mac_time() -> i64` (returns `SystemTime::now()` as Unix seconds),
    `time_mac_to_host(t) -> i64` (identity no-op), and `time_host_to_mac(t) -> i64`
    (identity no-op), mirroring the deprecated `itdb_time_*` family in
    `itdb_itunesdb.c`.  Since libgpod 0.6 the "mac time" and "host time"
    representations are both plain Unix timestamps, so the conversion functions are
    no-ops kept only for API surface completeness.  FFI exposes
    `rpodlib_time_get_mac_time`, `rpodlib_time_mac_to_host`, and
    `rpodlib_time_host_to_mac`.  Three unit tests cover return-value sign, identity
    round-trip for positive/negative/zero inputs.

34. ~~ItunesDb Clone, duplicate, mountpoint, and musicdirs_number~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `Clone` to `ItunesDb` (all constituent types were already `Clone`);
    `ItunesDb::duplicate() -> Self` delegates to `.clone()`, providing a real
    deep-copy where `itdb_duplicate()` in C is an unimplemented stub returning
    NULL.  Adds `pub mountpoint: Option<PathBuf>` to `ItunesDb`, with
    `set_mountpoint(mp: Option<PathBuf>)` and `get_mountpoint() -> Option<&Path>`
    mirroring `itdb_set_mountpoint`/`itdb_get_mountpoint`.  Adds
    `musicdirs_number(&self) -> usize` mirroring `itdb_musicdirs_number()`:
    delegates to `musicdirs_number_by_mountpoint`; unlike the C cache it
    re-scans on each call so the struct stays freely `Clone`-able without
    interior mutability.  FFI adds `rpodlib_itunesdb_set_mountpoint`,
    `rpodlib_itunesdb_get_mountpoint`, `rpodlib_itunesdb_musicdirs_number`, and
    `rpodlib_itunesdb_duplicate`.  Eight unit tests cover set/get round-trip,
    NULL-clear semantics, zero count when no mountpoint is set, independent
    clone mutation, and NULL-input guards.

32. ~~C ABI wrapper for Play Counts merge discovery~~ — **done**
    (`src/ffi.rs`, `include/rpodlib.h`).
    Adds `rpodlib_itunesdb_merge_playcounts_from_dir`, which applies the
    already-ported `playcounts_init()` priority chain to an existing
    `RpodlibItunesDb` handle and returns a small source code:
    `0` no source/empty winner, `1` `"Play Counts"`, `2` `"iTunesStats"`,
    `3` `"PlayCounts.plist"`, and `-1` for NULL, parse, or I/O errors.
    Adds `rpodlib_track_recent_play_count` and
    `rpodlib_track_recent_skip_count` so C callers can observe the per-sync
    deltas in addition to cumulative `play_count`. One FFI unit test covers
    source reporting, track mutation, recent counters, and NULL-input guards.

35. ~~Mountpoint-based parse and write~~ — **done** (`src/itunesdb.rs`).
    Adds `ItunesDb::parse_from_mountpoint(mountpoint: &Path) -> Result<Self>`
    (mirrors `itdb_parse()`: searches for `iTunesCDB` first then `iTunesDB`
    via `get_itunesdb_path`, parses the found file, and sets
    `self.mountpoint`) and `ItunesDb::write_to_mountpoint(&self) -> Result<()>`
    (mirrors `itdb_write()` sans artwork/`libimobiledevice`: resolves the
    iTunes directory, writes `iTunesDB` atomically via `write_file`, then
    calls `rename_post_write_files`).  Four unit tests cover successful
    round-trip from mountpoint, missing-DB error, post-write rename, and
    missing-mountpoint error.

36. ~~`cp_track_to_ipod` convenience wrapper~~ — **done** (`src/itunesdb.rs`).
    Adds `ItunesDb::cp_track_to_ipod(track_id: u32, filename: &Path) -> Result<()>`,
    mirroring `itdb_cp_track_to_ipod()`: early-returns when the track is
    already transferred, otherwise calls `cp_get_dest_filename` + `cp_file`
    + `Track::finalize_copy` in sequence.  Requires `self.mountpoint`.
    Three unit tests cover successful copy with metadata update, no-op when
    already transferred, and error when mountpoint is absent.

37. ~~ChapterData MHOD serialization~~ — **done** (`src/itunesdb.rs`).
    Ports `itdb_chapterdata_build_chapter_blob_internal` from `itdb_itunesdb.c`:
    adds `write_mhod_chapterdata` which emits an MHOD type-17 entry containing
    the big-endian QuickTime `sean` atom (`chap` children + `hedr` sentinel).
    The serialize path now includes chapter data in the per-track MHOD list
    when `Track::chapterdata` is non-empty, completing write-path parity for
    audiobook and enhanced-podcast tracks.  Also adds `Writer::put_u16_be`
    and `Writer::fill_u32_be_at` to support big-endian backfill.  Two unit
    tests cover round-trip fidelity (startpos, title) and Unicode chapter
    titles (CJK).

38. ~~iPod Shuffle (iTunesSD) write path~~ — **done** (`src/itunesdb.rs`,
    `src/ffi.rs`, `include/rpodlib.h`).
    Ports `itdb_shuffle_write_file()` and `itdb_shuffle_write()` from
    `itdb_itunesdb.c`.  Adds `ItunesDb::serialize_itunessd(is_2g_shuffle: bool)`,
    `ItunesDb::write_itunessd_file`, and `ItunesDb::write_shuffle_to_mountpoint`.
    Also adds `Writer::put_u24_be` and `pub const MEDIA_TYPE_PODCAST`.
    FFI exports `rpodlib_itunesdb_write_itunessd_file` and
    `rpodlib_itunesdb_write_shuffle_to_mountpoint`.
    Eight unit tests cover: bdhs magic and size, track count, hths offset,
    rths magic and path conversion, skip_when_shuffling inversion, 2G track
    count header, and file-write output.

39. ~~Track constructor and owned-track FFI~~ — **done** (`src/itunesdb.rs`,
    `src/ffi.rs`, `include/rpodlib.h`).
    Adds `Track::new()` (mirrors `itdb_track_new()`), `RpodlibOwnedTrack`
    opaque handle type, `rpodlib_track_new` / `rpodlib_track_free`,
    field setters for all commonly used track fields
    (`rpodlib_owned_track_set_{title,artist,album,album_artist,composer,genre,
    filetype,comment,ipod_path,duration_ms,track_number,track_count,
    disc_number,disc_count,year,bitrate,sample_rate,size,play_count,rating,
    bpm,media_type,volume,time_added,time_modified,dbid,visible,compilation,
    checked}`), `rpodlib_itunesdb_add_track` (mirrors `itdb_track_add()`),
    and `rpodlib_itunesdb_playlist_add_track` (mirrors
    `itdb_playlist_add_track()`).  Six FFI unit tests cover: owned-track
    lifecycle, NULL-safety, all common setters + add_track round-trip, field
    verification via borrowed getters, and playlist membership after
    add_track.

40. ~~ChapterData FFI, playlist track count, and track removal~~ — **done**
    (`src/itunesdb.rs`, `src/ffi.rs`, `include/rpodlib.h`).
    Adds `Playlist::tracks_number()` method (mirrors
    `itdb_playlist_tracks_number()`). Adds `RpodlibChapterData` opaque handle
    type with full C ABI coverage of `itdb_chapterdata.c`:
    `rpodlib_chapterdata_new/free`, `rpodlib_chapterdata_chapter_count`,
    `rpodlib_chapterdata_chapter_startpos`, `rpodlib_chapterdata_chapter_title`,
    `rpodlib_chapterdata_add_chapter` (mirrors `itdb_chapterdata_add_chapter`),
    `rpodlib_chapterdata_remove_chapter` (mirrors
    `itdb_chapterdata_remove_chapter`, by index), `rpodlib_chapterdata_remove_all`
    (mirrors `itdb_chapterdata_remove_chapters`), `rpodlib_track_chapterdata`
    (borrowed read from a parsed track), and `rpodlib_owned_track_set_chapterdata`
    (ownership-transfer setter on pre-add tracks).  Also adds
    `rpodlib_playlist_tracks_number` and `rpodlib_itunesdb_remove_track` (mirrors
    `itdb_track_remove()`; removes and drops the track, distinct from
    `rpodlib_itunesdb_unlink_track` which returns it).  Nine FFI unit tests
    cover: lifecycle/free, NULL guards, add/read/remove chapter round-trip,
    remove_all, set_chapterdata ownership transfer + DB read-back, null-clear,
    absent chapter data returns NULL, playlist_tracks_number, and
    remove_track success + double-remove + NULL guard.

41. ~~Owned-playlist lifecycle, SPL rule write path, and track duplicate FFI~~ — **done** (`src/ffi.rs`, `include/rpodlib.h`).
    Adds `RpodlibOwnedPlaylist` opaque type and the following 12 new FFI
    functions: `rpodlib_playlist_new` / `rpodlib_playlist_free` (mirrors
    `itdb_playlist_new` / `itdb_playlist_free`),
    `rpodlib_itunesdb_playlist_add` (mirrors `itdb_playlist_add`; returns
    assigned playlist ID), `rpodlib_playlist_duplicate` (mirrors
    `itdb_playlist_duplicate`; returns owned handle with ID reset to 0),
    `rpodlib_itunesdb_playlist_exists` (mirrors `itdb_playlist_exists`),
    `rpodlib_itunesdb_playlist_remove_track` (mirrors
    `itdb_playlist_remove_track`), `rpodlib_itunesdb_playlist_unlink` (mirrors
    `itdb_playlist_unlink`; returns owned handle instead of freeing),
    `rpodlib_itunesdb_playlist_spl_add_rule` (mirrors `itdb_splr_add_new`;
    returns inserted rule index), `rpodlib_itunesdb_playlist_spl_remove_rule`
    (mirrors `itdb_splr_remove`), `rpodlib_itunesdb_playlist_spl_copy_rules`
    (mirrors `itdb_spl_copy_rules`),
    `rpodlib_itunesdb_playlist_spl_validate_rule` (mirrors
    `itdb_splr_validate`), and `rpodlib_track_duplicate` (mirrors
    `itdb_track_duplicate`; returns owned `RpodlibOwnedTrack`).  Eleven FFI
    unit tests in `tests_playlist_ffi` cover: playlist new/free lifecycle,
    null-title guard, new+add returns non-zero ID + exists check, null guards
    for add, duplicate deep-clones and resets ID, remove-track success +
    idempotency + null guard, unlink returns owned handle + re-add works,
    SPL add/remove rule with count verification + non-smart guard,
    SPL copy rules between smart playlists + non-smart guards,
    SPL validate-rule success + out-of-range + null guard, and
    track-duplicate title round-trip + unknown-ID + null-DB guards.

42. ~~Track field getter symmetry, playlist_contains_track, SPL rule field
    setters~~ — **done** (`src/ffi.rs`, `include/rpodlib.h`).
    Completes the FFI API surface by adding the three remaining gaps:

    *Track field getters* — 15 new `rpodlib_track_*` getters symmetric with
    the owned-track setters added in slice 39: `track_count`, `disc_number`,
    `disc_count`, `sample_rate`, `size`, `bpm`, `media_type`, `volume`,
    `time_modified`, `dbid`, `compilation`, `visible`, `checked`, `filetype`,
    `comment`.  All return a safe sentinel (0 / NULL) on NULL input.

    *`rpodlib_itunesdb_playlist_contains_track`* — mirrors
    `itdb_playlist_contains_track()`: returns 1 if the given playlist contains
    the given track ID, 0 otherwise; 0 on NULL db or missing playlist.

    *SPL rule field setters* — 9 new `rpodlib_itunesdb_playlist_spl_rule_set_*`
    functions: `set_field`, `set_action`, `set_string`, `set_fromvalue`,
    `set_tovalue`, `set_fromdate`, `set_todate`, `set_fromunits`, `set_tounits`.
    Numeric setters (`set_fromvalue` … `set_tounits`) switch a String-typed rule
    to Numeric type on first call (all other numeric fields default to 0) and
    mutate the specific sub-field on subsequent calls, preserving the rest.
    `set_string` switches a Numeric-typed rule back to String type.  Together
    these let C callers build complete SPL rules programmatically after
    `rpodlib_itunesdb_playlist_spl_add_rule` without needing a round-trip parse.

    Five FFI unit tests cover: track getter round-trip for all 15 fields plus
    NULL-guard for each; playlist_contains_track membership / not-a-member /
    missing-playlist / NULL-db; SPL set_field + set_action success, out-of-range,
    non-smart, and NULL-db guards; SPL set_string round-trip and NULL→empty-string;
    SPL numeric setter chain (fromvalue→Numeric conversion, tovalue preserves
    fromvalue, fromdate, todate, fromunits, tounits, out-of-range guard).

    **Parity decisions:**
    - Numeric setters convert `String("")` to `Numeric{…}` on first use, matching
      the C struct layout where both string and numeric fields coexist in every
      `Itdb_SPLRule`; this is the only way to build numeric rules from scratch.
    - `set_string` unconditionally replaces the value with `String(…)` regardless
      of previous type, matching `itdb_splr_add_new` which always starts with a
      string value and C callers who set the string field directly.
    - NULL `value` in `set_string` maps to empty string `""`, matching libgpod's
      implicit default for new rules.

43. ~~SysInfo property accessor FFI~~ — **done** (`src/ffi.rs`, `include/rpodlib.h`).
    Adds 6 new `rpodlib_sysinfo_*` property getter functions, completing the
    `RpodlibSysInfo` handle API to mirror every `itdb_sysinfo_properties_get_*`
    function declared in `itdb_sysinfo_extended_parser.h`:

    - `rpodlib_sysinfo_serial_number` — mirrors `itdb_sysinfo_properties_get_serial_number`; returns owned string, free with `rpodlib_string_free`
    - `rpodlib_sysinfo_firewire_id` — mirrors `itdb_sysinfo_properties_get_firewire_id`; also set on USB iPods, needed for Classic/Nano Video DB checksums; returns owned string
    - `rpodlib_sysinfo_firmware_version` — mirrors `itdb_sysinfo_properties_get_firmware_version` (`VisibleBuildID`); returns owned string
    - `rpodlib_sysinfo_family_id` — mirrors `itdb_sysinfo_properties_get_family_id`; returns `int32_t`, 0 on NULL
    - `rpodlib_sysinfo_db_version` — mirrors `itdb_sysinfo_properties_get_db_version`; returns `int32_t`, 0 on NULL
    - `rpodlib_sysinfo_shadow_db_version` — mirrors `itdb_sysinfo_properties_get_shadow_db_version`; direct field read with no generation fallback, unlike `rpodlib_device_caps_shadow_db_version`; returns `int32_t`, 0 on NULL

    13 FFI unit tests cover: each string getter's round-trip and NULL-guard;
    each integer getter's round-trip and NULL-guard; and a compound test that
    verifies absent optional string fields return NULL while present integer
    fields return their parsed value.

    **Parity decisions:**
    - String getters return a heap-allocated copy (via `CString::into_raw`) that
      callers must free with `rpodlib_string_free`, matching the pattern of all
      other string-returning `rpodlib_*` functions; the C originals return a
      `const char *` borrowed from the struct which is not safe to model over FFI.
    - `rpodlib_sysinfo_shadow_db_version` is a direct read of
      `SysInfoProperties::shadowdb_version` with no generation fallback.
      `rpodlib_device_caps_shadow_db_version(generation, sysinfo)` still exists
      for callers that need the libgpod-compatible combined answer.
    - All 6 functions follow the null-input convention used throughout `ffi.rs`:
      NULL → NULL (string functions) or 0 (integer functions), matching
      `g_return_val_if_fail (props != NULL, NULL/FALSE)` in the C originals.

44. ~~Image/hash scope expansion: mhni image items and hash58 primitives~~
    — **done** (`src/image.rs`, `src/hash.rs`, `src/lib.rs`, `src/error.rs`).
    Expands the migration scope to include bounded image and hash work without
    taking on full ArtworkDB/PhotoDB writing yet.

    *Image slice* — adds `ByteOrder`, `IpodImageItem`,
    `thumb_format_byte_order`, `thumb_format_is_rotated`,
    `image_format_from_id`, and `ipod_image_from_mhni`.  This ports
    `itdb_thumb_get_byteorder`, the cover-art-first/photo-second lookup from
    `db-image-parser.c`, and the field extraction done by
    `ipod_image_new_from_mhni`.

    *Hash slice* — adds `hex_uuid_from_str`, `hash58_checksum`,
    `write_hash58`, `hash72_itunesdb_sha1`, and `hash_ab_itunesdb_sha1`.
    `write_hash58` mirrors `itdb_hash58_write_hash`: validates `mhbd`, parses
    the FireWire GUID with optional `0x` prefix, zeroes the same header fields
    for the HMAC input, writes hashing scheme `1`, stores the 20-byte digest at
    `mhbd+0x58`, and restores `db_id` plus `unk_0x32`.

    Unit tests cover thumbnail byte order, rotated format detection, `mhni`
    parse/unknown/truncated cases, SHA-1 baseline behavior, FireWire GUID
    parsing failures, hash58 header mutation/restoration, and non-mutating
    hash72/hashAB SHA-1 normalization.

    **Parity decisions:**
    - `ipod_image_from_mhni` returns `Ok(None)` for unknown image format IDs,
      matching libgpod's warning-plus-NULL behavior.
    - Format ID lookup intentionally searches cover-art formats before photo
      formats and does not include chapter-image formats, matching
      `image_format_from_id`.
    - `mhni.format_id` is narrowed through `i16`, preserving libgpod's
      `gint32` to `gint16` assignment before lookup.
    - Hash58 is fully implemented without new dependencies.  Hash72/hashAB
      currently expose only the shared SHA-1 normalization; hash72 still needs
      AES/HashInfo signature generation and hashAB still depends on the
      libgpod blob-backed `calcHashAB` behavior.

45. ~~C ABI wrappers for image/hash helpers~~ — **done** (`src/ffi.rs`,
    `include/rpodlib.h`).
    Exposes the bounded image/hash slice through the C API without expanding
    scope into full ArtworkDB/PhotoDB parsing or hash72/hashAB signing.

    **New FFI functions:**
    - `rpodlib_thumb_format_byte_order` and
      `rpodlib_thumb_format_is_rotated` expose the `ItdbThumbFormat` helper
      behavior using libgpod-compatible integer values.
    - `rpodlib_ipod_image_from_mhni` parses one `mhni` record into a plain
      `RpodlibIpodImageItem` output struct. It returns `1` on success, `0`
      for valid records with unknown format IDs, and `-1` for invalid input or
      parse failure.
    - `rpodlib_hash58_checksum`, `rpodlib_write_hash58`,
      `rpodlib_hash72_itunesdb_sha1`, and `rpodlib_hashab_itunesdb_sha1`
      expose 20-byte digest output buffers for C callers.

    **Parity decisions:**
    - `rpodlib_ipod_image_from_mhni` accepts optional `RpodlibSysInfo`; when
      present, SysInfoExtended format lists take precedence over generation
      fallbacks exactly like `DeviceCapabilities`.
    - The byte-order ABI uses GLib's integer constants (`1234` little-endian,
      `4321` big-endian) so C callers can pass existing libgpod-style values.
    - Hash helpers return `0` on invalid pointers, malformed GUIDs, short
      iTunesDB buffers, or non-`mhbd` input. `rpodlib_write_hash58` permits a
      NULL digest output pointer because its primary side effect is mutating
      the iTunesDB header.
    - FFI tests cover thumb-format helper values, `mhni` success/unknown/error
      returns, hash58 digest output, hash58 header mutation/restoration, and
      hash72/hashAB digest output/null guards.

46. ~~C ABI wrappers for mountpoint parse/write and track copy~~ — **done**
    (`src/ffi.rs`, `include/rpodlib.h`).
    Exposes the already-ported mountpoint workflows through the C API:

    - `rpodlib_itunesdb_parse_from_mountpoint` mirrors `itdb_parse()`:
      discovers `iTunesCDB` before `iTunesDB`, parses the database, and stores
      the mountpoint on the returned handle.
    - `rpodlib_itunesdb_write_to_mountpoint` mirrors `itdb_write()` for the
      migrated scope: writes an uncompressed `iTunesDB` under the stored
      mountpoint and performs post-write cleanup via
      `rename_post_write_files`.
    - `rpodlib_itunesdb_cp_track_to_ipod` mirrors `itdb_cp_track_to_ipod()`:
      no-ops for already-transferred tracks; otherwise chooses a libgpod-style
      destination, copies the host file, and finalizes transfer metadata on the
      target track.

    **Parity decisions:**
    - All three functions follow the existing FFI sentinel convention:
      pointer-returning parse returns `NULL` on invalid input/error; write/copy
      return `1` on success and `0` on NULL input, invalid UTF-8, missing
      mountpoint, unknown track, or I/O failure.
    - The write wrapper intentionally preserves the Rust method's scoped
      behavior: no ArtworkDB/PhotoDB write and no `libimobiledevice` sync
      calls, matching the out-of-scope list at the top of this document.
    - FFI tests cover mountpoint parse + stored mountpoint round-trip,
      mountpoint write + `Play Counts` rename, copy/finalize transfer fields,
      unknown-track failure, and NULL-input guards.

47. ~~Artwork metadata model~~ — **done** (`src/artwork.rs`, `src/ffi.rs`,
    `include/rpodlib.h`).
    Ports `itdb_artwork.c` metadata lifecycle and the `Itdb_Thumb` type
    hierarchy from `itdb_thumb.h` without pixel decode or ArtworkDB
    read/write.

    **New types:**
    - `Artwork` — mirrors `Itdb_Artwork`: `id`, `dbid`, `unk028`, `rating`,
      `unk036`, `creation_date`, `digitized_date`, `artwork_size`, plus
      `thumbnail: Option<Thumb>`.  `usertype`/`userdata` application-reserved
      fields and C padding fields are omitted.
    - `Thumb` — enum with `File { filename, rotation }`,
      `Memory { data, rotation }`, and `Ipod { items }` variants,
      mirroring `Itdb_Thumb_File`, `Itdb_Thumb_Memory`, and
      `Itdb_Thumb_Ipod`.  The `Itdb_Thumb_Pixbuf` variant (requires
      GdkPixbuf) is not ported.
    - `IpodThumbItem` — mirrors `Itdb_Thumb_Ipod_Item` with an added
      `filename` field (normally inherited from the parent `mhii` record
      rather than present in `mhni`).

    **New methods:**
    - `Artwork::new()` — zero-initialised; mirrors `itdb_artwork_new()`.
    - `Artwork::remove_thumbnails()` — sets `thumbnail = None`,
      `artwork_size = 0`, `id = 0`; mirrors
      `itdb_artwork_remove_thumbnails()`.
    - `Artwork: Clone` — deep-copies all fields including `Option<Thumb>`;
      equivalent to `itdb_artwork_duplicate()` (`memcpy` + `itdb_thumb_duplicate`).
    - `Artwork: Drop` — Rust ownership handles memory; no explicit `free`
      method needed internally.

    **New FFI functions (12 total):**
    `rpodlib_artwork_new`, `rpodlib_artwork_free`,
    `rpodlib_artwork_duplicate`, `rpodlib_artwork_remove_thumbnails`,
    `rpodlib_artwork_id`, `rpodlib_artwork_dbid`,
    `rpodlib_artwork_artwork_size`, `rpodlib_artwork_creation_date`,
    `rpodlib_artwork_digitized_date`, `rpodlib_artwork_rating`,
    `rpodlib_artwork_has_thumbnail`.

    **Parity decisions:**
    - `itdb_artwork_duplicate` does `memcpy` then `itdb_thumb_duplicate`.
      `Artwork::clone()` via `#[derive(Clone)]` produces an identical
      deep copy of all fields; the C `userdata` pointer is not cloned
      (no Rust equivalent).
    - `itdb_artwork_free` calls `itdb_artwork_remove_thumbnails` before
      freeing.  Rust `Drop` handles all cleanup automatically; the
      explicit `remove_thumbnails` step is only exposed as a public
      operation.
    - `IpodThumbItem::filename` is added beyond `Itdb_Thumb_Ipod_Item`
      because the on-disk item has no self-contained filename; the parent
      `mhii` record supplies it.  This makes the type self-contained for
      Rust callers.
    - Five unit tests in `src/artwork.rs` + four FFI tests in `src/ffi.rs`
      cover: zero-init, remove_thumbnails, noop remove, deep-copy for all
      three thumb variants, FFI lifecycle/null-guards, field getters,
      remove_thumbnails via FFI, and duplicate isolation.

## Native ithmb decoding

`src/image/ithmb.rs` ports the RGB unpackers and visible crop from
`itdb_artwork.c`. Pass a matching `ArtworkFormat` to `IpodThumbItem::image_item`
or use the resolved `IpodImageItem` from an MHNI record directly. Call
`decode_ithmb` on complete file bytes or `read_ithmb` on a seekable file.
Both apply the record offset and size, skip slot padding and return owned RGB
pixels. Positive padding moves the crop origin. Negative padding reduces
the visible extent. Both axes are clipped to the format canvas.

The decoder handles RGB565, RGB555, recursive RGB555, 32-bit RGB888, UYVY
and I420. As in libgpod, 90-degree variants return stored orientation and
UYVY uses the first luma in each pair for both red channels. RGB888 reads
the stored channels as-is, including any loss from the legacy writer.
The decoder rejects size mismatches, non-power-of-two recursive canvases,
invalid crops and out-of-bounds chroma instead of guessing missing bytes.

C callers pass the selected index, device generation, optional SysInfo and
whole file bytes to `rpodlib_thumb_ipod_decode_ithmb`. Release each successful
result with `rpodlib_rgb_free`. Raw decoding preserves native dimensions.

## Track thumbnail retrieval

`ItunesDb::track_thumbnail(track_id, width, height)` mirrors
`itdb_track_get_thumbnail` and returns owned RGB pixels. Missing tracks or
artwork yield `Ok(None)`. Invalid bounds, ambiguous matches and unreadable
records produce errors. `track_thumbnail_source` borrows pending artwork or
returns an independent copy of the matched ArtworkDB thumbnail.

Mountpoint parsing seeds a per-database index by artwork ID and persistent
track ID. Other databases populate it on first use. Concurrent readers
share the parsed records. Clones initially share an immutable snapshot
and invalidate independently. Each clone starts with an empty pixel cache.

Track previews share a per-database least-recently-used cache of up to
128 entries and 32 MiB of pixel buffers and retained source keys. Oversized
results bypass storage. Rust callers can use `track_thumbnail_shared` to
retain an immutable RGB snapshot via `Arc` without copying. Existing Rust
and C getters return independent owned buffers. Caller-held snapshots can
outlive eviction and do not count toward the cache budget after eviction.

Stored previews reuse decoded pixels by ithmb file identity, record offset,
size, format and crop. Resized results also use the planned output dimensions.
Different tracks referencing the same item can share both. Pending images
use file metadata or the exact encoded bytes and requested bounds so the
GdkPixbuf loader retains its source-specific scaling behavior. Read-only
thumbnail requests on one database can decode distinct sources and resize
distinct targets concurrently. Per-source/native and per-target flights
share successful overlapping work (even when the result bypasses the LRU);
failed or unwound decodes can be retried. Different stored preview sizes
share native decoding before scaling independently. The LRU mutex protects
bookkeeping, not file I/O or pixel transformations. Standalone `Thumb`
operations remain uncached. The budget limits retained entries, not active
work or caller-held results; callers choose their own concurrency level.
Concurrency tests hold independent decoders and scalers open to prove
overlap without relying on wall-clock speed. Identical requests share an
Arc, and clearing the cache during work does not block or retain its result
in the new generation. A local release smoke benchmark of eight distinct
320x320 records scaled to 768x768 (same cold database, three batches per
mode) measured median 61 ms serial and 11 ms with eight scoped threads.
This is a synthetic workload, not a general throughput guarantee.

Lookups check the resolved path, file size and modification time, plus
device, inode and change time on Unix or creation time where available
elsewhere. A missing file, failed reload or remount discards the old index.
Both artwork installation paths invalidate it, and a successful post-write
refresh adopts the freshly parsed index. An external same-size edit can
escape detection on filesystems with coarse timestamps. Call
`ItunesDb::clear_artwork_cache` or `rpodlib_itunesdb_clear_artwork_cache`
after such edits to ArtworkDB, ithmb or pending image files. This clears
the index and detaches the pixel-cache generation. In-flight pixel work
can finish against its old generation without repopulating the new cache.
Existing owned and shared results remain valid. Database mutation or handle
destruction must never race with reads; this is a Rust read-only concurrency
guarantee, not a new C ownership or synchronization API.

The Rust `ItunesDb` struct has a new runtime-only `artwork_cache` field.
Exhaustive struct literals must initialize it with `Default::default()`.
The C database handle remains opaque.

Pending sources take precedence. For mounted tracks, a sparse `mhii_link`
wins over `artwork_id`, then an owner lookup by persistent track ID applies
when neither link is set and the track advertises artwork. Broken explicit
links and removed artwork never fall back to the owner.

Stored artwork uses the native preview path below. Pending sources use the
trusted GdkPixbuf/GObject pair configured via `RPODLIB_GDK_PIXBUF_PATH` and
`RPODLIB_GOBJECT_PATH`. Files fit within positive bounds. The memory loader
requests both dimensions directly. Either 0 or -1 disables resizing.
Positive pending requests are limited to 16,777,216 pixels. The RGB output
omits alpha and does not apply write-time rotation.

C callers release `rpodlib_itunesdb_track_duplicate_thumb` results with
`rpodlib_thumb_free`. `rpodlib_itunesdb_track_get_thumbnail` returns 1 for
success, 0 for missing track or artwork, and -1 for errors. Only success
changes the output. Release it with `rpodlib_rgb_free`.

## Bounded parallel track thumbnail batches

`ItunesDb::track_thumbnails_shared(&requests, max_workers)` accepts
`TrackThumbnailRequest { track_id, width, height }` values and a nonzero
worker limit. It returns one `TrackThumbnailResult` per input in the same
order: `Ok(Some(Arc<OwnedThumbnailPixels>))`, `Ok(None)` for a missing
track or artwork, or the scalar getter's error. It preserves duplicate
requests and continues after ordinary per-request failures.

The libgpod reference `itdb_track_get_thumbnail` in `itdb_track.c`
only handles one track. This batch extension deliberately composes the
existing Rust scalar operation rather than changing the C selection, crop,
dimension or error semantics. It shares the database's native and resized
pixel caches, including normalized sizes and cross-track artwork references.

The synchronous call uses the caller and at most one fewer scoped worker
than the minimum of the requested limit, available CPUs and batch length.
Workers dynamically claim a single request index; indexed result slots
preserve input order even if completion order differs. Limit one runs
inline; empty batches return immediately. Worker creation failure reduces
parallelism rather than discarding requests. This is a per-call bound;
concurrent batches can collectively use more workers. The worker limit controls
active retrievals; the optional database-wide byte budget below also
constrains collecting batches and cache retention.

C callers use `rpodlib_itunesdb_track_get_thumbnails` with an array of
`RpodlibThumbnailRequest` and equally many writable
`RpodlibThumbnailResult` slots. A return value of 1 means every slot was
filled; each slot has status 1 (owned RGB), 0 (absent), or -1 (error).
Invalid dimensions retain the scalar C getter's validation precedence.
Absent and error slots contain zeroed RGB. Free each successful RGB with
`rpodlib_rgb_free` before reuse; duplicate successes own separate buffers.
Batch-level invalid arguments or unwind return -1 without modifying the
output. Empty arrays may be NULL when count is zero; the database must
still be valid and the worker limit positive. No database mutation or
destruction may race with the call.

Tests compare mixed batches with scalar retrieval, check shared RGB
identity, missing artwork and truncated records, verify the worker ceiling
and dynamic scheduling with blocked jobs, and check C output ownership and
argument guards. Local release smoke measurements on eight distinct 320x320
records resized to 768x768 (three cold batches per limit) gave median
62.6, 32.9, 19.2 and 12.0 ms at worker limits 1, 2, 4 and 8. This
synthetic benchmark does not establish a general throughput guarantee.

## Memory-budgeted incremental thumbnail batches

`ItunesDb::stream_track_thumbnails(&requests, max_workers, max_rgb_bytes,
visitor)` is a synchronous, callback-driven extension to
`itdb_track_get_thumbnail` in libgpod's `itdb_track.c`. Both limits are
nonzero. The visitor runs on the calling thread, receives the input index
and a borrowed `TrackThumbnailResult`, and returns
`ControlFlow::Continue(())` or `ControlFlow::Break(())`. Results arrive
in completion order and ordinary errors are delivered individually. The
return value is the number of callbacks, including the callback that
requested a stop. A single worker runs inline.

Scoped workers reserve logical RGB output bytes before retrieving pixels.
A stored preview uses the exact planned resized dimensions or the
decoder's validated native crop. Exact oversized requests fail without
decoding, even if a cached result exists. Encoded file or memory requests
reserve up to the positive requested dimensions (capped by the budget),
or the whole budget when native dimensions are unknown. GdkPixbuf's
actual RGB size is checked before allocating the Rust pixel copy, and
cached results are also checked. This preserves file aspect-fit semantics
rather than rejecting a request solely because its bounds exceed the
budget. The reservation travels with each completion until the visitor
returns; the rendezvous channel applies backpressure instead of building
a complete result vector. Concurrent requests for shared pixels are
charged conservatively as separate per-call reservations.

This is a per-call logical output budget, not a hard process RSS limit.
The optional database-wide budget below additionally accounts for the LRU
and native decode/resize intermediates. For the per-call limit, native intermediates,
encoded input keys, external decoder allocations, allocator overhead,
and snapshots or copies retained by callers are outside the budget.
Unknown-size encoded images reserve the entire budget conservatively
through delivery. Worker count additionally bounds active retrievals.

Stopping delivery cancels further scheduling, wakes blocked byte
reservations and channel sends, and joins workers before returning.
Already-running decodes may finish. Visitor unwind also releases waiting
workers; ordinary retrieval failures do not cancel the batch.

C callers use `rpodlib_itunesdb_stream_track_thumbnails` with the same
request array as the ordered batch getter plus the worker and byte
limits, a visitor and its context. Status 1 contains borrowed tightly
packed RGB valid only during the callback; status 0 or -1 has NULL pixels
and zero dimensions. Copy bytes to retain them; never free the borrowed
pointer. Callbacks return nonzero to continue or zero to stop and run on
the calling thread. The function returns 1 for full delivery, 0 for an
early stop, -1 for invalid arguments or unwind. Delivered callbacks
cannot be rolled back. The callback must not mutate or destroy the
database, modify requests, or unwind across the C boundary.

Tests hold reservations through delivery, verify backpressure and
completion-order results under blocked jobs, exercise cancellation and
unwind, compare cold and warm cache results under tight budgets, and
verify the C callback's thread, status and borrowing semantics. A local
release smoke benchmark streamed eight distinct 320x320 records resized
to 768x768 with up to eight workers. Median cold-batch times (three
runs each) were 61.7, 31.2, 16.0 and 10.2 ms with budgets of 1, 2, 4
and 8 output images (1.6875 MiB each). These are logical output budgets
and synthetic timings, not measured process memory or universal speeds.

## Database-wide thumbnail memory budget

`ItunesDb::set_thumbnail_memory_budget(Some(NonZeroUsize))` opts into one
byte limit shared by every scalar retrieval, collecting batch, streaming
batch, native decode/resize working buffers, and retained decoded/resized
pixel LRU entries on that database.
`None` preserves the old behavior (unbounded aggregate active retrieval,
128 cached entries / 32 MiB retained LRU). Configuration requires
exclusive database access and immediately trims an existing LRU. The
setting is runtime-only, survives cache clearing, remount and successful
post-write refresh, and is inherited by clones with independent caches
and independent accounting.

`thumbnail_memory_usage()` atomically samples `limit_bytes`,
`active_rgb_bytes` and `cached_bytes`. When configured, their accounted
sum never exceeds the limit. The legacy `active_rgb_bytes` field includes
active native working reservations as well as output RGB bytes; its name
and C ABI layout are unchanged. LRU entries use allocated pixel capacity plus retained
source-key bytes. The 128-entry / 32 MiB cache limits still apply.
Reservations and LRU bookkeeping share one lock: cold admission evicts
least-recently-used entries as needed, and insertion is restricted to
the remaining cache capacity. Exact hits transfer the corresponding LRU
entry to one shared active charge; identical admitted requests reuse it.
Distinct resize targets may conservatively double-charge their common
native input while it is also retained in the LRU or actively delivered.

Scalar and streaming retrieval wait for busy capacity (but fail when
a known output or native working peak cannot fit the configured limit). Streaming also honors
each call's existing byte and worker limits; reservations are acquired
local-first; native working bytes are released before delivery and output
bytes after delivery. A cancellation or visitor unwind
wakes both local and database-wide waiters without requiring a different
batch to release its reservation. An in-flight cache clear discards the
LRU and replaces the generation token, but keeps active charges and
prevents old requests from repopulating the new generation.

The collecting API holds successful reservations until its ordered
result vector is assembled. Because collectors cannot consume earlier
results before returning, admission does not wait when active capacity
is occupied. Distinct cold requests that cannot reserve immediately produce individual
budget errors. Matching requests can join an already admitted flight,
which has reserved its entire peak; under contention, which distinct
requests succeed can depend on
worker scheduling. This avoids deadlocking competing collectors and
allows streaming for large or variable-size output.

The budget is accounting, not an RSS ceiling. It excludes the separate
ArtworkDB metadata index, encoded input buffers/active source keys,
external decoder allocations, allocator
overhead, and snapshots/copies transferred to callers. Unknown-size
encoded images conservatively reserve the applicable output allowance
during decoding. The database reservation shrinks to the actual logical
RGB length on success and is released on error; the optional per-call
streaming allowance remains reserved through delivery. Visitors on a budgeted database must not
synchronously re-enter thumbnail retrieval on the same database or
wait for another retrieval requiring their held capacity. Limit changes
or database mutation cannot race with readers.

C callers set the budget with
`rpodlib_itunesdb_set_thumbnail_memory_budget(db, bytes)` (zero disables),
and query a `RpodlibThumbnailMemoryUsage` snapshot via
`rpodlib_itunesdb_get_thumbnail_memory_usage`. The latter reports zero
limit for disabled mode. Existing C result ownership and scalar status
codes are unchanged; ordered results and caller-owned copies are not
tracked after delivery. No new dependencies are required.

The shared budget is a Rust extension of the scalar thumbnail path in
libgpod's `itdb_track.c`; no corresponding upstream global memory limit
exists. Tests exercise LRU eviction and insertion under active pressure,
clear during a reservation, cross-call blocking, cancellation with a
foreign held permit, collecting-batch admission errors, runtime setting
and clone/remount behavior, and C configuration/usage reporting.

Before native working-buffer accounting was added, a local release
benchmark used two concurrent batches of four distinct
320x320 records resized to 768x768 (four workers per batch). Global limits
of 3.375, 6.75 and 13.5 MiB gave median cold completion times of 31.3,
15.5 and 10.3 ms over three runs each. The sampled accounted peaks reached
but never exceeded those limits, and both batches delivered all results.
These synthetic measurements do not measure total process memory.

## Native thumbnail working-memory budgeting

Stored .ithmb requests validate the packed layout and visible crop before
admission. Let P be the validated packed record length (including row
padding), N the cropped native RGB length, and O the planned output RGB
length. A native-size read reserves P + N; a resize reserves
max(P + N, N + O). The packed buffer is dropped before resizing, so
these two allocation phases do not overlap. The file reader uses
fallible exact reservation and read_exact instead of read_to_end growth;
the native decoder and resizer already reserve their RGB buffers exactly.

On a cold miss the database admits the complete peak atomically,
before opening the pixel file or acquiring a cache flight, with checked
size arithmetic.
The per-call streaming RGB allowance still covers O only. On retrieval
completion the database permit shrinks to the actual output size, and
on error/unwind the full reservation is released. Exact hits and
matching flights use the cache-aware admission described below.
This avoids deadlocks from incremental scratch acquisition, and accounts
for native intermediates even if a concurrent cache eviction removes
the entry while its pixels are still in use.

This limit covers the database retrieval path, not standalone
Thumb::ipod_preview/read_ithmb calls, external GdkPixbuf working
allocations, metadata, caller-owned results, allocator overhead or RSS.
The setting remains opt-in and does not change the C structure layout.
Tests cover packed-record dominated decoding, resize-dominated peaks,
one-byte-under rejection, local output-only limits, shared pressure,
cache invalidation, truncated records and release before visitor delivery.

Before cache-aware admission, the same two-batch release benchmark reserved 2,076,672 bytes per
320x320-to-768x768 resize (cropped RGB plus output). Limits of
4,153,344, 8,306,688 and 16,613,376 bytes yielded median cold times of
31.5, 17.3 and 11.1 ms across three runs. Callback-sampled accounting
peaks were 3,846,144, 7,999,488 and 16,306,176 bytes respectively; all
eight results completed each run. These are synthetic timings and
reservation samples, not measured RSS.

## Cache-aware thumbnail admission and reservation reuse

With a database budget configured, one generation/source/normalized-target
claim owns the global charge and its shared pixels. An exact LRU hit
atomically transfers its retained entry into an active claim rather than
reserving the cold peak or evicting itself. A matching request joins an
existing ready or pending claim: the leader reserves the peak, shrinks
to actual output on publication, and followers reuse that single charge.
The final delivery releases the claim, restoring the result to the LRU
if current and within the remaining cache capacity. The native-size
target and an identical-size resize share a normalized key.

Stored previews of different sizes share a native RGB lease when they
select the same record. A cold resize reserves max(P + N, N + O)
atomically. Once the packed buffer is released, it publishes the native
pixels and other sizes can join with just their own output charge.
A retained native entry transfers into an active lease under the same
lock as output admission. A native-size delivery can share that lease
with resizes. Each resize releases its native reference before delivery,
and the final reference returns the native pixels to the LRU if eligible.

Local streaming allowances remain per request (including conservative
encoded-image bounds); global reuse cannot bypass a request's output
limit. All admission/claim transitions share one lock, but decoding
and visitor execution do not hold it. Followers can cancel independently
of a pending leader. Failed/unwound leaders remove the charge and wake
followers to retry. Clearing the cache advances the generation; existing
claims stay charged until delivery, and cannot repopulate the new LRU.
Collecting batches share duplicates without waiting for more capacity;
distinct cold work retains the previous non-blocking admission policy.

No public Rust or C API layout changes. The usage field
`active_rgb_bytes` includes shared output and native working charges.
The accounting still excludes external decoder allocations, encoded
active source keys, independent caller-owned snapshots and RSS overhead.

A local release benchmark used two concurrent batches of four requests
for the same 320x320-to-768x768 preview. A cold limit of 2,076,672 bytes
(one working peak) and a warm limit of 1,770,496 bytes (below the cold
peak) delivered all eight requests with pointer-identical RGB snapshots.
Median completion times across three runs were 12.7 ms cold and 1.1 ms
warm. Callback-sampled accounting was 1,769,472 bytes in both cases;
these synthetic timings and samples do not measure process RSS.

### Concurrent mixed-size previews

A release benchmark on Windows (Intel Core i9-9900K) compared the
previous cache-aware admission slice (`70b727e`) with shared native RGB
leases. Two concurrent streams with four workers each requested eight
square sizes from 384×384 to 608×608 in 32-pixel steps, all from one
320×320 `.ithmb` record. The database artwork cache was cleared before
each trial. All eight previews were delivered in each of 48 measured
trials per build and budget.

| Database budget | Peak accounted memory, previous | Peak accounted memory, shared | Throughput, previous | Throughput, shared |
| --- | ---: | ---: | ---: | ---: |
| 4 MiB | 3.999 MiB | 3.993 MiB | 322.1 previews/s | 399.1 previews/s |
| 16 MiB | 8.391 MiB | 6.048 MiB | 463.6 previews/s | 524.6 previews/s |

Peak accounted memory is the highest combined active reservation and
retained-cache charge recorded under the accounting lock. Throughput is
eight previews divided by the median wall-clock time for both streams.
At 4 MiB, median time fell from 24.83 ms to 20.04 ms, a 23.9% throughput
gain. At 16 MiB, peak accounted memory fell by 27.9% and throughput
increased by 13.1%. The active charge alone peaked at 8.098 MiB in the
previous slice and 6.047 MiB with shared leases at that budget.

## Automatic on-device previews

`Thumb::ipod_preview` selects one item, resolves its Artwork or Photos/Thumbs
file under the mountpoint, reads its record and returns tightly packed RGB.
`Thumb::ipod_preview_with` accepts a callback returning a seekable source for
the chosen item. C callers use `rpodlib_thumb_ipod_preview` and release the
result with `rpodlib_rgb_free`.

Positive requests resize the visible crop to the dimensions planned from
the stored metadata, including padding, as in `itdb_thumb_to_pixbuf_at_size`.
Zero or -1 on either axis skips resizing. Resized previews are capped at
16,777,216 pixels (48 MiB of RGB). Native Rust interpolation uses bilinear
magnification and area averaging for reduction. Samples use GdkPixbuf's
16 fractional phases, with direct center calculation for extreme enlargement.
The 2×2 to 3×3 checkerboard fixture differs from GdkPixbuf by one channel
level at a rounding boundary. Exact pixel parity is not guaranteed.

## Native previews for all stored thumbnail variants

`Thumb::ipod_previews` ports the stored-thumbnail branch of
`itdb_thumb_to_pixbufs`. It yields each readable variant in database order
with its original item index and native cropped RGB pixels. Libgpod prepends
records when parsing and prepends each successful decode to the returned list,
so successful previews appear in database order. Rust opens files as the
iterator advances. `Thumb::ipod_previews_with` accepts a callback that opens
a complete seekable source for each record.

`Thumb::ipod_preview_at` reads one variant and returns individual lookup or
decode errors. C callers iterate up to `rpodlib_thumb_ipod_items_count` with
`rpodlib_thumb_ipod_preview_at` and free each successful result with
`rpodlib_rgb_free`. The C comparison covers ordering and skipped failures.
Rust fixtures also check lazy reads, file offsets, native pixels, and result
ownership through the C ABI.

A Windows release benchmark decoded 30,000 in-memory RGB555 previews per
trial. Across seven trials, median times were 151 ms for the iterator and
152 ms for repeated scalar calls on individual variants.

## Full-size previews for file and memory thumbnails

`Thumb::encoded_preview` ports the file-backed and memory-backed branches of
`itdb_thumb_to_pixbufs`. A successful decode returns one full-size image with
its RGB or RGBA channels in tightly packed rows. It retains alpha and skips
the rotation and scaling used by the device writer. The file branch calls
GdkPixbuf's file loader. The memory branch writes the encoded bytes to a
GdkPixbuf loader and closes it before copying pixels.

Libgpod builds a one-element list even if the decoder returns NULL, and its
memory branch can return partial pixels after a failed loader write or close.
Rust reports either failure as an error. The C wrapper
`rpodlib_thumb_encoded_preview` returns zero on failure and leaves the
output untouched. It uses the configured GdkPixbuf and GObject libraries.
Successful C results own their pixels and are released with
`rpodlib_encoded_preview_free`.

The C comparison checks full-size RGB and RGBA output from both sources,
Unicode filenames, and decode failures. The Rust test also exercises result
ownership through the C ABI.

A Windows release benchmark took a median of 171 ms for 3,000 full-size
decodes from a cached 9×9 RGB PNG file and 27 ms from its encoded bytes in
memory, over five trials per source.

## Sized previews for file and memory thumbnails

`Thumb::encoded_preview_at_size` ports the file-backed and memory-backed
scaling branches of `itdb_thumb_to_pixbuf_at_size`. The file branch fits the
image within the requested bounds while preserving its aspect ratio. The
memory branch passes both dimensions directly to GdkPixbuf's loader before
feeding it the encoded bytes. A zero or `-1` on either axis requests the
original size. Positive requests are capped at 16,777,216 pixels. Both paths
preserve RGB or RGBA layout and ignore stored rotation.

C callers use `rpodlib_thumb_encoded_preview_at_size` and release successful
results with `rpodlib_encoded_preview_free`. Failed decodes or invalid requests
leave the output untouched. The C reference tests compare dimensions and
pixel bytes for enlargement, reduction, non-square requests, and native-size
sentinels. They also cover Unicode filenames and malformed memory inputs.

A Windows release benchmark resized 3,000 previews from a 9×9 RGB PNG to
48×48 in a median of 253 ms from the cached file and 87 ms from memory,
over five trials per source.

## Full-size previews for pixbuf-backed thumbnails

`Thumb::new_from_pixels` takes ownership of a full-size, tightly packed RGB
or RGBA buffer. `Thumb::pixbuf_preview` returns a shared reference to the same
pixels and preserves their dimensions, orientation, and alpha. Like the
pixbuf-backed branch of `itdb_thumb_to_pixbufs`, the result stays valid after
the thumbnail is freed. The Rust constructor and preview require no GdkPixbuf
library.

`rpodlib_thumb_new_from_pixbuf` accepts a borrowed GdkPixbuf from the configured
libraries and snapshots its active rows. The caller can release or mutate the
original after import. Libgpod retains the original mutable GdkPixbuf, so later
mutations would also affect its previews. C callers use
`rpodlib_thumb_encoded_preview` for the full-size result and
`rpodlib_encoded_preview_free` to release the copied output.

The C reference comparison covers padded RGB and RGBA rows and checks
dimensions and pixels after source and thumbnail handles are released. Rust
tests also verify shared pixel ownership and invalid input lengths. Sized
previews and pixbuf-backed writing are covered in subsequent slices.

A Windows release benchmark took a median of 7.7 ms for one million shared
Rust previews of a 56×56 RGBA image and 8.0 ms for a 768×768 image, over seven
trials per size. The benchmark measured retrieval from an existing thumbnail.

## Sized previews for pixbuf-backed thumbnails

`Thumb::pixbuf_preview_at_size` ports the pixbuf-backed branch of
`itdb_thumb_to_pixbuf_at_size`. Positive width and height are exact, even
when they change the aspect ratio. Scaling uses GdkPixbuf's bilinear filter
and preserves RGB or RGBA layout. Stored rotation is ignored. A zero or
`-1` on either axis shares the original pixels without calling the scaler.
Other negative dimensions fail, and scaled previews are capped at
16,777,216 pixels.

C callers use `rpodlib_thumb_pixbuf_preview_at_size` and release successful
results with `rpodlib_encoded_preview_free`. Scaling uses the configured
GdkPixbuf/GObject libraries. The C reference tests compare the dimensions and
pixel bytes for enlargement, reduction, identical sizes, and the no-scale
sentinels. Failed requests leave the C output untouched.

A Windows release benchmark resized 200 in-memory previews from 128×128
to 256×192 in a median of 51 ms for RGB and 110 ms for RGBA, over five
trials per layout.

## Unified thumbnail preview API

`Thumb::to_pixbuf_at_size` and `Thumb::to_pixbufs` dispatch all four
thumbnail storage forms through their existing preview implementations.
`ThumbnailPreviewContext` supplies the mounted device and capabilities
for stored thumbnails or the GdkPixbuf processor for encoded input and
pixbuf scaling. Native pixbuf previews share their pixels without either
resource. Both methods return owned RGB or RGBA pixel references.

The sized API retains each branch's original sizing rules, including the
stored-record selection and crop geometry. The list API returns one native
preview for file, memory, or pixbuf thumbnails, and every readable stored
variant in database order. It reports missing resources and failed
single-image decodes as errors; unreadable stored variants are skipped.
The branch-specific APIs remain available, including the lazy stored iterator.

C callers use `rpodlib_thumb_to_pixbuf_at_size` with
`rpodlib_encoded_preview_free`, or `rpodlib_thumb_to_pixbufs` with the
`rpodlib_pixbuf_list_count`, `rpodlib_pixbuf_list_at`, and
`rpodlib_pixbuf_list_free` functions. Each indexed result owns its pixel
buffer independently of the list and thumbnail. A valid empty stored
list has a non-null handle and count zero; NULL indicates a failure.
Device arguments are consulted only for stored thumbnails.

The C reference comparisons exercise the unified APIs for file, memory,
and pixbuf sources. The mounted-device fixture verifies stored ordering,
skipped records, sizing, empty lists, missing contexts and C ownership.
The compiled C caller also checks symbol exports and the empty-list ABI.

A Windows release benchmark on a shared 768×768 RGBA thumbnail measured
median times of 7.7 ms for one million branch-specific native previews,
13.3 ms for the unified sized API, and 68.9 ms for the unified list API
over seven trials per path.

## Artwork and track preview integration

`Artwork::get_pixbuf` delegates to the unified thumbnail API and returns
None for missing artwork. `ItunesDb::track_get_thumbnail` resolves the
active track source and provides a full-color preview, retaining alpha
from file, memory, and pixbuf inputs. The mounted path uses the existing
shared RGB cache. Direct full-color pending previews have their own
caller-owned output and do not participate in the database RGB cache budget.

The existing RGB track APIs, including the batch and streaming entry points,
now also accept pixbuf-backed sources. Native RGB pixels can be shared;
RGBA pixels are converted to tightly packed RGB. Scaled pixbuf previews
use the same GdkPixbuf bilinear operation as the unified preview API, copying
only RGB bytes into the cache. Exact output sizes are admitted under the
existing budgets. Weak identity keys avoid retaining source buffers solely
for cache lookup and distinguish replaced pixbufs from earlier sources.

C callers use `rpodlib_artwork_get_pixbuf` and
`rpodlib_itunesdb_track_get_thumbnail_pixbuf` for full-color results, and
`rpodlib_itunesdb_track_get_thumbnail` for the established RGB result
format. `rpodlib_itunesdb_track_set_thumbnails_from_pixbuf` snapshots
the supplied GdkPixbuf and records its original row-stride byte size.
Rust callers can set tightly packed pixels with
`Track::set_thumbnails_from_pixels`.

The C reference comparisons check artwork and track preview dimensions,
RGB/RGBA bytes and source lifetime. Track tests cover cache replacement,
exact RGB budgets and streaming delivery. A Windows release benchmark
measured median times of 3.0 ms for 100,000 native RGBA track previews and
11.2 ms for 100,000 warm cached RGB previews of a 768×768 pixbuf, across
seven trials per path.

## Pixbuf-backed thumbnail generation and device writing

`IthmbBuilder::push_thumb` and `push_thumb_logical_uyvy` now borrow validated
RGB/RGBA pixbuf pixels through GdkPixbuf. The same transform used for encoded
images applies rotation, bilinear fit or crop, and the format-specific
packer. The Rust buffer remains owned by the thumbnail throughout the
call. A C GdkPixbuf snapshot retains the recognized EXIF rotation and its
original row-stride byte size. An explicit thumbnail rotation overrides
EXIF, and native Rust pixels use their explicit rotation.

ArtworkDB generation, merge, and mountpoint writes accept pixbuf pending
sources. Sparse artwork compares album and active packed pixels, with
dimensions, layout and effective rotation included to avoid conflating
different rendered images. Libgpod hashes the original rows including
padding and omits those additional fields; Rust copies only readable
active rows and never hashes uninitialized padding.

PhotoDB queues pixbufs through `PhotoDb::add_pending_photo`, including
timestamp handling, and generates the device formats on write. The
C `rpodlib_photodb_add_photo_from_pixbuf` snapshots pixels before queuing
and retains the original byte size. The upstream public photo add helper
has a filename-or-data guard that rejects pixbuf-only calls when GLib
checks are enabled; the Rust entry implements the intended pixbuf branch.

The existing ArtworkDB and PhotoDB transactional paths retain pending
sources until installation succeeds. Tests compare fit/crop, RGB/RGBA,
logical UYVY, compressed and uncompressed ArtworkDB, PhotoDB in both byte
orders, sparse IDs, and EXIF versus explicit rotation. The C photo
fixture releases the source before writing and retries a blocked database
installation.

A Windows release benchmark generated and packed 1,000 56×56 RGB565
thumbnails from the same 9×9 RGB PNG. Median times over five trials were
849 ms for the memory-backed source and 842 ms for the pixbuf-backed
source.

## File and data artwork setters

`Artwork::set_thumbnail_from_file` records the size and modification time
from file metadata. `Artwork::set_thumbnail_from_data` copies the encoded
bytes and records their size and the current time. Both replace the pending
source and preserve the artwork ID, owner, rating and digitized date. Source
times are stored in the provisional UTC Mac-epoch representation and retained
for PhotoDB to apply the destination timezone on write. Source sizes above
the 32-bit artwork size limit are rejected. A failure leaves the artwork intact.

The setters defer decoding and preserve the supplied rotation as libgpod
does. Device writes accept 0, 90, 180 or 270 degrees counterclockwise, with
EXIF orientation used when the supplied rotation is zero. The C ABI exposes
the metadata-aware setters as `rpodlib_artwork_set_thumb_from_file_with_rotation`
and `rpodlib_artwork_set_thumb_from_data_with_rotation`. The existing C setters
without the rotation argument attach a source directly.

## Track thumbnail availability

`ItunesDb::track_has_thumbnails` and `rpodlib_itunesdb_track_has_thumbnails`
mirror libgpod's check for an attached thumbnail. Pending sources count as
present before decoding. Stored lookups use the ArtworkDB index and do not read
thumbnail pixels. Both the query and preview retrieval resolve a valid sparse
link or legacy owner record even when the iTunesDB artwork flag is stale.
The older track-only query still reads the iTunesDB flag.

The upstream test reads the same mounted database through both libraries and
compares legacy owner references, sparse links, dangling links and flags with
no backing artwork. The test also exercises the Rust C ABI before attachment,
after attaching encoded data, and after removal.

## ArtworkDB rewrites with stale track flags

The writer uses sparse links and associated legacy owner IDs to decide which
ArtworkDB records are live. A stale iTunesDB flag does not mark a resolved
reference for removal. A track with a pending replacement is excluded from
the old record's references, and a track whose thumbnails were explicitly
removed has its links cleared. A sparse device keeps one record for shared
artwork. A device without sparse support receives one record per referencing
track. Removing the owner of shared artwork transfers the record to a
surviving track.

The mounted differential fixture feeds the same iTunesDB and ArtworkDB to
Rust and upstream libgpod, rewrites both, and checks their output with
libgpod's thumbnail query. It compares decoded RGB, shared or distinct
references, and ownership after removing the original owner. The sparse
Rust no-op write also retains the original ArtworkDB bytes.

## Replacement of shared cover artwork

The upstream differential replaces the cover of either the ArtworkDB record
owner or the last track sharing that record. Rust and libgpod reopen with the
replacement on the edited track and the original decoded RGB on both other
tracks, including a track with a stale artwork flag. Replacing the owner
transfers the original record to the first surviving track. Replacing a
non-owner keeps the original owner. The Rust writer keeps the original ID
and thumbnail location for the surviving references.

The differential also replaces the last track pointing to the original
thumbnail. The old record survives the first replacement and is retired by
the second. The reopened databases contain only records referenced by current
tracks, and both libraries preserve the unrelated shared cover's pixels and
ownership. Rust preserves the unrelated record's ID and moves its thumbnail
only when its file needs compaction.

The same differential compares `.ithmb` lengths and payloads for a dead slot
inside a file shared with live artwork and for an entirely unreferenced
file. Both writers leave 384 bytes for the three live 128-byte slots. The
retired payload disappears and the decoded live thumbnails match. A later
write also removes old, unreferenced files for the device's artwork formats.
The differential forces an installation failure before retrying and verifies
that the previous ArtworkDB and thumbnail files remain intact.

Mounted writes stream live slots, including padding, into a newly named file
and rebase their offsets. The installer retires the old files after both
databases reference the new layout. It keeps file and database backups until
the write succeeds. Compaction requires a consistent slot layout and leaves
unknown or ambiguous files in place.

`itdb_write_ithumb_files` has no standalone public equivalent by design: its
"rearrange existing on-device thumbnails plus write new ones" role is covered
internally by the mountpoint writer's reclamation staging
(`ArtworkReclamation::stage` in `src/artworkdb/reclaim.rs`), which streams
live slots into freshly named files during both compressed and uncompressed
writes. A public API is only needed if a caller must materialize `.ithmb`
files outside a database write; that use case has not arisen.

## Padded thumbnail rollover

An ArtworkDB fixture places live 8,192-byte slots at the end of a
256,000,000-byte sparse file and at the start of the next file. Removing the
first track compacts the first file into one new slot and preserves the
successor file. Reopening verifies the artwork links, decoded RGB, and full
slots, including distinct nonzero padding sentinels. The fixture uses the
upstream Touch photo format's geometry as a synthetic cover-art format.

The upstream differential uses the PhotoDB entry point to exercise libgpod's
shared .ithmb writer with the same format (3004). libgpod rolls at the real
threshold, emits zero padding in the new slot, and keeps both live slots
byte-for-byte when the first photo is removed. Upstream retains the original
file at full length because its compaction gate uses the 6,160-byte payload
size. Rust compacts the file using the 8,192-byte stride. The reopened
thumbnail pixels and padding bytes match across both implementations.

The ArtworkDB fixture blocks the shuffle companion after the staged
ArtworkDB and iTunesDB have been installed. It also fails the second .ithmb
retirement after verifying that the first old file has moved to backup.
Rollback restores the moved file, both databases, the shuffle companion,
and all four original thumbnail references and padded slots. The test
replans from the restored mount, then verifies that the retry retires both
obsolete files and preserves the two live slots. The upstream differential
retries the Rust PhotoDB write after a blocked database target and compares
the resulting live slots with libgpod's successful rewrite.

The same retirement test blocks restoration at the first file's original
path after the second retirement fails. Rollback restores both databases
and the shuffle companion, reports the blocked path, and leaves the first
file in the reported staging backup directory. Retired backups retain their
original basenames. The test removes the obstruction, moves the backup back
into Artwork under that basename, and checks all four original references
and padded slots. A fresh retry retires both obsolete files and preserves
the two live slots. The upstream PhotoDB comparison still checks the shared
libgpod writer's live RGB and padding after rollover.

Mounted iTunesDB and shuffle writes, and the staged device installer, report
the recovery path and stop while a staging directory contains
`.rpodlib-backup`. After restoring the files in the backup, remove the
empty backup directory to finish recovery. The padded rollover test
checks that the guard leaves the existing files untouched, then installs
a fresh retry and compares the surviving slot bytes and padding.

`rpodlib-recover-artwork <mountpoint> <backup-directory>` restores retained
ArtworkDB, named .ithmb backups, iTunesDB, iTunesCDB, iTunesSD, and the six
SQLite companion files. It validates artwork links and thumbnail ranges
against the prospective iTunesCDB or iTunesDB before copying. A retained
nonempty iTunesDB alongside a live iTunesCDB is parsed and restored as
the fallback catalog. Recovery restores companions and thumbnail files
before the main databases. Create-new copies protect existing files, and
identical copies from an earlier attempt are accepted. Files are synced in
the backup directory before publication by rename. An interrupted copy is
discarded on resume, and the backup directory keeps writes blocked until
recovery completes. Once restored files are durable, recovery removes known
staged files from rpodlib-generated staging directories before dropping the
write guard. Caller-owned stages and unrelated entries keep their files.
Copies preserve sparse extents on supporting filesystems.
The padded-rollover fixture forces a rollback failure for both install types,
interrupts recovery after publishing one file, after deleting one staged
file, and after staging cleanup finishes. It also interrupts backup deletion
and leaves the empty staging directory in place after the backup directory is
removed. The fixture resets the retry's staging counter to collide with the
leftover directory both empty and populated, a regular file, and on Unix both
a symlink to a populated directory and a dangling symlink. The retry uses a
fresh directory, leaves the occupied paths and symlink targets as found, and
preserves live thumbnail bytes and padding. On Unix, the fixture also revokes
write permission on the iTunes directory and checks that the mountpoint writer
returns a permission error with the live files intact. It restores the original
permissions before retrying. This check is skipped when the process can bypass
the directory permissions. For uncompressed writes, the fixture also forces a
partial iTunesDB write and a partial ArtworkDB write after the iTunesDB and
iTunesSD files are staged. It checks that staging is removed and the live
files remain intact before retrying.

## Track artwork source metadata

Track file, encoded-data and pixbuf setters capture the same source metadata
as the standalone artwork setters. File attachments use the modification
time sampled when the source is attached. Data and pixbuf attachments use the
current time. ArtworkDB converts the captured time to the destination device's
Mac epoch and timezone when writing. The iTunesDB track stores the source byte
count, and ArtworkDB stores that count plus the track's artwork count, matching
libgpod. A successful write and refresh releases the pending source and its
timestamp. Exhaustive Rust track literals must initialize
`pending_artwork_timestamp` or use `..Track::default()`.

The upstream differential test writes file- and data-backed cover art with
both libraries and compares the stored size and timestamps with a nonzero
device timezone. The file's timestamp is changed after attachment on the
Rust side to verify that the writer uses the captured time. The pixbuf test
also checks the stored metadata while covering sparse artwork reuse.

## Pixbuf artwork setter

`Artwork::set_thumbnail_from_pixbuf` and
`Artwork::set_thumbnail_from_pixels` replace an artwork's pending
thumbnail and update its original byte size and creation date. For a
GdkPixbuf snapshot the size is the original rowstride times height; for
tightly packed Rust pixels it is the RGB/RGBA buffer length. The setter
preserves the artwork ID, owner, rating and digitized date. The new
source timestamp replaces any previous pending timestamp.

Libgpod records the current Unix time. Rust stores the equivalent
provisional UTC Mac-epoch timestamp to preserve the established Artwork
representation, and retains the Unix time so PhotoDB can apply the
destination timezone. The setter accepts explicit 0, 90, 180 or 270 degree
counterclockwise rotation. It preserves EXIF rotation for use when the
explicit angle is zero. Pixel rotation and generation remain deferred
until writing.

C callers use `rpodlib_artwork_set_thumb_from_pixbuf` with the configured
GdkPixbuf/GObject libraries. The caller retains the source GdkPixbuf;
Rust owns an immutable snapshot. The C wrapper checks the GObject type
before copying, returns zero on invalid inputs or errors, and preserves
the previous artwork on failure. The tests compare original row-stride
sizes and creation times with the C reference, check all supported
rotations and failure cases, and verify timestamp rebasing and ownership.

A Windows release benchmark replaced artwork from a shared 768×768 RGBA
pixbuf one million times in a median of 44.5 ms over seven trials.

## On-device thumbnail preview planning

`Thumb::ipod_size_plan` ports selection and scale geometry from the iPod
branch of `itdb_thumb_to_pixbuf_at_size`. It scans in reverse file order to
match libgpod's prepended list while returning the original item index.
Either -1 requests the largest item. Two zeros request the smallest. A
single zero keeps the other bound for selection and disables scaling.
Invalid bounds below -1, nonpositive selected dimensions, and scaling to
zero pixels return no plan. This step does not read or decode ithmb pixels.

C callers can use `rpodlib_artwork_duplicate_thumb` on a borrowed PhotoDB
record, then `rpodlib_thumb_ipod_size_plan` and the indexed item accessors.
Release the independent handle with `rpodlib_thumb_free`.

## Slice 48: Thumb lifecycle helpers (`itdb_thumb.c` non-pixbuf API)

Ported the complete non-pixbuf surface of `itdb_thumb.c` into `src/artwork.rs`
and added an FFI layer in `src/ffi.rs`.

**Source map additions:**
- `itdb_thumb_new_from_file`, `itdb_thumb_new_from_data` → `Thumb::new_from_file`, `Thumb::new_from_data`
- `itdb_thumb_ipod_new` → `Thumb::ipod_new` (`pub(crate)`)
- `itdb_thumb_free` / `itdb_thumb_duplicate` → handled by `Drop` / `Clone` (`#[derive]`)
- `itdb_thumb_get_rotation` / `itdb_thumb_set_rotation` → `Thumb::rotation()`, `Thumb::set_rotation()`
- `itdb_thumb_ipod_add` → `Thumb::ipod_add_item` (`pub(crate)`)
- `itdb_thumb_ipod_get_thumbs` → `Thumb::ipod_items()`
- `itdb_thumb_ipod_get_item_by_type` → `Thumb::ipod_get_item_by_format_id()`
- `itdb_thumb_ipod_get_filename` → `Thumb::ipod_get_filename()`
- `itdb_thumb_new_item_from_ipod` → `IpodThumbItem::new_for_format()`

**New FFI functions (13 thumb + 3 artwork):**
`rpodlib_thumb_new_from_file`, `rpodlib_thumb_new_from_data`,
`rpodlib_thumb_ipod_new`, `rpodlib_thumb_free`, `rpodlib_thumb_duplicate`,
`rpodlib_thumb_rotation`, `rpodlib_thumb_set_rotation`,
`rpodlib_thumb_ipod_items_count`, `rpodlib_thumb_ipod_item_format_id`,
`rpodlib_thumb_ipod_item_offset`, `rpodlib_thumb_ipod_item_size`,
`rpodlib_thumb_ipod_item_width`, `rpodlib_thumb_ipod_item_height`,
`rpodlib_thumb_ipod_get_filename`,
`rpodlib_artwork_set_thumb_from_file`, `rpodlib_artwork_set_thumb_from_data`,
`rpodlib_artwork_set_thumb`.

**Parity decisions:**
- `Thumb::Ipod` gains a `rotation: u32` field to match the `Itdb_Thumb.rotation`
  field that the C base struct exposes on all subtypes.
- `itdb_thumb_ipod_add` uses `g_list_prepend` and `itdb_thumb_duplicate`
  reverses the list before returning.  `Thumb::ipod_add_item` uses `Vec::push`
  so items stay in insertion order, producing the same final observable order
  as the C duplicate.
- `itdb_thumb_ipod_get_filename` returns the filename of the `.ithmb` pixel
  file under the artwork directory (first) or under the photos thumbnail
  directory (fallback using the path component after the second `:`).  The
  Rust port delegates to `crate::paths::get_artwork_dir`,
  `crate::paths::get_photos_thumb_dir`, and `crate::paths::get_path` for
  case-insensitive lookup, exactly as the C code does.
- `itdb_thumb_new_from_pixbuf`, `itdb_thumb_to_pixbuf_at_size`,
  `itdb_thumb_to_pixbufs`, and `itdb_thumb_ipod_to_pixbufs` are not ported —
  all require GdkPixbuf (pixel processing is out of scope).
- `rpodlib_artwork_set_thumb` consumes the thumb handle and transfers ownership
  into the artwork record; passing NULL clears the thumbnail.
- Seven unit tests in `src/artwork.rs` + ten FFI tests in `src/ffi.rs`
  cover: constructors, rotation get/set on all variants, item add/get/query,
  null guards, duplicate isolation, artwork set-thumb variants, and ownership
  transfer.

## Slice 50: PhotoDB/PhotoAlbum model layer (`src/photodb.rs`)

Ports the pure model functions from `itdb_photoalbum.c` that do not depend on
ArtworkDB parsing or GdkPixbuf.

**Scope boundary:** `itdb_photodb_parse`, `itdb_photodb_write`, and
`itdb_photodb_add_photo{,_from_data,_from_pixbuf}` are omitted — they call
into `db-artwork-parser.c`, `db-artwork-writer.c`, or require `GdkPixbuf`,
all of which remain out of scope.

**Parity decisions:**

- `PhotoDb::create` pre-populates a Photo Library master album with
  `album_type = 1`, matching `itdb_photodb_create`'s `album->album_type = 1`.
- `PhotoAlbum::new` sets `album_type = 2` (normal album), matching
  `itdb_photodb_photoalbum_new`'s `album->album_type = 2`.
- `album_by_name(None)` returns the first album (index 0), mirroring
  `g_list_nth_data(db->photoalbums, 0)` in `itdb_photodb_photoalbum_by_name`.
- Photo membership uses `Arc<Artwork>` with `Arc::ptr_eq` for identity,
  preserving C pointer-equality semantics without unsafe code.  The
  `Itdb_PhotoDB.device` pointer is replaced by a plain `Option<PathBuf>`
  mountpoint since parsing and writing are out of scope.
- `remove_photo` with `album_idx = None` or `Some(0)` removes the photo from
  all albums and the master list, matching the C `album == NULL || album ==
  g_list_nth_data(db->photoalbums, 0)` branch.
- `remove_album` with `remove_pics = true` drains the target album's members
  via `std::mem::take` before iterating, avoiding aliasing when removing from
  all albums in the same pass. The C code achieves equivalent behavior via a
  `while (album->members)` loop that consumes the list as it removes.
- `max_photo_id` returns `i32` matching the C `gint` return type; `Artwork.id`
  (`u32`) is cast to `i32` for comparison, preserving C's signed/unsigned mixing.
- The application-reserved `usertype`, `userdata`, `userdata_duplicate`,
  `userdata_destroy` fields and the `reserved_*` padding fields from the C
  structs are omitted.
- 21 unit tests cover all public functions, insert-position edge cases, and
  multi-album membership semantics.

## Slice 51: ArtworkDB/PhotoDB binary parse + serialize (`src/artworkdb.rs`)

Ports the binary format layer from `db-artwork-parser.c` and
`db-artwork-writer.c` for the PhotoDB path.  Also adds `file_formats:
Vec<(i32, u32)>` to `PhotoDb` and `ArtworkDb` to `ErrorKind`.

**Source map additions:**

| C source | Rust |
| --- | --- |
| `gtkpod-libgpod/src/db-artwork-parser.c` `ipod_parse_photo_db`, `parse_mhfd`, `parse_mhsd`, `parse_mhli`, `parse_mhla`, `parse_mhlf`, `parse_mhii`, `parse_mhba`, `parse_mhia`, `parse_mhif`, `parse_mhod_string`, `parse_photo_mhod`, `parse_photo_mhni`, `get_utf16_string` | `src/artworkdb.rs` `parse_photo_db` and helpers |
| `gtkpod-libgpod/src/db-artwork-writer.c` `ipod_write_photo_db`, `write_mhfd`, `write_mhsd`, `write_mhli`, `write_mhla`, `write_mhlf`, `write_mhii`, `write_mhba`, `write_mhia`, `write_mhif`, `write_mhni`, `write_mhod`, `write_mhod_type_1`, `write_mhod_type_3` | `src/artworkdb.rs` `serialize_photo_db` and helpers |
| `gtkpod-libgpod/src/db-itunes-parser.h` header struct definitions | field offsets in `src/artworkdb.rs` read/write helpers |

**Parity decisions:**

- Byte order is hardcoded little-endian (LE) throughout.  All real iPod
  Classic / Photo / Nano devices use LE.  Big-endian mobile-phone support
  (gated on `G_BIG_ENDIAN` in the C code) is explicitly out of scope.
- `MhiiHeader` is `__packed__` in C: `song_id` (i64) lives at offset 20,
  unaligned on 64-bit hosts.  The Rust parser reads it with
  `u64_le(data, 20)` which indexes the slice byte-by-byte via
  `data.get(off..off+8)` — no alignment assumption is made.  The serializer
  writes it with `out[20..28].copy_from_slice(&val.to_le_bytes())`.
- For `DB_TYPE_PHOTO`, `mhii.song_id = artwork.id + 2`, matching the
  `case DB_TYPE_PHOTO:` branch in `write_mhii()`.  The parsed `song_id` is
  stored in `Artwork::dbid` unchanged; the original C `dbid` assignment is
  thus overwritten on serialize, but re-parsed back as `id + 2`.
- `mhod.header_len` is always 24 (`sizeof(ArtworkDB_MhodHeader)`) for both
  string (type-1, type-3) and container (type-2) MHODs, matching the C
  `init_header(…, sizeof(ArtworkDB_MhodHeader))` call in `write_mhod_type_1/3`.
- String MHODs encode the filename (`type=3`) as UTF-16 LE and the album name
  (`type=1`) as UTF-8, matching the `G_LITTLE_ENDIAN` branch of
  `write_mhod_type_3` and the `write_mhod_type_1` implementation.
- `mhli`, `mhla`, and `mhlf` records have no `total_len` field (offset 8 is
  `num_children`).  The parser bounds child iteration by the parent `mhsd`'s
  allocated child region; the serializer does not backfill any `total_len`.
- `serialize_photo_db` does NOT reassign `id` or `album_id`; IDs must be set
  by the caller before serializing.  This matches `ipod_write_photo_db()`,
  which calls `itdb_get_max_photo_id(photodb)` on the already-assigned IDs.
- `PhotoDb::file_formats: Vec<(i32, u32)>` holds `(format_id, image_size)`
  pairs for the MHLF section, replacing the device-object-based
  `itdb_device_get_photo_formats()` call.  Callers populate this field from
  device capabilities before serializing.
- Timestamps (`creation_date`, `digitized_date`) are stored as raw `u32`
  Mac-epoch values cast to `i64`, without timezone conversion.  The C
  `device_time_mac_to_time_t` call requires a `device` object with timezone
  info that is not available in a standalone parse function.  Round-trips
  through serialize + parse are bit-exact.
- The iTunesDB artwork-association path (`mhfd_associate_itunesdb_artwork`)
  is ported as `ItunesDb::associate_itunesdb_artwork` (alias
  `associate_artwork_ids`), called from `ItunesDb::parse_from_mountpoint` when an
  ArtworkDB is present. It applies the legacy `dbid` link first and the sparse
  `mhii_link` second, clearing tracks with dangling links via
  `Track::remove_thumbnails`. One deliberate deviation: C aborts the whole
  association on a resolvable `mhii_link` without a `dbid`-matched artwork
  (`g_return_val_if_fail`); the Rust port just sets `artwork_id`. All `.ithmb`
  pixel packing remains out of scope. The port is gated by
  `tests/photodb_upstream.rs::upstream_fixture_artworkdb_association_matches`,
  which diffs against real libgpod on the python-bindings fixture
  (`bindings/python/tests/resources/Artwork/ArtworkDB`).
- `mhfd.unknown2 = 2` (iTunes 4.9+ format), `mhfd.unknown_flag1 = 2`,
  `mhfd.num_children = 3` (always mhli + mhla + mhlf), matching the C writer.
- 17 unit tests cover: photo round-trip (id, rating, timestamps, artwork_size),
  thumb-item round-trip (format_id, filename, size, dimensions), album
  round-trip (name, type, album_id, flags), file-format round-trip, shared
  `Arc` membership across albums (pointer equality after parse), empty DB,
  photo without thumbs, binary structure spot-checks (mhfd magic, mhsd index,
  mhod type-1 encoding, mhod type-3 UTF-16), bad-magic rejection, truncated
  header rejection, multiple formats, and album flag round-trip.

## Slice 52: C ABI wrappers for PhotoDB/ArtworkDB, track thumbnail helpers, and Slice 48 header gap

Adds the C ABI surface for:
1. Track thumbnail state query and mutation (completes `itdb_track.c` non-pixbuf coverage)
2. PhotoDB/PhotoAlbum model and binary parse/serialize (matches the Rust layer added in Slices 50–51)
3. Thumb lifecycle + artwork set-thumb functions that were implemented in Slice 48 but missing from `include/rpodlib.h`

**New Rust method:**
- `Track::has_thumbnails()` — reads the iTunesDB flag (`has_artwork == 0x01`).

**New FFI functions (29 total):**

*Track thumbnail helpers (2):*
- `rpodlib_track_has_thumbnails` — exposes the iTunesDB artwork flag.
- `rpodlib_itunesdb_track_remove_thumbnails` — mirrors `itdb_track_remove_thumbnails()`;
  clears `artwork_size`, `artwork_count`, `mhii_link`, and sets `has_artwork = 0x02`

*PhotoDB lifecycle (3):*
- `rpodlib_photodb_new` — mirrors `itdb_photodb_new()`
- `rpodlib_photodb_create` — mirrors `itdb_photodb_create()`, takes optional mountpoint
- `rpodlib_photodb_free` — frees the owned handle; NULL is a no-op

*PhotoDB binary parse/serialize (3):*
- `rpodlib_parse_photo_db` — mirrors `itdb_photodb_parse()` (binary blob path)
- `rpodlib_serialize_photo_db` — mirrors `itdb_photodb_write()` (binary blob output)
- `rpodlib_photodb_bytes_free` — frees the buffer returned by the serialize call

*PhotoDB field accessors and album operations (12):*
- `rpodlib_photodb_photo_count`, `rpodlib_photodb_photo_at`, `rpodlib_photodb_max_photo_id`
- `rpodlib_photodb_album_count`, `rpodlib_photodb_album_at`, `rpodlib_photodb_album_by_name`
- `rpodlib_photodb_create_album`, `rpodlib_photodb_remove_album`
- `rpodlib_photodb_album_add_photo`, `rpodlib_photodb_remove_photo`

*PhotoAlbum field accessors (4):*
- `rpodlib_photoalbum_name`, `rpodlib_photoalbum_album_type`
- `rpodlib_photoalbum_member_count`, `rpodlib_photoalbum_member_at`

*Header gap fix for Slice 48 (13):*  Added `RpodlibThumb` typedef and declarations for all
thumb lifecycle and artwork set-thumb functions to `include/rpodlib.h`.

**Parity decisions:**
- `Track::has_thumbnails()` tests `has_artwork == 0x01` (the binary field) rather than
  checking a runtime `Artwork*` pointer (which `Track` does not hold in Rust).  The C
  `itdb_track_has_thumbnails()` tests `track->artwork != NULL && track->artwork->thumbnail
  != NULL`; the binary field is set by `itdb_track_set_thumbnails()` and cleared by
  `itdb_track_remove_thumbnails()`, so the observable semantics are the same for any
  track that passed through the C write path.
- `rpodlib_photodb_photo_at` and `rpodlib_photoalbum_member_at` return borrowed
  `*const RpodlibArtwork` pointers obtained via `Arc::as_ptr()`.  The pointer identity
  is stable (the `Arc` allocation does not move) and matches C pointer-equality semantics
  for shared membership across albums.
- `rpodlib_photodb_remove_photo` accepts `usize::MAX` as `album_idx` to signal the
  C NULL-album branch (remove from all albums + master list), matching the C
  `if (album == NULL || album == g_list_nth_data(..., 0))` check.
- `rpodlib_serialize_photo_db` returns a heap-allocated byte buffer freed by
  `rpodlib_photodb_bytes_free(ptr, len)` (matching the `Box::from_raw(slice)` contract).
  This avoids a second length field being threaded through the API.
- The `RpodlibPhotoAlbum` handle is a borrowed pointer into the `RpodlibPhotoDb`; it
  is invalidated when the PhotoDb is mutated or freed, matching the C contract where
  `Itdb_PhotoAlbum*` values are owned by the `Itdb_PhotoDB.photoalbums` GList.
- 16 new unit tests: 3 in `tests_track_thumbnail`, 13 in `tests_photodb_ffi`, covering
  lifecycle, parse/serialize round-trip, album create/lookup/remove, photo member access,
  remove_photo with NULL-album sentinel, and NULL-input guards for all functions.

## Slice 53: rpodlib_get_device_dir FFI and missing hash72 header declarations

Closes three API surface gaps found during a header/ffi.rs parity audit:

**New FFI function (1):**
- `rpodlib_get_device_dir` — mirrors `itdb_get_device_dir()` from `itdb.h`.
  `get_device_dir()` was already implemented in `src/paths.rs` (returns the
  `iPod_Control/Device` subdirectory) but had no `#[no_mangle]` wrapper and no
  declaration in `include/rpodlib.h`.

**New header declarations (2):**
- `rpodlib_hash72_extract_hash_info` — the corresponding `unsafe extern "C"` function
  was present in `src/ffi.rs` since the hash72 signing slice but was never added to
  `include/rpodlib.h`.
- `rpodlib_hash72_write_hash` — same as above.

**Parity decisions:**
- `rpodlib_get_device_dir` follows the identical pattern of all other
  `rpodlib_get_*_dir` wrappers: `cstr_to_str` on the mountpoint, delegate to the
  pure-Rust `paths::get_device_dir`, return a heap-allocated NUL-terminated string
  freed by `rpodlib_string_free`.  NULL input returns NULL.
- The two hash72 declarations were already implemented and tested; this slice adds
  only the missing C-visible prototypes to close the header gap.
- 1 new unit test: `get_device_dir_null_returns_null` (NULL-input guard, matching the
  pattern of every other path FFI function).

## Slice 54: iTunesCDB compress path, model/generation name strings, playlist mutation FFI

Expanded scope to cover four previously out-of-scope or undeclared areas:

**New Rust logic:**
- `src/zlib.rs`: `compress_itunescdb()` — zlib-deflates the payload portion of an
  iTunesCDB buffer at level 1, updates the `total_size` field at offset 0x08, and sets
  the compression flag at offset 0xa8.  Mirrors `itdb_zlib_check_compress_fexp()` from
  `itdb_zlib.c`.
- `src/ipod_info.rs`: `IpodModel::name_string()` — maps all 43 `IpodModel` variants to
  their libgpod `ipod_model_name_table[]` strings (e.g. `Regular => "Grayscale"`).
  Mirrors `itdb_info_get_ipod_model_name_string()` from `itdb_device.c`.
- `src/device.rs`: `IpodGeneration::name_string()` — maps all 33 `IpodGeneration`
  variants to their libgpod `ipod_generation_name_table[]` strings.  Mirrors
  `itdb_info_get_ipod_generation_string()` from `itdb_device.c`.

**New FFI functions (6):**
- `rpodlib_compress_itunescdb` — wraps `compress_itunescdb()`; returns a heap-allocated
  byte buffer freed with `rpodlib_photodb_bytes_free`.
- `rpodlib_ipod_info_model_name_string` — returns heap-allocated name string for an
  `IpodModel` discriminant; freed with `rpodlib_string_free`.
- `rpodlib_ipod_info_generation_name_string` — same for `IpodGeneration`.
- `rpodlib_itunesdb_playlist_move` — moves a playlist by ID to position `pos` (negative
  = end); thin wrapper over `ItunesDb::move_playlist`.
- `rpodlib_itunesdb_playlist_set_mpl` — marks a playlist as MPL by ID.
- `rpodlib_itunesdb_playlist_set_podcasts` — marks a playlist as Podcasts by ID.

**Parity decisions:**
- `compress_itunescdb` uses `flate2::Compression::new(1)` matching C's `compress2(..., 1)`.
  If the compression flag is already `1` the input is returned unchanged, mirroring the
  C early-return on `data[0xa8] == 1`.
- `IpodModel::Regular` maps to `"Grayscale"` (not "Regular") because that is the string
  in libgpod's `ipod_model_name_table[]` at index 1.  All 43 entries verified against
  `gtkpod-libgpod/src/itdb_device.c` lines 356–402.
- `IpodGeneration::Classic1/2/3` all map to `"Classic"`, matching the C table where
  three generation entries share the same display name.
- `rpodlib_itunesdb_playlist_move` accepts `i32` with negative meaning "move to end",
  unlike the existing `rpodlib_itunesdb_move_playlist` which uses `usize` with `SIZE_MAX`
  as sentinel.  The new signature is more ergonomic from C and avoids ambiguity.
- `rpodlib_compress_itunescdb` returns a heap buffer via `Box::into_raw(boxed_slice) as
  *mut u8`, matching the pattern of `rpodlib_serialize_photo_db`; freed with
  `rpodlib_photodb_bytes_free(ptr, len)`.
- 7 new unit tests: `model_name_string_known_value`, `model_name_string_invalid_discriminant_returns_null`,
  `generation_name_string_known_value`, `generation_name_string_invalid_discriminant_returns_null`,
  `compress_itunescdb_null_returns_null`, `playlist_move_changes_position`,
  `playlist_set_mpl_and_set_podcasts`.
- 456 tests passing after this slice.

## Slice 55: Final API surface audit — playlist_by_nr, track thumbnails, photoalbum owned lifecycle, clippy cleanup

Closes the last gap between the migrated C source functions and the FFI surface; also
restores clippy-clean status by adding missing `# Safety` sections to 21 pre-existing
PhotoDB/track-thumbnail FFI functions that were flagged by `clippy::missing_safety_doc`.

**New Rust methods (`src/itunesdb.rs`):**
- `Track::set_thumbnails_from_file(filename: &str) -> bool` — stats the file for
  `artwork_size`; sets `artwork_count = 1`, `has_artwork = 0x01`.  Returns `false`
  and calls `remove_thumbnails()` when the file cannot be stat-ed.  Mirrors the
  track-metadata side of `itdb_track_set_thumbnails()`.
- `Track::set_thumbnails_from_data(data: &[u8]) -> bool` — sets `artwork_size =
  data.len()`, `artwork_count = 1`, `has_artwork = 0x01`.  Always returns `true`.
  Mirrors `itdb_track_set_thumbnails_from_data()`.

**New FFI functions (`src/ffi.rs`, `include/rpodlib.h`):**
- `rpodlib_itunesdb_playlist_by_nr` — returns the playlist at position `num`
  (0-based); mirrors `itdb_playlist_by_nr()`.
- `rpodlib_itunesdb_track_set_thumbnails_from_file` — FFI wrapper for
  `Track::set_thumbnails_from_file`; mirrors `itdb_track_set_thumbnails()`.
- `rpodlib_itunesdb_track_set_thumbnails_from_data` — FFI wrapper for
  `Track::set_thumbnails_from_data`; mirrors `itdb_track_set_thumbnails_from_data()`.
- `rpodlib_photodb_photoalbum_new` — creates a standalone `PhotoAlbum`; mirrors
  `itdb_photodb_photoalbum_new()`.
- `rpodlib_photodb_photoalbum_free` — frees a standalone album; mirrors
  `itdb_photodb_photoalbum_free()`.
- `rpodlib_photodb_album_add` — transfers ownership of a standalone album into a
  PhotoDB at position `pos`; mirrors `itdb_photodb_photoalbum_add()`.
- `rpodlib_photodb_album_unlink` — removes the album at `album_idx` from a PhotoDB
  without freeing it, returning an owned handle; mirrors
  `itdb_photodb_photoalbum_unlink()`.

**New type (`src/ffi.rs`, `include/rpodlib.h`):**
- `RpodlibOwnedPhotoAlbum` — opaque owned handle for a standalone PhotoAlbum,
  analogous to `RpodlibOwnedPlaylist` and `RpodlibOwnedTrack`.

**Parity decisions:**
- `set_thumbnails_from_file` sets `track.artwork_size = file_size` (from `stat`),
  matching the C `artwork->artwork_size = statbuf.st_size; track->artwork_size =
  track->artwork->artwork_size` sequence.  The subsequent `artwork->artwork_size +=
  artwork_count` in the C code is an `Artwork`-object-local side effect; since
  `Track` in Rust does not carry an `Artwork` field, this step is intentionally
  omitted — only the track-level binary fields that get written to iTunesDB are
  updated.
- Pixel decoding and ArtworkDB write remain out of scope; the functions set the
  metadata fields only, which is what iTunesDB serialization reads.
- `rpodlib_photodb_photoalbum_new` sets `album_type = 2` (normal album), matching
  the C `album->album_type = 2` assignment in `itdb_photodb_photoalbum_new`.
- `rpodlib_photodb_album_add` returns the resulting album index on success and
  `SIZE_MAX` on NULL input, analogous to `rpodlib_photodb_create_album`.
- 21 pre-existing `unsafe extern "C"` functions in the PhotoDB and track-thumbnail
  sections were missing `# Safety` doc sections; all 21 are fixed in this slice.
  Also fixes the `from_raw_parts_mut` implicit-cast warning in
  `rpodlib_photodb_bytes_free` and removes unnecessary parentheses in
  `rpodlib_photoalbum_member_at`.
- 10 new unit tests: 4 in `src/itunesdb.rs` (set_thumbnails_from_data,
  set_thumbnails_from_file_existing, set_thumbnails_from_file_missing_file,
  playlist_by_nr_roundtrip); 6 in `src/ffi.rs`
  (track_set_thumbnails_from_data_roundtrip, track_set_thumbnails_from_file_existing,
  track_set_thumbnails_null_guards, playlist_by_nr_roundtrip,
  photoalbum_new_free_without_adding, photoalbum_add_then_query,
  photoalbum_unlink_returns_owned_handle).
- 466 tests passing after this slice.  Clippy clean (`cargo clippy -- -D warnings`).

## Slice 56: `parse_from_mountpoint` Playcounts Parity + FFI Coverage

**Parity decisions:**

- `ItunesDb::parse_from_mountpoint` now calls `merge_playcounts_from_dir` on
  the iTunes directory after parsing, matching `itdb_parse`'s `playcounts_init`
  call.  Errors from playcounts merging are silently ignored, matching the C
  `g_warning` path.
- `parse_file` and `parse` do not auto-merge play counts, matching `itdb_parse_file`
  which does not call `playcounts_init` (only the mountpoint entry point does).

**New FFI wrappers:**

| C function | FFI name | Notes |
| --- | --- | --- |
| *(new)* | `rpodlib_itunesdb_merge_playcounts_from_dir` | Explicit playcounts merge for C callers |
| `hex_uuid_from_str` | `rpodlib_hex_uuid_from_str` | FireWire GUID hex → 20-byte binary UUID |
| `hash72_generate` | `rpodlib_hash72_generate` | 46-byte hash72 signature from sha1+iv+rnd |
| `hash72_extract` | `rpodlib_hash72_extract` | Recover (iv,rnd) from existing signature |
| `hash72_compute_hash_for_sha1` | `rpodlib_hash72_compute_hash_for_sha1` | Sign via HashInfo file |
| `hash_ab_generate` | `rpodlib_hash_ab_generate` | 57-byte hashAB via bundled WASM |

## Slice 57: Flat SysInfo Store (`itdb_device_read/write/set/get_sysinfo`, `itdb_device_get_uuid`, `itdb_device_get_hex_uuid`)

**Source:** `gtkpod-libgpod/src/itdb_device.c` — `itdb_device_read_sysinfo`, `itdb_device_read_sysinfo_extended`, `itdb_device_write_sysinfo`, `itdb_device_get_sysinfo`, `itdb_device_set_sysinfo`, `itdb_device_get_uuid`, `itdb_device_get_hex_uuid`

**New Rust type:** `device::FlatSysInfo` — a `HashMap<String, String>` newtype with `read`, `write`, `from_bytes`, `to_bytes`, `get`, `set`, `get_uuid`, `get_hex_uuid` methods.

**New `ItunesDb` field:** `pub sysinfo: Option<FlatSysInfo>` — populated by `parse_from_mountpoint`.

**Parity decisions:**

- `FlatSysInfo::from_bytes` splits on `\n`, trims trailing `\r`, finds the first `:` as the key/value separator (key must be non-empty), and strips leading whitespace from the value.  Mirrors the `fgets`/`strchr`/`g_strstrip` loop in `itdb_device_read_sysinfo`.
- `FlatSysInfo::read` loads the flat file and replaces `FirewireGuid` with the `SysInfoExtended` FireWire ID when present, matching `itdb_device_read_sysinfo_extended`'s `g_hash_table_insert` logic.
- The iPhone sync wrappers use `SysInfoExtended.FamilyID` when available,
  falling back to the flat model number otherwise. The extended FireWire ID
  supplies the sync UUID even when the flat SysInfo file is missing.
- `storage_info` and `rpodlib_storage_info` expose filesystem capacity and
  free space in bytes. Windows reports space available to the calling user;
  Unix reports total free space, matching libgpod's platform-specific calls.
  The C ABI leaves outputs untouched on failure.
- `FlatSysInfo::to_bytes` writes one `Key: Value\n` line per entry, mirroring `write_sysinfo_entry`.
- `get_uuid` is a direct lookup of `"FirewireGuid"` — mirrors `g_hash_table_lookup(device->sysinfo, "FirewireGuid")` in `itdb_device_get_uuid`.
- `get_hex_uuid` delegates to the existing `hex_uuid_from_str` (ported in Slice 56), matching `itdb_hex_from_string` (optional `0x` prefix, left-aligned zero-padded 20-byte array).
- `parse_from_mountpoint` now calls `FlatSysInfo::read(mountpoint)` and stores the result in `itdb.sysinfo`, mirroring `itdb_device_set_mountpoint` calling `itdb_device_read_sysinfo`.
- Play Counts binary and plist zero date fields remain zero, so merging them
  does not replace existing track dates. New-format iTunesStats timestamps are
  read as raw seconds. Mountpoint-based play-count merges use the device's
  Preferences timezone, or the host timezone when unavailable, for nonzero Mac
  dates. The standalone parser and merge APIs default to UTC; callers can use
  `merge_playcounts_from_dir_with_timezone` to provide a device offset.
  iTunesDB mountpoint reads and writes also use the device timezone.
- Binary Play Counts validates the full declared record extent before
  allocating or merging, rejecting truncation and impossible counts as
  libgpod does. An empty record list remains valid even when its declared
  header is longer than the file, since libgpod reads no records in that case.
- `parse_from_mountpoint_with_status` returns the parsed database alongside a
  no-source, merged-source, or ancillary-error status. The C counterpart
  `rpodlib_itunesdb_parse_from_mountpoint_with_status` exposes the same status
  and an owned warning string. The existing parse APIs preserve their historical
  behavior of returning the database without reporting the ancillary error;
  callers that need to avoid losing unmerged counts should use the status API
  before a write, since successful writes retire ancillary files.
- Mountpoint iTunesStats imports select the 24-bit layout for shadow database
  version 1 and the 32-bit layout otherwise, as libgpod does. Standalone
  callers can specify the layout with `parse_itunesstats_for_format`; the
  existing auto-detect parser tries a complete 32-bit parse first. The reader
  handles different record sizes and rejects incomplete declared records
  before merging. It requires the complete declared record extent even for the
  last record, a stricter check than libgpod's field-by-field reads.
- Play-count merging retains the track's existing `last_skipped`, because
  libgpod reads but does not apply the ancillary value. iTunesStats exposes
  its raw `skipped` field as `PlayCount::skip_count` for inspection, but
  `merge_itunesstats` and directory imports do not add it to track skip counts;
  they reset the recent skip delta to zero, matching libgpod. Play Counts and
  plist skip counts still merge normally. Counters wrap as libgpod's unsigned
  fields do. Callers merging parsed iTunesStats directly should use
  `merge_itunesstats` rather than the generic `merge_playcounts`.
- Binary Play Counts treats rating `0xffffffff` as libgpod's `-1` sentinel;
  plist ratings of zero or `-1` also mean no rating update. A binary zero
  rating remains a real update. `PlayCount::rating` now uses `Option<i32>` and
  `Track::rating` uses `u32`, matching libgpod's in-memory widths. Rating
  comparisons and the byte-sized `app_rating` backup follow the C conversions;
  iTunesDB stores only the low byte. Existing C byte accessors retain their ABI;
  the new `_u32` accessors expose the full in-memory value. These Rust field
  type changes require source updates for callers that explicitly use `u8`.
- iTunesDB track, playlist, and absolute smart-rule timestamps preserve the
  zero sentinel on read and write, matching libgpod's device-time conversion.
  Mountpoint parsing and writing apply the device timezone to nonzero track,
  playlist, and absolute smart-rule timestamps. Raw-byte parsing and ordinary
  serialization default to UTC; `parse_with_timezone` and
  `serialize_prepared_with_timezone` accept an explicit offset. Compressed
  device staging uses the mountpoint timezone when one is present.
- `ItunesDb::set_mountpoint(Some(path))` also reloads the destination's flat
  SysInfo and extended FireWire ID, including when setting the same path again.
  Clearing the mountpoint retains the current SysInfo, as libgpod does. When
  the destination has no readable flat SysInfo, the Rust store becomes `None`.

**New FFI wrappers:**

| C function | FFI name | Notes |
| --- | --- | --- |
| `itdb_device_read_sysinfo` | `rpodlib_flat_sysinfo_read` | Returns opaque `RpodlibFlatSysInfo*` |
| *(constructor)* | `rpodlib_flat_sysinfo_new` | Empty store |
| `itdb_device_write_sysinfo` | `rpodlib_flat_sysinfo_write` | Returns 1/0 |
| *(destructor)* | `rpodlib_flat_sysinfo_free` | Drops heap allocation |
| `itdb_device_get_sysinfo` | `rpodlib_flat_sysinfo_get` | Caller-owned CString |
| `itdb_device_set_sysinfo` | `rpodlib_flat_sysinfo_set` | NULL value removes field |
| `itdb_device_get_uuid` | `rpodlib_flat_sysinfo_get_uuid` | Caller-owned CString |
| `itdb_device_get_hex_uuid` | `rpodlib_flat_sysinfo_get_hex_uuid` | Writes into caller-owned 20-byte buffer |

**Tests added:** 9 unit tests in `src/device.rs` (parse, ignore-no-colon, strip-whitespace, round-trip, set-None-removes, get-uuid, get-hex-uuid, None-when-absent, None-on-invalid-hex).

**Scope expansion:** Previously out of scope as "Flat sysinfo key/value store — device I/O"; ported as pure file I/O with no external dependencies.

**475 tests passing** after this slice.  Clippy clean.

## Slice 58: iPhone Sync Module (`itdb_iphone.c`, `iphone` Cargo feature)

**Source:** `gtkpod-libgpod/src/itdb_iphone.c` — `itdb_iphone_post_notification`, `itdb_iphone_start_sync`, `itdb_iphone_stop_sync`.

**Not yet ported in this slice:** `itdb_start_sync` / `itdb_stop_sync` from `itdb_itunesdb.c` (the `Itdb_iTunesDB`-level wrappers with `itdb_device_is_iphone_family` check and `iphone_sync_nest_level` tracking); `itdb_init_ipod`.

**New module:** `src/iphone.rs` — gated by `#[cfg(feature = "iphone")]`.

**New Cargo dependencies (optional):**
- `idevice = { git = "https://github.com/jkcoxson/idevice", features = ["afc", "notification_proxy", "usbmuxd"] }` — pure-Rust libimobiledevice replacement.
- `tokio = { version = "1", features = ["rt", "rt-multi-thread"] }` — async runtime for idevice; wrapped with `block_on` at the FFI boundary.

**Parity decisions:**

- `start_sync(uuid)` mirrors `itdb_iphone_start_sync`: connects via usbmuxd by UDID, opens lockdown, starts AFC, opens `/com.apple.itunes.lock_sync`, posts notifications in the same order (`syncWillStart` → `syncLockRequest` → acquire lock → `syncDidStart`), retries exclusive lock 50 times with 200 ms gaps.
- The `idevice` crate does not yet expose `file_lock` as a public API.  The module implements it with raw `AfcOpcode::FileLock` packets via the `AfcClient::send` / `AfcClient::read` low-level API (wire format: `[fd as u64 LE, op as u64 LE]`, matching libimobiledevice's `afc_file_lock`).  `OwnedFileDescriptor::get_inner_afc` (unsafe) extracts the AFC client while keeping the device-side fd open.
- `stop_sync(ctx)` mirrors `itdb_iphone_stop_sync`: removes the two DBTemp files, unlocks and closes the lock fd with raw packets, then posts `syncDidFinish` via a fresh lockdown session (matching the C reconnect).
- `post_notification` opens a fresh lockdown + notification-proxy session per call, matching the C helper's `lockdownd_start_service` + `np_client_new` + `np_post_notification` + `np_client_free` pattern.
- `itdb_start_sync` / `itdb_stop_sync` from `itdb_itunesdb.c` (the higher-level
  wrappers that check `itdb_device_is_iphone_family` and maintain
  `iphone_sync_nest_level`) are **not ported here**.  A future slice should add
  `ItunesDb::start_sync(&mut self) -> Result<Option<IphoneSyncContext>>` and
  `ItunesDb::stop_sync(ctx: IphoneSyncContext) -> Result<()>` under
  `#[cfg(feature = "iphone")]`.  The `is_iphone_family` check maps to
  `DeviceCapabilities::new(generation).is_iphone_family()` (already ported).
  The nest-level guard `iphone_sync_nest_level` needs a `u32` field on `ItunesDb`
  (feature-gated).
- `itdb_init_ipod` (create blank DB + directory tree) is not ported.  It only
  calls `itdb_device_set_sysinfo` (now available via `FlatSysInfo::set` +
  `FlatSysInfo::write`) and `itdb_create_directories` (filesystem scaffolding —
  no libimobiledevice dependency, pure stdlib).
- The `iphone` feature is additive and off by default; the default build has zero new dependencies.

**What remains for a future slice:**

| C function | Status | Notes |
| --- | --- | --- |
| `itdb_start_sync` | not ported | Add `ItunesDb::start_sync` under `iphone` feature; check `is_iphone_family`; support nesting via `iphone_sync_nest_level` field |
| `itdb_stop_sync` | not ported | Add `ItunesDb::stop_sync`; decrement nest level, call `iphone::stop_sync` when level reaches 0 |
| `itdb_init_ipod` | not ported | Pure stdlib; calls `FlatSysInfo::set("ModelNumStr")` + write, creates directory tree; no libimobiledevice needed |

**New FFI wrappers:**

| C function | FFI name | Notes |
| --- | --- | --- |
| `itdb_iphone_start_sync` | `rpodlib_iphone_start_sync` | Returns opaque `RpodlibIphoneSyncCtx*`; blocks via tokio Runtime |
| `itdb_iphone_stop_sync` | `rpodlib_iphone_stop_sync` | Sends finish notification, frees ctx; returns 1/0 |
| *(abort/free)* | `rpodlib_iphone_sync_ctx_free` | Frees ctx without sending syncDidFinish |

**475 tests passing** (default feature set) after this slice.  Clippy clean for both `cargo clippy` and `cargo clippy --features iphone`.

**Scope change:** Previously out of scope as "Device I/O / libimobiledevice (`itdb_iphone.c`)"; now in scope under the `iphone` Cargo feature using `jkcoxson/idevice`.

## Slice 59: `itdb_start_sync`, `itdb_stop_sync`, `itdb_init_ipod`, `itdb_create_directories`

**Source:** `gtkpod-libgpod/src/itdb_itunesdb.c` — `itdb_start_sync`, `itdb_stop_sync` (lines 6294–6357), `itdb_init_ipod` (line 8139), `itdb_create_directories` (line 8347)

**New Rust API:**

- `itunesdb::init_ipod(mountpoint, model_number, ipod_name)` — free function, mirrors `itdb_init_ipod`.
- `ItunesDb::start_sync(&mut self) -> Result<()>` — under `#[cfg(feature = "iphone")]`.
- `ItunesDb::stop_sync(&mut self) -> Result<()>` — under `#[cfg(feature = "iphone")]`.
- `create_directories(mountpoint, sysinfo)` — private helper, mirrors `itdb_create_directories`.

**New `ItunesDb` fields (under `#[cfg(feature = "iphone")]`):**

- `iphone_sync_context: Option<IphoneSyncContext>` — active low-level sync context; `None` on non-iPhone or before first `start_sync`.
- `iphone_sync_nest_level: u32` — nesting depth for paired `start_sync` / `stop_sync` calls.

**Parity decisions:**

- `start_sync`: if `iphone_sync_context` is already `Some`, increment `iphone_sync_nest_level` and return `Ok(())` without re-acquiring the lock.  Mirrors the C `iphone_sync_context != NULL` early-return.  Uses `device_is_iphone_family()` (resolves `ModelNumStr` from flat sysinfo via `resolve_ipod_info`) to decide whether to connect at all — non-iPhone/Touch devices are a silent no-op, matching C's `#ifdef HAVE_LIBIMOBILEDEVICE` guard.  UUID is read from `sysinfo.get_uuid()` (the `FirewireGuid` field populated by `FlatSysInfo::read`).
- `stop_sync`: if `iphone_sync_nest_level > 0`, decrements without touching the session (mirrors the `iphone_sync_nest_level` decrement in C).  If the context is `None` on the final stop, returns an error matching C's `g_warning("Trying to unlock an already unlocked device")` + return FALSE.
- `IphoneSyncContext` cannot be meaningfully cloned (it holds a live device connection).  A panicking `Clone` impl is provided so that `ItunesDb` (which derives `Clone`) compiles; `duplicate()` is documented as a stub matching C's `itdb_duplicate` (which also returned NULL/stub).
- `create_directories`: constructs paths from the mountpoint, using `get_control_dir` to find an existing case-repaired control dir, falling back to `{mountpoint}/iPod_Control` for fresh mounts.  Artwork and Photos directories are created when `caps.supports_artwork()` / `caps.supports_photo()` or when the model resolves to `Unknown` or `Invalid` (covering both Rust's INVALID_IPOD_INFO and UNKNOWN_IPOD_INFO, matching C's `ITDB_IPOD_MODEL_UNKNOWN` check).  Calendar/Contacts/Notes are skipped for iPhone family and shuffle models.  When the model has no music-directory count, filesystem capacity below 20 GiB selects 20 directories and capacity at least 20 GiB selects 50; a failed capacity query defaults to 20.  The SysInfo file is written via `FlatSysInfo::write` when `ModelNumStr` is present.
- `init_ipod`: creates an `ItunesDb::new()`, sets mountpoint, sets `ModelNumStr` via `FlatSysInfo::set`, calls `create_directories`, adds a master playlist named by `ipod_name` (default `"iPod"`) via `set_mpl()` + `add_playlist(_, None)`, writes iTunesDB only when `get_itunesdb_path` returns `None` (idempotent), writes iTunesSD for shuffles or when `model_number` is `None` (idempotent).  `is_2g_shuffle` derived from `DeviceCapabilities::shadow_db_version() == V1`.

**Public re-export:** `init_ipod` is re-exported from `rpodlib::init_ipod`.

**New FFI wrappers:**

| C function | FFI name | Notes |
| --- | --- | --- |
| `itdb_init_ipod` | `rpodlib_init_ipod` | Returns 1/0; NULL args treated as absent |
| `itdb_start_sync` | `rpodlib_itunesdb_start_sync` | `#[cfg(feature = "iphone")]`; Returns 1/0 |
| `itdb_stop_sync` | `rpodlib_itunesdb_stop_sync` | `#[cfg(feature = "iphone")]`; Returns 1/0 |

**Tests added:** 9 unit tests in `src/itunesdb.rs` (`tests` mod): create_control_dir, create_music_and_itunes_dirs, create_music_subdirs, unknown_model_has_artwork_and_photos, unknown_model_has_calendars_contacts_notes, creates_itunesdb, writes_sysinfo_when_model_supplied, idempotent_when_db_exists, device_is_iphone_family_false_by_default (cfg-gated).

**483 tests passing** (default feature set) after this slice.  Clippy clean for both `cargo clippy` and `cargo clippy --features iphone`.

**Completion:** All originally in-scope C functions are now ported.  The "What remains" table from Slice 58 is fully resolved.

## Slice 60: `spl_update_all_inplace`, `spl_update_live_inplace` FFI

**Source:** `gtkpod-libgpod/src/itdb_playlist.c` — `itdb_spl_update_all` (line 956),
`itdb_spl_update_live` (line 980).

**Gap addressed:** The existing `rpodlib_itunesdb_spl_update` wrapper exposes a
read-only evaluation path (returns a `RpodlibTrackList`).  The C `itdb_spl_update_all`
and `itdb_spl_update_live` functions **mutate** each playlist's track-member list
in-place; C callers rely on this side effect.  These two wrappers close that gap.

**New Rust methods (`src/itunesdb.rs`, `impl ItunesDb`):**
- `spl_update_all_inplace(&mut self) -> usize` — collects matching track IDs for
  every smart playlist, then writes them back to each playlist's `track_ids`.
  Returns the count of smart playlists updated.
- `spl_update_live_inplace(&mut self) -> usize` — same, but restricted to playlists
  with `spl_pref.live_update == true`.

**New FFI wrappers (`src/ffi.rs`, `include/rpodlib.h`):**

| C function | FFI name | Return |
| --- | --- | --- |
| `itdb_spl_update_all` | `rpodlib_itunesdb_spl_update_all` | `size_t` (count of updated playlists; 0 on NULL) |
| `itdb_spl_update_live` | `rpodlib_itunesdb_spl_update_live` | `size_t` (count; 0 on NULL) |

**Parity decisions:**
- `spl_update_all_inplace` uses a two-phase approach to avoid borrow-checker
  conflicts: first collect `(playlist_id, new_track_ids)` pairs while borrowing
  `self` immutably (via `spl_update`), then apply mutations in a second pass.
  The C code avoids this by holding raw pointers.
- `spl_update_live_inplace` mirrors the `spl_update2` helper in the C source, which
  skips playlists where `playlist->splpref.liveupdate` is false.
- Existing `rpodlib_itunesdb_spl_update` (single-playlist read-only) is kept
  unchanged; the new mutating wrappers are additive.

**Tests added:**
- `src/itunesdb.rs` (3): `spl_update_all_inplace_populates_all_spls`,
  `spl_update_all_inplace_leaves_normal_playlists_unchanged`,
  `spl_update_live_inplace_only_updates_live_playlists`.
- `src/ffi.rs` (4): `spl_update_all_populates_track_ids`,
  `spl_update_all_null_returns_zero`, `spl_update_live_populates_track_ids_for_live_playlists`,
  `spl_update_live_null_returns_zero`.

**490 tests passing** after this slice.  Clippy clean for both `cargo clippy` and
`cargo clippy --features iphone`.

## Compressed mountpoint writer

The mountpoint writer now stages and installs a signed iTunesCDB and SQLite
companions for devices reporting SQLite support. It reads post-processing SQL
from SysInfoExtended, or from lockdown for iPhone-family devices with the
`iphone` feature, and associates existing ArtworkDB IDs with tracks. Pending
artwork is decoded and staged with the database and thumbnail files. Set
`RPODLIB_GDK_PIXBUF_PATH` and `RPODLIB_GOBJECT_PATH` to trusted library paths;
some installations also need `GDK_PIXBUF_MODULE_FILE` configured. The mutable
`write_to_mountpoint_and_refresh` helper updates track IDs and clears pending
artwork after a successful write. The shared write method leaves the caller's
pending state unchanged.

Library sorting uses ICU with the host locale environment unless
`RPODLIB_GLIB_PATH` names an absolute path to a trusted GLib shared library;
in that case it calls `g_utf8_collate` in the current process locale. ICU and
GLib may produce different ordering for some locales. Installation rolls back ordinary
rename failures, but cannot atomically replace all files across process or
power interruption. The mounted-device test uses a synthetic fixture; real
device and full C-writer differential validation remain outstanding.

The thumbnail builder supports RGB565, RGB555, recursive RGB555, RGB888, I420
and UYVY, subject to the layout restrictions checked by the packers. YUV
padding is black and I420's unused tail is zero-filled; the C writer leaves
these bytes uninitialized. I420 reads the actual source row stride, unlike
the C writer. RGB888 retains libgpod's pixel truncation.
Generated files split at libgpod's size threshold. Existing artwork can be
merged when its database round-trips losslessly. Mounted writes preserve live
thumbnail bytes and reclaim unreferenced storage for supported formats.
Mountpoint writes can replace shared track artwork, retaining the old record
under a surviving track's ID. Ownership can move through chains of referenced
records; stale records are removed only if their owner slot is needed. Duplicate
or missing persistent track IDs, duplicate ArtworkDB ownership, and dangling
artwork references are rejected before installation.
On sparse-artwork devices, pending images with the same album and matching
memory bytes or file path share one new artwork ID. File and memory sources
are kept separate, as in libgpod. Album matching uses the prefix before any
NUL byte, matching libgpod's C-string handling. File paths are compared in
their original representation rather than normalizing `.` components.
When writing a device that lacks sparse artwork support, existing shared
references receive separate artwork IDs and records; the records can continue
to point to the same existing thumbnail bytes.
Removing artwork from a record owner stages an ArtworkDB update even without
new images, moving the record to a surviving shared track or removing the
record when unreferenced. This path does not require the GdkPixbuf bridge.
The same reconciliation runs when an artwork-owning track has been deleted,
and non-sparse devices split shared records on a write without new images.
The C ABI exposes `rpodlib_track_artwork_id` to inspect refreshed IDs after
`rpodlib_itunesdb_write_to_mountpoint_and_refresh`.
Recursive RGB555 also accepts odd square and aligned layouts. For aligned
layouts, its otherwise out-of-bounds C output tail is deterministically zeroed.
I420 supports odd sizes, and UYVY supports odd heights, using libgpod's
overlapping offsets; these layouts can lose color data. Odd-width UYVY remains
unsupported because libgpod's implementation accesses beyond its buffer.
`pack_uyvy_padded_canvas` separately supports an odd logical canvas by
returning even physical dimensions and black padding. It is not automatically
installed for an odd-sized device format, whose expected layout is unknown.
`IthmbBuilder::push_logical_uyvy` and `push_thumb_logical_uyvy` can prepare
such an image when the caller supplies an even physical device format whose
dimensions match the padded canvas. Mountpoint writes can also use an explicit
`ItunesDb::uyvy_logical_sizes` entry, or the C ABI setter
`rpodlib_itunesdb_set_uyvy_logical_size`, to generate it automatically. The
setting is runtime-only and must be reapplied after parsing. The thumbnail
metadata retains the logical image dimensions; automatic discovery does not
infer that mapping.
Pending artwork is also staged with noncompressed iTunesDB writes. Experimental formats remain unsupported,
as they are in libgpod's writer. The C differential tests cover
pixel packers, GdkPixbuf transformations, the iTunesCDB compression envelope
and GLib collation; they do not exercise the full C database writer or device
signatures.

## PhotoDB mountpoint writes

Removing a photo from a non-master album removes its first membership, as in
libgpod; removal from the master removes all album memberships for that photo.
Deleting an album with its photos deduplicates photo identities before removing
memberships across the library. C ABI albums detached and reattached to the
same handle preserve references across writes and photo renumbering, including
when multiple albums are detached and reattached at different times; a removed
photo is never rebound to a different photo by its reused ID. Reattaching an
album with a removed member fails without consuming the owned album or changing
the database. The C ABI can count members, check whether each can be rebound,
remove one member, or prune all stale members before retrying reattachment.
Pruning a detached album with a different PhotoDB handle fails without changing
its members. This also applies
when cleanup fails after the database commits; C borrowed pointers can be
invalidated even when the write returns failure. Rust and C status-returning
write methods distinguish a completed write from a committed write with cleanup
failure; other errors can include an uncertain rollback. The C ABI exposes an
owned copy of the last write error, and cleanup errors identify the affected
thumbnail path. Staging-file and staging-directory cleanup failures are also
reported, with their paths, rather than silently ignored. Post-commit diagnostics
include up to eight thumbnail failures, a count of further failures, and any
staging cleanup failure. A compiled C caller
loads the shared library and exercises initialization, owned albums, statuses,
and error-string ownership. Rust callers can
pass detached albums to `write_to_mountpoint_with_detached_albums` on every
write while they are detached to refresh their members by identity. They can
use `try_add_album` to reject stale members without losing the detached album,
and `prune_detached_album` to remove members no longer present before retrying.
The queued SysInfo and detached-album path is tested with simultaneous committed
thumbnail-cleanup and SysInfo failures, followed by a successful retry.
Rust albums do not retain an originating database marker.

`PhotoDb::parse_from_mountpoint` and `PhotoDb::write_to_mountpoint` support
album and metadata updates and generate pending file, memory or pixbuf thumbnails
using device photo formats and the configured GdkPixbuf bridge. Adding a photo
rejects case-colliding device `Preferences` files instead of choosing an
arbitrary timezone; absent preferences still use the host fallback. The writer
validates existing thumbnail paths and ranges, rejects ambiguous case-colliding
`Photos`, `Thumbs`, and device parent directories before writing, rejects
ambiguous `SysInfoExtended` capability files before format discovery, rejects
ambiguous flat `SysInfo` names when discovering formats without an override,
case-colliding thumbnail names that the write may read or retire, and reports
up to eight thumbnail-name collisions at once,
assigns photo and album IDs,
stages the database, and compacts referenced thumbnail files by streaming a
disk snapshot and live slots to a replacement. It removes the original only
after installing the database and checking that the source still matches the
snapshot. Compaction uses the device format's padded slot size when known;
the recorded image size can be smaller (for example Touch format 3004).
Unlike libgpod's size-based in-place rearrangement, this preserves those padded
slots. Previously referenced thumbnail files with no remaining photos are
retired after the same checks. For device-advertised photo formats the writer
also scans indices 0 through 49 for unreferenced `F<format>_<index>.ithmb`
files, matching libgpod's orphan discovery. Unknown formats, out-of-range
indices, and non-regular files are left untouched. If format discovery fails
on a metadata-only write, only previously referenced files are considered.
Empty on-device thumbnail lists can be written without a thumbnail directory.
Loading a mountpoint with a Photos directory but no database initializes an
empty Photo Library for the first write. A database with neither photos nor
albums gets the same album while retaining parsed format records. Corrupt
existing databases and non-file database entries are rejected; both loading
and installation check case-repaired names without following dangling symlinks,
and reject multiple case-equivalent Photo Database entries.
Device photo format records are added on metadata-only writes as well as when
generating thumbnails; repeated device records retain their multiplicity without
growing on each write, including distinct sizes with the same format ID.
Device records follow device order, with pre-existing extra or conflicting
records retained afterward in their original relative order, including
advertised records with a zero dimension. Pending generation rejects
zero dimensions and conflicting sizes,
including a conflict in any duplicate record for the same format.
Pending thumbnails append to an existing fully referenced, compatible file
when possible; records use the resulting offsets. The writer snapshots that
file and rolls back an append on ordinary installation failure when its
contents still match. If database rollback is uncertain, generated thumbnails
and staging snapshots are retained even if the backup path is no longer visible.
A retained `recovery.txt` records the observed states of the database target,
staged replacement, and backup, maps numbered snapshots to their source paths,
and records append lengths, which appends were attempted, whether each rollback
was restored, failed or uncertain, or not attempted, and generated-file cleanup
outcomes and individual failure reasons, including those omitted from the bounded
write error. When staging cleanup leaves a directory after a PhotoDB or SysInfo
write, the writer also attempts a recovery note identifying whether the commit
was confirmed and recording the remaining files. Notes record the triggering
installation or cleanup failure, with control characters escaped. If staging
cleanup fails after commit, the note also records each thumbnail source cleanup
outcome and failure reason, including failures omitted from the bounded write
error, subject to the note size limit. Snapshot observations include
whether the files still exist after cleanup. Existing case-equivalent notes are
never overwritten or duplicated; note reads repair a single differently cased
name and reject ambiguous case-equivalent names. An independent C selection
model is compared with retained-stage reads and queued detached-album retries
in both byte orders; the real two-name fixture needs a case-sensitive filesystem.
Generated notes are bounded to the public 1 MiB read limit. If details do not
fit, the note explicitly says it was truncated and the writer stops collecting
further thumbnail observations; inspect retained files for omitted details. Newly generated notes include an end marker; its absence can
indicate an interrupted note write. Older notes do not have this marker, and
all notes remain advisory because the files can change after observation. Rust
and C expose the exact end and truncation markers and an ending classifier for
inspecting raw note bytes. Classification does not establish a note's origin or
the current state of retained files. The note's path appears in the write error, and a failure to
write it is reported separately. Failed-write cleanup checks generated and compacted
outputs against their planned bytes before removal and retains changed files
and snapshots. An attempted append may have completed only partially; verify
retained files before recovery. When a file needs compaction, pending slots can be
appended to its staged replacement; the replacement has a new filename and
the retained and new photo references are updated together.
New thumbnail files are split at the libgpod threshold and installed with the
database. If an earlier generated file is partially consumed by an append,
later generated slots fill its remaining capacity before rolling over again.
Pending slots can continue across multiple compatible existing files, including
staged compacted replacements, and repeated appends to one file are combined.
If a generated batch is fully absorbed, later batches can reuse its vacant
filename. Rollover advances through generated buffers without repeatedly
copying the entire remaining tail. The padded rollover integration test also
checks queued SysInfo and detached-album recovery after a retained stage,
compares case-repaired note selection, truncated-note classification and the
retried slot with C models, and on Windows also injects a failed database
installation.
Files referenced only by removed photos are retired instead of being reused as
append targets. Since retirement is staged until the database is installed,
new files can receive different indices from libgpod's in-place orphan cleanup. Power loss may leave trailing unreferenced thumbnail data.
It refuses to replace an existing Photo Database that does not round-trip
losslessly. The matching C ABI functions are
`rpodlib_photodb_parse_from_mountpoint` and
`rpodlib_photodb_write_to_mountpoint`; C callers can add file and memory
photos and set the byte order. C mountpoint accessors can attach a device to an
existing or binary-parsed PhotoDB without changing byte order or queued SysInfo;
callers are responsible for matching the queued information to the device.
Pending photos retain their source times until a successful device write, which
converts them using the destination timezone. A provisional timestamp may lie
outside the 32-bit device range; the destination value is checked at write time.
Failed writes leave the original pending data intact, and explicit edits to
the provisional timestamp are kept.
Tests also cover a committed PhotoDB followed by simultaneous thumbnail cleanup
and SysInfo failures, ensuring the retry does not convert the timestamps twice.
Cloned pending libraries are checked independently against devices with
different timezones, including one blocked by a retained recovery stage.
`Artwork` has a new pending-time bookkeeping field; Rust struct literals that
specify every field need to initialize it, or use `..Artwork::default()`. The
bookkeeping and pending thumbnail sources are in-memory only and do not survive
binary-only PhotoDB serialization. Callers replacing a pending thumbnail by
direct field mutation must clear its pending-time bookkeeping and set the
intended creation date, or remove and re-add the photo. Little-endian and reversed-tag big-endian
PhotoDBs are parsed and serialized. New databases detect byte order from the
device at creation; callers can override it. The upstream big-endian filename
writer uses an uninitialized length, so this port uses the UTF-8 byte length.
The C PhotoDB writer also persists a device's changed `SysInfo` state. Rust
callers can explicitly pass a full `FlatSysInfo` to
`write_to_mountpoint_with_sysinfo_and_status`, or its detached-album variant.
The supplied model and serial drive photo format discovery before the PhotoDB
commit; afterward the writer stages and installs `SysInfo`. The returned status
separates PhotoDB cleanup errors from SysInfo errors, which may themselves follow
a SysInfo commit or an uncertain rollback. A failed SysInfo rollback retains a
backup and recovery note. C callers have
`rpodlib_photodb_write_with_sysinfo_status` and explicit result values for each
combination. `PhotoDbSysInfoQueue` lets Rust callers retain a copied change
across database failures or unconfirmed SysInfo installs; the C handle exposes
equivalent queue and pending-state functions. A confirmed SysInfo install clears
the queue even if PhotoDB or SysInfo cleanup fails. Rust exposes that confirmation
as `sysinfo_committed` alongside any cleanup error. Explicit SysInfo writes do
not alter an existing C queue. This is opt-in: ordinary writes without a queue do not update SysInfo.
A database write failure does not write SysInfo. Before a new write, retained
`.rpodlib-photo-` or `.rpodlib-sysinfo-` staging entries must be inspected and
resolved; the writer does not delete them automatically. Rust callers can list a
read-only snapshot with `pending_recovery_entries`, including each entry's
file type without following links. Discovery and write preflight reject invalid
or case-colliding recovery parents rather than treating them as empty; C callers can use the owned recovery-entries
snapshot API, even with an in-memory PhotoDB created for a
mountpoint whose database is missing. Both APIs can read a current regular
`recovery.txt` as bounded raw bytes; snapshots can be stale and callers must
prevent concurrent changes to the note, the entry, and its parents. If the Photo Database
is missing, a retained PhotoDB stage also prevents initializing an empty library. Callers must prevent concurrent device synchronization. Real-device
validation remains outstanding.

### Upstream libgpod PhotoDB writer differential

`tests/photodb_upstream.rs` exercises the checked-in libgpod revision's
`itdb_photodb_write` through a C runner on Unix. The tests run when
`RPODLIB_UPSTREAM_LIBGPOD` is set. Build libgpod with GdkPixbuf
and libxml support enabled using the build procedure in
`../gtkpod-libgpod/INSTALL_GIT`. The test needs a native C compiler,
`pkg-config`, GLib headers, and an absolute path to the resulting shared
library. Run from `rpodlib` with the GdkPixbuf and matching GObject paths used
by the Rust thumbnail writer. On filesystems without sparse files, allow
512 MB of temporary storage for the rollover fixture.

```sh
RPODLIB_UPSTREAM_LIBGPOD=/path/to/libgpod.so \
RPODLIB_GDK_PIXBUF_PATH=/path/to/libgdk_pixbuf-2.0.so \
RPODLIB_GOBJECT_PATH=/path/to/libgobject-2.0.so \
cargo test --locked --test photodb_upstream -- --nocapture
```

- **Database bytes.** The unpacked upstream `mhba` struct places the slideshow
  song ID and previous-album ID at offsets 56 and 64 on arm64 macOS. Packed
  headers use offsets 52 and 60. Rust now recognizes libgpod's aligned album
  headers by comparing the full previous-album ID sequence at each layout
  offset, then retains the layout through parsing and writing. Fresh PhotoDBs default to
  the packed layout. Rust callers can set `PhotoDb::album_header_layout` to
  write aligned headers. Struct literals that specify all `PhotoDb` fields
  must initialize this field or use `..PhotoDb::default()`. The upstream test
  selects the C layout from `offsetof`, compares the full little-endian file
  byte for byte, and lets libgpod rewrite a database edited by Rust. Rust
  round-trip tests also cover both layouts in big-endian files.
- **Little-endian PhotoDB.** Rust preserves UTF-8 tags 0 and 1 and UTF-16LE
  tag 2 per filename and album name. New thumbnail filenames use tag 2 and
  new album names use tag 1. Rust callers using exhaustive `IpodThumbItem`
  or `PhotoAlbum` literals must initialize `little_endian_filename_tag`
  or `little_endian_name_tag`, respectively. The upstream differential
  checks mixed strings before and after a Rust mountpoint edit, including
  UTF-16LE byte counts and padding. Libgpod reads the same strings and rewrites
  album names as tag 1 and filenames as tag 2. ArtworkDB output continues
  to write UTF-16LE filenames.
- **Big-endian PhotoDB.** The unmodified upstream writer and Rust produce
  identical bytes for metadata-only databases, including Unicode album names.
  The upstream reader also reads Rust's populated files. Type-3 filename
  records have a big-endian byte length and zero padding to a four-byte
  boundary. Rust preserves tags 0 and 1 (UTF-8) and tag 2 (UTF-16BE) in
  filename and album-name records, including after a rename or thumbnail
  compaction. Newly generated thumbnails use tag 1, and new albums use
  tag 0. Rust callers using exhaustive `IpodThumbItem` or `PhotoAlbum`
  literals must initialize `big_endian_filename_tag` or
  `big_endian_name_tag`, respectively. The upstream reader verifies mixed
  filename and album-name encodings before and after a Rust edit. Fixtures
  include non-BMP characters, and the tests check UTF-16BE byte counts and
  padding. The Rust parser checks each string length against its record extent.
- **String terminators and padding.** Both byte orders retain trailing NUL
  code units included in the declared string length, uncounted bytes before
  the declared padding, and explicit padding bytes. Rust keeps these bytes
  separate from decoded names so they do not enter title strings or filesystem
  paths. A no-op rewrite is byte-identical. An edit preserves the explicit bytes
  and recalculates zero fill for alignment. The differential tests exercise the
  unmodified upstream reader before and after a Rust album rename and thumbnail
  compaction in each byte order. Exhaustive Rust struct literals for
  `IpodThumbItem` and `PhotoAlbum` must initialize `filename_tail` and
  `name_tail`, respectively. `PhotoDbStringTail::default()` uses the ordinary
  zero-filled layout without a terminator.
- **Thumbnail and album headers.** Rust keeps the opaque MHNI bytes after
  the dimensions, the aligned MHBA gap before the song ID, and the MHBA bytes
  after the previous-album ID. It retains the original header lengths and
  copies opaque bytes unchanged in either byte order. Compaction updates the
  thumbnail's filename and offset while retaining its MHNI bytes. Album edits
  retain the corresponding MHBA bytes. Layout detection allows nonzero bytes
  in the alignment gap and prefers the packed layout when both previous-ID
  sequences match. Both upstream comparison builds read the modified fixtures
  and zero the opaque header bytes on rewrite. Rust callers using exhaustive
  literals must initialize `mhni_header_padding` on `IpodThumbItem` and
  `mhba_header_padding` on `PhotoAlbum`.
- **Photo and member headers.** Rust keeps the opaque MHII bytes after the
  original image size and the MHIA unknown word and trailing bytes, including
  extended headers. Album edits preserve each member occurrence's bytes even
  when several members refer to the same photo. New members have canonical
  headers. Member metadata follows photo identity through renumbering and
  detached-album reattachment. Direct edits to the public `members` vector
  match repeated photo references in their original occurrence order. Use the
  album APIs to insert or remove duplicate entries while keeping that association.
  The differential fixtures check both byte orders through duplicate
  removal, insertion, renumbering, and reattachment. The upstream reader
  resolves the same member lists, and the upstream writers zero the opaque
  bytes when rewriting. Exhaustive Rust literals must initialize
  `Artwork::mhii_header_padding` and `PhotoAlbum::mhia_headers`.
- **Photo record tails.** Rust preserves the bytes after the declared
  thumbnail containers in each MHII record. The bytes stay with the photo
  through compaction and renumbering. The writer includes the tail in the
  MHII total length and counts only the thumbnail containers. Differential
  fixtures include nonzero and all-zero tails in both byte orders. Libgpod
  reads the fixtures and drops the tails on rewrite. Exhaustive Rust
  `Artwork` literals must initialize `mhii_tail`.
- **Album record tails.** Rust preserves the bytes after the declared
  MHOD name and MHIA member records inside MHBA. The bytes stay with the
  album through renames, membership changes, and detached-album reattachment.
  The MHBA total includes the tail, and the child counts describe the name
  and member records. Libgpod reads both byte orders and drops the tails on
  rewrite. Exhaustive Rust `PhotoAlbum` literals must initialize `mhba_tail`.
- **Database and section headers.** Rust preserves the MHFD format version,
  unknown words, flags, and trailing bytes, along with the reserved bytes in
  each MHSD image, album, and file-format section header. It retains the header
  lengths and recalculates the total lengths, section count, and next ID.
  Both upstream readers accept the retained bytes after a no-op rewrite and
  an album insertion. The upstream writers restore the standard header
  values. Exhaustive Rust `PhotoDb` literals must initialize `header_metadata`
  or use `..PhotoDb::default()`.
- **Section order.** Rust writes the known image, album, and format lists
  in their original positions and copies unknown MHSD sections in full,
  including repeated unknown indexes. Newly needed lists are appended after
  the original sections. A byte-order change requires all sections to be
  understood. Differential fixtures verify byte-identical no-op rewrites
  and preservation after album insertion in both byte orders. Libgpod
  reads the known sections and writes them in standard order on rewrite,
  dropping the unknown sections.
- **Database record tail.** Rust keeps the bytes after the last declared
  MHSD section through the end of the MHFD record. The MHFD total includes
  those bytes and the section count still reflects the written sections.
  The differential fixtures verify byte-identical no-op rewrites and
  preservation after album insertion in both byte orders. Libgpod drops
  the internal tail when rewriting the declared MHFD record.
- **PhotoDB file tail.** Rust writes bytes beyond the declared MHFD extent
  after the updated record. The MHFD total length covers the record alone.
  The differential fixtures verify this in both byte orders. Libgpod
  compares the declared length with the file size and falls back to an
  empty Photo Library when the file has an external tail.
- **List headers.** Rust preserves all bytes after the count in each MHLI,
  MHLA, and MHLF header, including shorter or extended header layouts. The
  writer derives the counts from the current image, album, and file-format
  records. Differential fixtures verify byte-identical no-op rewrites and
  preserve all three headers when an album is inserted in either byte order.
  Libgpod reads the retained bytes and restores standard list headers on
  rewrite.
- **List tails.** Rust keeps the bytes after the declared child records
  in each MHLI, MHLA, and MHLF list, including empty lists. These bytes count
  toward the enclosing section and database lengths. The list count reflects
  the current records. Differential fixtures verify byte-identical no-op
  rewrites and preservation after album insertion in both byte orders.
  Libgpod reads the fixtures and drops the tails on rewrite.
- **File-format headers.** Rust preserves the MHIF unknown word, trailing
  bytes, and declared header length in both byte orders. Metadata follows
  each format ID and image-size pair, with identical records matched in
  occurrence order. When SysInfo introduces a new size for an existing ID,
  the new record uses a standard header and the existing records keep their
  bytes. The unmodified upstream reader accepts both fixtures and its writer
  regenerates standard MHIF headers from the current device formats.
- **Thumbnail containers.** Rust keeps the reserved type-2 MHOD header bytes
  and all bytes between the declared end of its MHNI record and the end of
  the container. These bytes stay with the thumbnail when compaction changes
  its filename. The MHOD total includes the retained tail, and the MHNI total
  covers its own record. The upstream fixtures cover both byte orders.
  Libgpod reads the retained bytes and drops the container tail on rewrite.
  Exhaustive Rust `IpodThumbItem` literals must initialize
  `mhod_container_header_padding` and `mhod_container_tail`.
- **Thumbnail record tails.** Rust keeps the bytes after the declared
  type-3 filename record inside MHNI, independently of any bytes inside the
  filename record or after MHNI. Thumbnail compaction retains those bytes
  and updates the MHNI and enclosing MHOD lengths. The differential fixtures
  include nonzero bytes and all-zero tails in both byte orders. Libgpod reads
  both fixtures and drops the tails on rewrite. Exhaustive Rust
  `IpodThumbItem` literals must initialize `mhni_tail`.
- **Reserved string header bytes.** Rust preserves all 16 unknown and reserved
  bytes in filename and album-name MHOD headers. The bytes are copied at their
  original offsets in either byte order. The writer recalculates understood
  fields such as string length, record length, and alignment padding normally.
  Fixtures give each record a distinct set of reserved bytes and compare them
  after a Rust album rename and thumbnail compaction. The upstream reader
  ignores those bytes, and libgpod zeroes them on rewrite in both comparisons
  (using the filename-length-fixed build for big-endian filenames).
- **Big-endian writer comparison.** The upstream type-3 writer uses an
  uninitialized length before copying filename bytes. To compare populated
  writes, build a second libgpod from a copy of the same source with
  `tests/c_reference/libgpod-be-filename-length.patch` applied, then set
  `RPODLIB_UPSTREAM_LIBGPOD_BE_FIXED` to that shared library in addition to
  the environment above. The patch only initializes the length with
  `strlen`. That build and Rust produce identical populated databases and
  thumbnail files for the single-format fixture. With two formats, libgpod
  prepends the items when reading, so two successive libgpod rewrites reverse
  the filename records and then restore their original order. Rust retains
  their on-disk order through a rewrite. On the tested little-endian host,
  the patched C writer emits UTF-8 tag 1 for filenames and UTF-8 tag 0 for
  album names when rewriting a mixed-encoding database.
- **Rollover.** Both writers start a fresh file at the 256,000,000-byte
  threshold and produce the same thumbnail payload. With an orphan occupying
  the next index, libgpod removes and reuses it before the write. Rust gives the
  new file the following index and retires the orphan after commit.
- **Padded compaction.** For Touch format 3004, libgpod leaves the old file
  and surviving offset in place when its size check uses 6,160-byte records
  against 8,192-byte slots. Rust compacts the live slot, including its padding,
  and updates the database reference.
- **SysInfo.** Both persist changed values and preserve existing bytes on an
  unchanged write. On a case-sensitive filesystem libgpod can create a
  canonical `SysInfo` beside a mixed-case name. Rust updates the existing
  spelling. With a directory at the Photo Database target, libgpod discards
  the database flush error, reports success, and writes SysInfo. Rust returns
  a database error and keeps the change queued. With a directory at the
  SysInfo target, both commit the database and report the SysInfo error.

## Slice 48: DeviceFs Abstraction and iPhone Glue

Added the `DeviceFs` trait abstraction and the iPhone-specific glue that
composes existing ingredients into end-to-end AFC workflows.

**New in `src/device_fs.rs` (pre-existing):**

- `DeviceFs` trait with `LocalFs` (always available) and `AfcFs` (behind
  `iphone` feature) implementations.
- `FsError`, `FsMetadata`, `FsResult` types.

**New in `src/paths.rs` (pre-existing):**

- `*_fs` path helpers (`resolve_path_fs`, `get_path_fs`, `get_control_dir_fs`,
  `get_itunes_dir_fs`, `get_music_dir_fs`, `get_artwork_dir_fs`,
  `get_itunesdb_path_fs`, `musicdirs_number_fs`, etc.) that operate on a
  `&dyn DeviceFs` with case-repair behavior matching libgpod.

**New in `src/itunesdb.rs`:**

- `cp_file_fs(from_file, fs, to_path)` — copies a local file to a device
  path via `DeviceFs::write`; removes the device destination on failure.
- `cp_get_dest_filename_fs(fs, track, mountpoint, filename)` — `DeviceFs`
  analogue of `cp_get_dest_filename`; reuses an existing `ipod_path` or
  generates a fresh `libgpodNNNNNN.ext` under a random `Music/Fnn` directory
  on the device.
- `ItunesDb::cp_track_to_ipod_fs(fs, mountpoint, track_id, filename)` —
  `DeviceFs` analogue of `cp_track_to_ipod`; pushes a local file to the
  device and finalizes the track's `ipod_path` in colon-separated form.
- `ItunesDb::parse_from_device_fs(fs, mountpoint)` (pre-existing) and
  `write_to_device_fs` / `write_compressed_to_device_fs` (pre-existing).
- `ItunesDb::stop_sync_if_active()` — releases the iPhone sync lock if held,
  regardless of device family detection.

**New in `src/artworkdb.rs`:**

- `GeneratedArtwork::install_new_fs(fs, artwork_dir)` — installs fresh
  `.ithmb` files + ArtworkDB onto a `DeviceFs`; removes uploaded files on
  failure.
- `MergedArtwork::install_fs(fs, artwork_dir)` — append-only ArtworkDB
  replace on a `DeviceFs` via `.tmp` sibling rename.
- `merge_existing_artwork_fs(original_database, reserved_names, additions,
  formats, processor, max_file_size)` — merge new artwork into a
  pre-read ArtworkDB byte buffer with caller-supplied reserved filenames,
  for use with `DeviceFs`.

**New in `src/ipod.rs`:**

- `IpodDevice::open_fs(udid)` (requires `iphone` feature) — opens an iPhone
  by UDID: acquires the sync lock via `iphone::start_sync`, opens a second
  AFC service wrapped in `AfcFs`, parses the iTunesDB via
  `parse_from_device_fs`, and holds all three together. Call `close()` or
  drop to release the lock.
- `IpodDevice::sync_artwork_fs(fs, device_root)` — `DeviceFs` variant of
  `sync_artwork`; resolves the artwork directory via `get_artwork_dir_fs`,
  reads the existing ArtworkDB via `fs.read`, and installs via
  `install_fs` / `install_new_fs`.
- `IpodDevice::device_fs()` / `device_root()` accessors.
- `ArtworkSyncReportFs` — string-path variant of `ArtworkSyncReport`.

**New in `src/sqlite.rs`:**

- `install_staged_to_device_fs(staging, fs, device_itunes_dir)` — uploads a
  locally staged companion set (from `create_compressed_device_stage`) to an
  iPhone via `DeviceFs::write` into `iTunes Library.itlp` on the device.
  Removes already-uploaded files on failure.

**Parity decisions:**

- `cp_track_to_ipod_fs` reads the entire local source file into memory
  before writing to the device (`fs.write` takes a full byte slice). For
  very large media files a streaming variant would be preferable, but the
  current `DeviceFs` trait is whole-file oriented.
- `install_staged_to_device_fs` uploads files one at a time without local
  backup/rollback on the device side; the local staging directory remains
  the source of truth for retry.
- `sync_artwork_fs` collects existing thumbnail filenames from both the
  device directory listing and the parsed ArtworkDB records to build the
  reserved-name set, matching the local-path merge behavior.
