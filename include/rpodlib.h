/**
 * rpodlib.h — C API for the rpodlib Rust library.
 *
 * This header covers the ported surface area:
 *   - iPod model/identity lookup (mirrors itdb_device_get_ipod_info and friends)
 *   - Generation-based device capability queries (mirrors itdb_device_supports_*)
 *   - iPod filesystem path helpers (mirrors itdb_get_*)
 *   - Timezone offset reading from the iPod Preferences binary file
 *
 * ## Ownership
 *
 * Functions returning `char *` transfer ownership to the caller.  Free the
 * string with `rpodlib_string_free`.  Passing NULL to `rpodlib_string_free` is
 * a no-op.
 *
 * Functions returning `const RpodlibIpodInfo *` return a borrowed pointer into
 * a static table.  Do NOT pass these pointers to `rpodlib_string_free` or
 * `free`.
 *
 * ## Error handling
 *
 * Functions return NULL / 0 / INT32_MIN on failure (see individual docs).
 * NULL arguments for string parameters are always accepted and treated as
 * "absent".
 */

#pragma once

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

/* -------------------------------------------------------------------------
 * Opaque types
 * ------------------------------------------------------------------------- */

/**
 * Opaque handle for a static iPod model-info entry.
 *
 * Pointers of this type point into an internal static table managed by
 * rpodlib.  Their lifetime is the lifetime of the process; do not free them.
 */
typedef struct RpodlibIpodInfo RpodlibIpodInfo;

/**
 * Opaque handle for a parsed SysInfoExtended property set.
 *
 * Created by rpodlib_sysinfo_parse; freed by rpodlib_sysinfo_free.
 * The caller owns the allocation between those two calls.
 */
typedef struct RpodlibSysInfo RpodlibSysInfo;

/**
 * Opaque handle for a parsed iTunesDB.
 *
 * Created by rpodlib_itunesdb_parse; freed by rpodlib_itunesdb_free.
 * The caller owns the allocation.  All RpodlibTrack and RpodlibPlaylist
 * pointers obtained from this database are borrowed — they are valid only
 * while the owning RpodlibItunesDb is alive.
 */
typedef struct RpodlibItunesDb RpodlibItunesDb;

/**
 * Opaque handle for a single track record borrowed from an RpodlibItunesDb.
 *
 * Do NOT free these pointers.  Their lifetime is the lifetime of the owning
 * RpodlibItunesDb handle.
 */
typedef struct RpodlibTrack RpodlibTrack;

/**
 * Opaque handle for a single playlist record borrowed from an RpodlibItunesDb.
 *
 * Do NOT free these pointers.  Their lifetime is the lifetime of the owning
 * RpodlibItunesDb handle.
 */
typedef struct RpodlibPlaylist RpodlibPlaylist;

/**
 * Opaque handle for an owned sorted list of track pointers.
 *
 * Created by rpodlib_itunesdb_sorted_playlist_tracks; freed by
 * rpodlib_track_list_free.  Track pointers inside the list are borrowed from
 * the originating RpodlibItunesDb; the database must outlive this list.
 */
typedef struct RpodlibTrackList RpodlibTrackList;

/* -------------------------------------------------------------------------
 * SortOrder constants
 *
 * Pass one of these to rpodlib_itunesdb_sorted_playlist_tracks.
 * Mirrors the comp* comparators in itdb_playlist.c.
 * ------------------------------------------------------------------------- */

/** Sort tracks by title (ascending). */
#define RPODLIB_SORT_TITLE                0
/** Sort tracks by album (ascending). */
#define RPODLIB_SORT_ALBUM                1
/** Sort tracks by artist (ascending). */
#define RPODLIB_SORT_ARTIST               2
/** Sort tracks by genre (ascending). */
#define RPODLIB_SORT_GENRE                3
/** Most-recently-added first (highest time_added first). */
#define RPODLIB_SORT_MOST_RECENTLY_ADDED  4
/** Least-recently-added first (lowest time_added first). */
#define RPODLIB_SORT_LEAST_RECENTLY_ADDED 5
/** Most-often-played first (highest play_count first). */
#define RPODLIB_SORT_MOST_OFTEN_PLAYED    6
/** Least-often-played first (lowest play_count first). */
#define RPODLIB_SORT_LEAST_OFTEN_PLAYED   7
/** Most-recently-played first (highest time_played first). */
#define RPODLIB_SORT_MOST_RECENTLY_PLAYED 8
/** Least-recently-played first (lowest time_played first). */
#define RPODLIB_SORT_LEAST_RECENTLY_PLAYED 9
/** Highest-rated first. */
#define RPODLIB_SORT_HIGHEST_RATING       10
/** Lowest-rated first. */
#define RPODLIB_SORT_LOWEST_RATING        11

/* -------------------------------------------------------------------------
 * Play Counts merge source constants
 *
 * Return values from rpodlib_itunesdb_merge_playcounts_from_dir.
 * ------------------------------------------------------------------------- */

/** No Play Counts source was present, or the winning source was empty. */
#define RPODLIB_PLAYCOUNTS_SOURCE_NONE          0
/** Merged the binary "Play Counts" file. */
#define RPODLIB_PLAYCOUNTS_SOURCE_PLAY_COUNTS   1
/** Merged the Shuffle-specific "iTunesStats" file. */
#define RPODLIB_PLAYCOUNTS_SOURCE_ITUNES_STATS  2
/** Merged the XML "PlayCounts.plist" file. */
#define RPODLIB_PLAYCOUNTS_SOURCE_PLIST         3
/** NULL input, invalid path, I/O error, or parse error. */
#define RPODLIB_PLAYCOUNTS_SOURCE_ERROR        -1

/* -------------------------------------------------------------------------
 * Smart playlist helpers
 * ------------------------------------------------------------------------- */

/**
 * Return 1 when action is a libgpod-recognised ItdbSPLAction code, 0
 * otherwise.
 *
 * This mirrors itdb_spl_action_known().  A recognised action can still be
 * invalid for a particular smart-playlist field.
 */
int32_t rpodlib_spl_action_known(uint32_t action);

/* -------------------------------------------------------------------------
 * String memory management
 * ------------------------------------------------------------------------- */

/**
 * Free a string returned by any rpodlib function.
 *
 * Passing NULL is a no-op.  Do not call this on a pointer more than once.
 */
void rpodlib_string_free(char *s);

/* -------------------------------------------------------------------------
 * IpodInfo lookup
 * ------------------------------------------------------------------------- */

/**
 * Look up model info by abbreviated model number.
 *
 * @param model_number  Abbreviated model number, e.g. "A350" or "MA350"
 *                      (leading alphabetic character is stripped, matching
 *                      libgpod's `get_ipod_info_from_model_number`).
 * @return              Pointer into the static info table, or NULL if not
 *                      found.  Do not free.
 */
const RpodlibIpodInfo *rpodlib_ipod_info_from_model_number(const char *model_number);

/**
 * Look up model info from the last three bytes of a serial number string.
 *
 * @param serial  Full iPod serial number string.
 * @return        Pointer into the static info table, or NULL if not found.
 *                Do not free.
 */
const RpodlibIpodInfo *rpodlib_ipod_info_from_serial(const char *serial);

/**
 * Resolve device identity as libgpod's `itdb_device_get_ipod_info` does.
 *
 * Prefers the serial-based lookup (SysInfoExtended serial), then falls back
 * to model-number lookup.  Returns the INVALID_IPOD_INFO sentinel rather than
 * NULL when no identification is possible.
 *
 * @param sysinfo_serial  Serial number from SysInfoExtended, or NULL.
 * @param model_num_str   ModelNumStr from SysInfoExtended, or NULL.
 * @return                Pointer into the static info table.  Never NULL.
 *                        Do not free.
 */
const RpodlibIpodInfo *rpodlib_resolve_ipod_info(const char *sysinfo_serial,
                                                  const char *model_num_str);

/**
 * Return the INVALID_IPOD_INFO sentinel (model == 0, generation == 0).
 * Do not free.
 */
const RpodlibIpodInfo *rpodlib_invalid_ipod_info(void);

/**
 * Return the UNKNOWN_IPOD_INFO sentinel (model == 1, generation == 0).
 * Do not free.
 */
const RpodlibIpodInfo *rpodlib_unknown_ipod_info(void);

/* -------------------------------------------------------------------------
 * IpodInfo field getters
 * ------------------------------------------------------------------------- */

/**
 * Return the abbreviated model number string (e.g. "A350").
 *
 * @param info  Handle from a lookup function, or NULL.
 * @return      Heap-allocated NUL-terminated string.  Free with
 *              rpodlib_string_free.  Returns NULL on NULL input.
 */
char *rpodlib_ipod_info_model_number(const RpodlibIpodInfo *info);

/**
 * Return the device storage capacity in gigabytes.
 *
 * @param info  Handle from a lookup function, or NULL.
 * @return      Capacity, or 0.0 on NULL input.
 */
double rpodlib_ipod_info_capacity_gb(const RpodlibIpodInfo *info);

/**
 * Return the IpodModel discriminant as an int32_t.
 *
 * The value matches libgpod's Itdb_IpodModel enum (ITDB_IPOD_MODEL_*).
 *
 * @param info  Handle from a lookup function, or NULL.
 * @return      Model value, or 0 (ITDB_IPOD_MODEL_INVALID) on NULL input.
 */
int32_t rpodlib_ipod_info_model(const RpodlibIpodInfo *info);

/**
 * Return the IpodGeneration discriminant as an int32_t.
 *
 * The value matches libgpod's Itdb_IpodGeneration enum
 * (ITDB_IPOD_GENERATION_*).
 *
 * @param info  Handle from a lookup function, or NULL.
 * @return      Generation value, or 0 (ITDB_IPOD_GENERATION_UNKNOWN) on NULL.
 */
int32_t rpodlib_ipod_info_generation(const RpodlibIpodInfo *info);

/**
 * Return the number of Fnn music subdirectories for this model.
 *
 * @param info  Handle from a lookup function, or NULL.
 * @return      Directory count, or 0 on NULL input.
 */
uint16_t rpodlib_ipod_info_musicdirs(const RpodlibIpodInfo *info);

/* -------------------------------------------------------------------------
 * SysInfoExtended handle lifecycle
 * ------------------------------------------------------------------------- */

/**
 * Parse a SysInfoExtended XML plist and return an opaque handle.
 *
 * xml must point to len bytes of valid UTF-8 XML; no NUL terminator is
 * required.  Passing NULL for xml or len == 0 returns NULL.  Returns NULL on
 * any parse error.
 *
 * Free the returned handle with rpodlib_sysinfo_free.
 *
 * @param xml  Pointer to XML bytes (need not be NUL-terminated).
 * @param len  Number of bytes in xml.
 * @return     Opaque handle, or NULL on error.
 */
RpodlibSysInfo *rpodlib_sysinfo_parse(const char *xml, size_t len);

/**
 * Free a RpodlibSysInfo handle created by rpodlib_sysinfo_parse.
 *
 * Passing NULL is a no-op.  Do not call this more than once on the same
 * pointer.
 */
void rpodlib_sysinfo_free(RpodlibSysInfo *sysinfo);

/* -------------------------------------------------------------------------
 * SysInfo-aware device capability queries
 *
 * These mirror the rpodlib_generation_* family but accept an optional parsed
 * SysInfoExtended handle.  When sysinfo is non-NULL its data takes precedence
 * over generation-based fallbacks, matching itdb_device_supports_* in
 * libgpod.  Pass NULL for sysinfo to get generation-only answers identical to
 * the rpodlib_generation_* functions.  Unknown generation values return 0.
 * ------------------------------------------------------------------------- */

/** Returns 1 if device supports cover-art, 0 otherwise. */
int rpodlib_device_caps_supports_artwork(int32_t generation,
                                         const RpodlibSysInfo *sysinfo);

/** Returns 1 if device supports photo sync, 0 otherwise. */
int rpodlib_device_caps_supports_photo(int32_t generation,
                                       const RpodlibSysInfo *sysinfo);

/** Returns 1 if device supports chapter images, 0 otherwise. */
int rpodlib_device_caps_supports_chapter_image(int32_t generation,
                                               const RpodlibSysInfo *sysinfo);

/** Returns 1 if device supports video playback, 0 otherwise. */
int rpodlib_device_caps_supports_video(int32_t generation,
                                       const RpodlibSysInfo *sysinfo);

/**
 * Returns 1 if device supports podcasts, 0 otherwise.
 *
 * When sysinfo is non-NULL its PodcastsSupported field takes precedence.
 */
int rpodlib_device_caps_supports_podcast(int32_t generation,
                                         const RpodlibSysInfo *sysinfo);

/**
 * Returns 1 if device supports the SQLite database format, 0 otherwise.
 *
 * When sysinfo is non-NULL its SQLiteDB field takes precedence over the
 * generation fallback.
 */
int rpodlib_device_caps_supports_sqlite(int32_t generation,
                                        const RpodlibSysInfo *sysinfo);

/**
 * Returns 1 if device supports sparse artwork, 0 otherwise.
 *
 * A true SupportsSparseArtwork in sysinfo wins; otherwise the generation
 * fallback may still report support.
 */
int rpodlib_device_caps_supports_sparse_artwork(int32_t generation,
                                                const RpodlibSysInfo *sysinfo);

/** Returns 1 if device is a Shuffle model, 0 otherwise. */
int rpodlib_device_caps_is_shuffle(int32_t generation,
                                   const RpodlibSysInfo *sysinfo);

/**
 * Returns 1 if device belongs to the iPhone/iPod touch/iPad family,
 * 0 otherwise.
 *
 * When sysinfo is non-NULL a FamilyID >= 10000 indicates iPhone-family.
 */
int rpodlib_device_caps_is_iphone_family(int32_t generation,
                                         const RpodlibSysInfo *sysinfo);

/**
 * Return the shadow-DB version as an int32_t libgpod value.
 *
 * 0 = unknown, 1 = v1, 2 = v2.  A non-zero ShadowDBVersion in sysinfo takes
 * precedence; zero falls back by generation.
 */
int32_t rpodlib_device_caps_shadow_db_version(int32_t generation,
                                              const RpodlibSysInfo *sysinfo);

/**
 * Return the checksum type as a libgpod ItdbChecksumType value.
 *
 * -1 = unknown, 0 = none, 1 = hash58, 2 = hash72, 3 = hashAB.  When sysinfo
 * is non-NULL its DBVersion field takes precedence over generation fallback.
 */
int32_t rpodlib_device_caps_checksum_type(int32_t generation,
                                          const RpodlibSysInfo *sysinfo);

/* -------------------------------------------------------------------------
 * Generation-based device capability queries
 *
 * These functions mirror itdb_device_supports_* but derive the answer from
 * the generation value alone (no SysInfoExtended data).  Pass one of the
 * Itdb_IpodGeneration integer values.  Unknown generation values return 0.
 * ------------------------------------------------------------------------- */

/** Returns 1 if generation supports cover-art, 0 otherwise. */
int rpodlib_generation_supports_artwork(int32_t generation);

/** Returns 1 if generation supports photo sync, 0 otherwise. */
int rpodlib_generation_supports_photo(int32_t generation);

/** Returns 1 if generation supports chapter images, 0 otherwise. */
int rpodlib_generation_supports_chapter_image(int32_t generation);

/** Returns 1 if generation supports video playback, 0 otherwise. */
int rpodlib_generation_supports_video(int32_t generation);

/** Returns 1 if generation supports podcasts, 0 otherwise. */
int rpodlib_generation_supports_podcast(int32_t generation);

/** Returns 1 if generation supports the SQLite database format, 0 otherwise. */
int rpodlib_generation_supports_sqlite(int32_t generation);

/** Returns 1 if generation supports sparse artwork, 0 otherwise. */
int rpodlib_generation_supports_sparse_artwork(int32_t generation);

/** Returns 1 if generation is a Shuffle model, 0 otherwise. */
int rpodlib_generation_is_shuffle(int32_t generation);

/** Returns 1 if generation belongs to the iPhone/iPod touch/iPad family. */
int rpodlib_generation_is_iphone_family(int32_t generation);

/**
 * Return the shadow-DB version for a generation as an int32_t libgpod value.
 *
 * 0 = unknown, 1 = v1, 2 = v2.  Returns 0 for unknown generation values.
 */
int32_t rpodlib_generation_shadow_db_version(int32_t generation);

/**
 * Return the generation fallback checksum type as a libgpod ItdbChecksumType
 * value.
 *
 * -1 = unknown, 0 = none, 1 = hash58, 2 = hash72, 3 = hashAB.  Unknown
 * generation values return 0, matching libgpod's no-device fallback.
 */
int32_t rpodlib_generation_checksum_type(int32_t generation);

/* -------------------------------------------------------------------------
 * Path helpers
 *
 * All path functions return heap-allocated NUL-terminated strings or NULL on
 * failure (directory not found, interior NUL in path, or NULL mountpoint).
 * Free return values with rpodlib_string_free.
 * ------------------------------------------------------------------------- */

/** Convert a filesystem-style path to libgpod's colon-separated iPod path. */
char *rpodlib_filename_fs_to_ipod(const char *filename);

/** Convert libgpod's colon-separated iPod path to a filesystem-style path. */
char *rpodlib_filename_ipod_to_fs(const char *ipod_file);

/** Return the iTunes/iPod control directory path under mountpoint. */
char *rpodlib_get_control_dir(const char *mountpoint);

/** Return the iTunes subdirectory under the control directory. */
char *rpodlib_get_itunes_dir(const char *mountpoint);

/** Return the Music subdirectory under the control directory. */
char *rpodlib_get_music_dir(const char *mountpoint);

/** Return the Artwork subdirectory under the control directory. */
char *rpodlib_get_artwork_dir(const char *mountpoint);

/** Return the Photos directory under the mountpoint. */
char *rpodlib_get_photos_dir(const char *mountpoint);

/** Return the Photos/Thumbs directory under the mountpoint. */
char *rpodlib_get_photos_thumb_dir(const char *mountpoint);

/** Return the path to iTunesCDB (preferred) or iTunesDB. */
char *rpodlib_get_itunesdb_path(const char *mountpoint);

/** Return the path to iTunesCDB if it exists. */
char *rpodlib_get_itunescdb_path(const char *mountpoint);

/** Return the path to iTunesSD if it exists. */
char *rpodlib_get_itunessd_path(const char *mountpoint);

/** Return the path to ArtworkDB if it exists. */
char *rpodlib_get_artworkdb_path(const char *mountpoint);

/** Return the path to the Photo Database if it exists. */
char *rpodlib_get_photodb_path(const char *mountpoint);

/**
 * Resolve a filename inside dir using libgpod's case-repair rules.
 *
 * @param dir   Directory path (NUL-terminated).
 * @param file  Filename to look up (NUL-terminated).
 * @return      Resolved path or NULL.  Free with rpodlib_string_free.
 */
char *rpodlib_get_path(const char *dir, const char *file);

/**
 * Count consecutive Fnn entries under the mountpoint's Music directory.
 *
 * Stops at the first missing Fnn entry, matching libgpod's behaviour.
 *
 * @param mountpoint  Path to the iPod mountpoint (NUL-terminated).
 * @return            Number of Fnn directories, or 0 on failure.
 */
uint32_t rpodlib_musicdirs_number_by_mountpoint(const char *mountpoint);

/* -------------------------------------------------------------------------
 * Timezone
 * ------------------------------------------------------------------------- */

/**
 * Read the UTC timezone offset in seconds from an iPod Preferences file.
 *
 * Mirrors itdb_device_set_timezone_info / raw_timezone_to_utc_shift_*g.
 *
 * @param prefs_path  Path to the iPod binary Preferences file.
 * @return            UTC offset in seconds (e.g. +3600 for UTC+1), or
 *                    INT32_MIN when:
 *                    - prefs_path is NULL
 *                    - the file cannot be opened or read
 *                    - the file size is not recognised (not a 4G/5G/6G device)
 *                    - the computed offset is outside the ±12-hour guard range
 *                    The caller is responsible for any host-timezone fallback.
 */
int32_t rpodlib_read_prefs_timezone(const char *prefs_path);

/* -------------------------------------------------------------------------
 * iTunesDB lifecycle
 * ------------------------------------------------------------------------- */

/**
 * Parse an iTunesDB (or compressed iTunesCDB) binary.
 *
 * data must point to len bytes of valid iTunesDB content; no NUL terminator
 * is required.  Returns NULL on any parse error or when data is NULL or
 * len is 0.
 *
 * Free the returned handle with rpodlib_itunesdb_free.
 *
 * @param data  Pointer to raw iTunesDB bytes.
 * @param len   Number of bytes in data.
 * @return      Opaque handle, or NULL on error.
 */
RpodlibItunesDb *rpodlib_itunesdb_parse(const uint8_t *data, size_t len);

/**
 * Create a new empty RpodlibItunesDb with sensible defaults.
 *
 * Mirrors itdb_new(): version 0x13, random id and pid, language 'en'
 * (0x656e), platform 1 (macOS).  No tracks or playlists are added.
 *
 * Free the returned handle with rpodlib_itunesdb_free.
 *
 * @return  Opaque handle for the new database.
 */
RpodlibItunesDb *rpodlib_itunesdb_new(void);

/**
 * Free an RpodlibItunesDb handle created by rpodlib_itunesdb_parse or
 * rpodlib_itunesdb_new.
 *
 * Passing NULL is a no-op.  Do not call this more than once on the same
 * pointer.  All RpodlibTrack and RpodlibPlaylist pointers obtained from
 * this database become invalid after this call.
 */
void rpodlib_itunesdb_free(RpodlibItunesDb *db);

/**
 * Serialize db and write it to path (NUL-terminated).
 *
 * Mirrors itdb_write_file() from itdb_itunesdb.c.
 *
 * @param db    Handle produced by rpodlib_itunesdb_parse or rpodlib_itunesdb_new.
 * @param path  Destination file path (NUL-terminated UTF-8).
 * @return      1 on success, 0 on error (NULL db, NULL path, or I/O failure).
 */
int rpodlib_itunesdb_write_file(const RpodlibItunesDb *db, const char *path);

/**
 * Rename and remove post-write ancillary files under mountpoint.
 *
 * Mirrors itdb_rename_files() from itdb_itunesdb.c:
 * - Renames "Play Counts" -> "Play Counts.bak"
 * - Removes "OTGPlaylistInfo", "iTunesShuffle", "iTunesStats" if present.
 *
 * @param mountpoint  iPod mount point (NUL-terminated UTF-8).
 * @return            1 on success, 0 on error.
 */
int rpodlib_rename_post_write_files(const char *mountpoint);

/**
 * Write an iPod Shuffle (iTunesSD) database file.
 *
 * Mirrors itdb_shuffle_write_file() from itdb_itunesdb.c.
 *
 * @param db            Database handle (read-only).
 * @param path          Destination file path (NUL-terminated UTF-8).
 * @param is_2g_shuffle Non-zero to use the old 24-bit Shuffle 2G format;
 *                      zero for the newer bdhs/hths/hphs format.
 * @return              1 on success, 0 on error.
 */
int rpodlib_itunesdb_write_itunessd_file(const RpodlibItunesDb *db,
                                          const char *path,
                                          int is_2g_shuffle);

/**
 * Write an iPod Shuffle (iTunesSD) database to the mountpoint stored in db.
 *
 * Mirrors itdb_shuffle_write() from itdb_itunesdb.c.
 *
 * @param db            Database handle (read-only); must have mountpoint set.
 * @param is_2g_shuffle Non-zero for old 2G format, zero for new format.
 * @return              1 on success, 0 on error.
 */
int rpodlib_itunesdb_write_shuffle_to_mountpoint(const RpodlibItunesDb *db,
                                                  int is_2g_shuffle);

/**
 * Discover and merge an on-device Play Counts file into db.
 *
 * Mirrors playcounts_init() from itdb_itunesdb.c over an already-resolved
 * iTunes directory.  Search priority is "Play Counts", then "iTunesStats",
 * then "PlayCounts.plist"; path lookup uses libgpod-style case repair.
 *
 * @param db          Mutable database handle.
 * @param itunes_dir  Directory containing iTunesDB ancillary files.
 * @return            One of RPODLIB_PLAYCOUNTS_SOURCE_*.
 */
int32_t rpodlib_itunesdb_merge_playcounts_from_dir(RpodlibItunesDb *db,
                                                   const char *itunes_dir);

/* -------------------------------------------------------------------------
 * ItunesDb accessors
 * ------------------------------------------------------------------------- */

/** Return the number of tracks in the database.  Returns 0 on NULL db. */
size_t rpodlib_itunesdb_track_count(const RpodlibItunesDb *db);

/**
 * Return the number of tracks whose media files are not yet transferred.
 *
 * Mirrors itdb_tracks_number_nontransferred. Returns 0 on NULL db.
 */
size_t rpodlib_itunesdb_nontransferred_track_count(const RpodlibItunesDb *db);

/**
 * Remove the track with the given id from the database's track list.
 *
 * Mirrors itdb_track_unlink(): the track is removed from itdb->tracks but
 * playlist membership is NOT updated — any playlists that referenced this
 * track ID will contain dangling references after this call.  The caller is
 * responsible for cleaning them up if needed.
 *
 * Returns 1 if the track was found and removed, 0 otherwise (including when
 * db is NULL).
 */
int rpodlib_itunesdb_unlink_track(RpodlibItunesDb *db, uint32_t id);

/**
 * Finalize a copied media file and update the track with track_id.
 *
 * Mirrors itdb_cp_finalize() for an existing track.  The copied destination
 * must exist below mountpoint.  On success the track's transferred flag,
 * byte size, filetype marker, and iPod path are updated.
 *
 * Returns 1 on success, 0 on NULL input, missing track, or I/O failure.
 */
int rpodlib_itunesdb_track_finalize_copy(RpodlibItunesDb *db,
                                         uint32_t track_id,
                                         const char *mountpoint,
                                         const char *dest_filename);

/**
 * Return a borrowed pointer to the track at idx, or NULL if out of bounds.
 *
 * The returned pointer is valid until rpodlib_itunesdb_free is called.
 * Do NOT free it.
 */
const RpodlibTrack *rpodlib_itunesdb_track_at(const RpodlibItunesDb *db, size_t idx);

/**
 * Return a borrowed pointer to the first track with the given id, or NULL.
 *
 * Mirrors itdb_track_by_id (O(n) linear scan).  Do NOT free the pointer.
 */
const RpodlibTrack *rpodlib_itunesdb_track_by_id(const RpodlibItunesDb *db, uint32_t id);

/**
 * Choose a destination filename for copying a media file to an iPod mount.
 *
 * Mirrors itdb_cp_get_dest_filename(), except mountpoint is required because
 * rpodlib does not currently store a mutable device mountpoint on ItunesDb.
 * When track is non-NULL and its ipod_path already resolves below mountpoint,
 * that existing path is returned.
 *
 * @param track       Optional borrowed track pointer, or NULL.
 * @param mountpoint  iPod mount point (NUL-terminated UTF-8).
 * @param filename    Source filename (NUL-terminated UTF-8).
 * @return            Heap-allocated destination path, or NULL on error.
 *                    Free with rpodlib_string_free.
 */
char *rpodlib_itunesdb_cp_get_dest_filename(const RpodlibTrack *track,
                                            const char *mountpoint,
                                            const char *filename);

/**
 * Copy a media file to its chosen iPod destination.
 *
 * Mirrors itdb_cp(): creates or truncates to_file, streams bytes from
 * from_file, and removes to_file on any copy failure.
 *
 * @param from_file  Source file path (NUL-terminated UTF-8).
 * @param to_file    Destination file path (NUL-terminated UTF-8).
 * @return           1 on success, 0 on NULL input or I/O failure.
 */
int rpodlib_cp(const char *from_file, const char *to_file);

/** Return the number of playlists in the database.  Returns 0 on NULL db. */
size_t rpodlib_itunesdb_playlist_count(const RpodlibItunesDb *db);

/**
 * Return a borrowed pointer to the playlist at idx, or NULL if out of bounds.
 *
 * The returned pointer is valid until rpodlib_itunesdb_free is called.
 * Do NOT free it.
 */
const RpodlibPlaylist *rpodlib_itunesdb_playlist_at(const RpodlibItunesDb *db, size_t idx);

/**
 * Return the number of private mhsd type-5 playlists in the database.
 *
 * These mirror libgpod's private mhsd5_playlists list and are not included
 * in rpodlib_itunesdb_playlist_count. Returns 0 on NULL db.
 */
size_t rpodlib_itunesdb_mhsd5_playlist_count(const RpodlibItunesDb *db);

/**
 * Return a borrowed pointer to the private mhsd type-5 playlist at idx, or NULL.
 *
 * The returned pointer is valid until rpodlib_itunesdb_free is called.
 * Do NOT free it.
 */
const RpodlibPlaylist *rpodlib_itunesdb_mhsd5_playlist_at(
    const RpodlibItunesDb *db,
    size_t idx);

/**
 * Return a borrowed pointer to the first playlist with id, or NULL.
 *
 * Mirrors itdb_playlist_by_id.  Do NOT free the returned pointer.
 */
const RpodlibPlaylist *rpodlib_itunesdb_playlist_by_id(const RpodlibItunesDb *db, uint64_t id);

/**
 * Return a borrowed pointer to the first playlist whose name exactly matches,
 * or NULL.
 *
 * Mirrors itdb_playlist_by_name.  Do NOT free the returned pointer.
 */
const RpodlibPlaylist *rpodlib_itunesdb_playlist_by_name(
    const RpodlibItunesDb *db,
    const char *name);

/**
 * Return the master playlist (index 0 and marked master), or NULL.
 *
 * Mirrors itdb_playlist_mpl.  Do NOT free the returned pointer.
 */
const RpodlibPlaylist *rpodlib_itunesdb_master_playlist(const RpodlibItunesDb *db);

/**
 * Return the Podcasts playlist, or NULL.
 *
 * Mirrors itdb_playlist_podcasts.  Do NOT free the returned pointer.
 */
const RpodlibPlaylist *rpodlib_itunesdb_podcasts_playlist(const RpodlibItunesDb *db);

/**
 * Count non-master playlists containing track_id.
 *
 * Mirrors itdb_playlist_contain_track_number.
 */
size_t rpodlib_itunesdb_track_playlist_count(const RpodlibItunesDb *db, uint32_t track_id);

/**
 * Return 1 when every track in playlist is an audiobook, 0 otherwise.
 *
 * Mirrors itdb_playlist_is_audiobooks.
 */
int rpodlib_itunesdb_playlist_is_audiobooks(
    const RpodlibItunesDb *db,
    const RpodlibPlaylist *playlist);

/**
 * Set the master-playlist flag on the playlist with id.
 *
 * Returns 1 on success, 0 when no playlist with that ID exists or db is NULL.
 * Mirrors itdb_playlist_set_mpl() applied via DB lookup.
 */
int rpodlib_itunesdb_set_playlist_mpl(RpodlibItunesDb *db, uint64_t id);

/**
 * Set the Podcasts-playlist flag on the playlist with id.
 *
 * Returns 1 on success, 0 when no playlist with that ID exists or db is NULL.
 * Mirrors itdb_playlist_set_podcasts() applied via DB lookup.
 */
int rpodlib_itunesdb_set_playlist_podcasts(RpodlibItunesDb *db, uint64_t id);

/**
 * Remove the playlist with id from the database.
 *
 * Returns 1 when a playlist was removed, 0 when no playlist with that ID
 * exists or db is NULL.  Mirrors both itdb_playlist_remove() and
 * itdb_playlist_unlink() — in Rust ownership transfer unifies both C
 * functions; the playlist is dropped after this call.
 */
int rpodlib_itunesdb_remove_playlist(RpodlibItunesDb *db, uint64_t id);

/**
 * Move the playlist with id to new_pos in the normal playlist list.
 *
 * Returns 1 on success, 0 when no playlist with that ID exists or db is NULL.
 * Pass SIZE_MAX for new_pos to move to the end.
 * Mirrors itdb_playlist_move() in itdb_playlist.c.
 */
int rpodlib_itunesdb_move_playlist(RpodlibItunesDb *db, uint64_t id, size_t new_pos);

/* -------------------------------------------------------------------------
 * Sorted playlist tracks
 * ------------------------------------------------------------------------- */

/**
 * Return an owned sorted list of tracks from a playlist.
 *
 * playlist_idx is the index of the target playlist within db.
 * sort_order is one of the RPODLIB_SORT_* constants.
 *
 * Returns NULL if db is NULL, playlist_idx is out of bounds, or sort_order
 * is unrecognised.
 *
 * Track pointers inside the returned list are borrowed from db.  The
 * database must remain alive until rpodlib_track_list_free is called.
 * Free the list with rpodlib_track_list_free.
 *
 * Mirrors the comp* comparators and itdb_spl_update ordering in
 * itdb_playlist.c.
 */
RpodlibTrackList *rpodlib_itunesdb_sorted_playlist_tracks(
    const RpodlibItunesDb *db,
    size_t playlist_idx,
    int sort_order);

/** Return the number of tracks in the sorted list.  Returns 0 on NULL. */
size_t rpodlib_track_list_count(const RpodlibTrackList *list);

/**
 * Return the track pointer at idx within the sorted list, or NULL if out of
 * bounds.  Do NOT free the returned pointer.
 */
const RpodlibTrack *rpodlib_track_list_at(const RpodlibTrackList *list, size_t idx);

/**
 * Free a track list created by rpodlib_itunesdb_sorted_playlist_tracks.
 * Passing NULL is a no-op.
 */
void rpodlib_track_list_free(RpodlibTrackList *list);

/* -------------------------------------------------------------------------
 * Track field accessors
 *
 * All functions return 0 / NULL when track is NULL.
 * Functions returning char * transfer ownership; free with rpodlib_string_free.
 * ------------------------------------------------------------------------- */

/** Return the iPod-internal track ID. */
uint32_t rpodlib_track_id(const RpodlibTrack *track);

/** Return the title, or NULL if absent.  Free with rpodlib_string_free. */
char *rpodlib_track_title(const RpodlibTrack *track);

/** Return the artist, or NULL if absent.  Free with rpodlib_string_free. */
char *rpodlib_track_artist(const RpodlibTrack *track);

/** Return the album, or NULL if absent.  Free with rpodlib_string_free. */
char *rpodlib_track_album(const RpodlibTrack *track);

/** Return the album artist, or NULL if absent.  Free with rpodlib_string_free. */
char *rpodlib_track_album_artist(const RpodlibTrack *track);

/** Return the composer, or NULL if absent.  Free with rpodlib_string_free. */
char *rpodlib_track_composer(const RpodlibTrack *track);

/** Return the genre, or NULL if absent.  Free with rpodlib_string_free. */
char *rpodlib_track_genre(const RpodlibTrack *track);

/**
 * Return the iPod filesystem path (colon-separated), or NULL if absent.
 * Free with rpodlib_string_free.
 */
char *rpodlib_track_ipod_path(const RpodlibTrack *track);

/**
 * Return the resolved filesystem path for this track below mountpoint.
 *
 * Mirrors itdb_filename_on_ipod. The returned path must already exist.
 * Free with rpodlib_string_free.
 */
char *rpodlib_track_filename_on_ipod(const RpodlibTrack *track, const char *mountpoint);

/** Return the track duration in milliseconds. */
uint32_t rpodlib_track_duration_ms(const RpodlibTrack *track);

/** Return the cumulative play count. */
uint32_t rpodlib_track_play_count(const RpodlibTrack *track);

/** Return plays added by the most recent Play Counts merge. */
uint32_t rpodlib_track_recent_play_count(const RpodlibTrack *track);

/** Return skips added by the most recent Play Counts merge. */
uint32_t rpodlib_track_recent_skip_count(const RpodlibTrack *track);

/** Return the Unix timestamp (seconds) when the track was added. */
int64_t rpodlib_track_time_added(const RpodlibTrack *track);

/** Return the Unix timestamp (seconds) of the most recent play. */
int64_t rpodlib_track_time_played(const RpodlibTrack *track);

/** Return the user rating (0–100). */
uint8_t rpodlib_track_rating(const RpodlibTrack *track);

/** Return the release year. */
uint32_t rpodlib_track_year(const RpodlibTrack *track);

/** Return the bitrate in kbps. */
uint32_t rpodlib_track_bitrate(const RpodlibTrack *track);

/** Return the track number within its album. */
uint32_t rpodlib_track_track_number(const RpodlibTrack *track);

/** Return 1 if the track's media file is already transferred, 0 otherwise. */
int rpodlib_track_transferred(const RpodlibTrack *track);

/* -------------------------------------------------------------------------
 * Playlist field accessors
 *
 * All functions return 0 / NULL when playlist is NULL.
 * Functions returning char * transfer ownership; free with rpodlib_string_free.
 * ------------------------------------------------------------------------- */

/** Return the playlist ID. */
uint64_t rpodlib_playlist_id(const RpodlibPlaylist *playlist);

/** Return the playlist name.  Free with rpodlib_string_free. */
char *rpodlib_playlist_name(const RpodlibPlaylist *playlist);

/** Return 1 if this is the master playlist (contains all tracks), 0 otherwise. */
int rpodlib_playlist_is_master(const RpodlibPlaylist *playlist);

/** Return 1 if this is the special Podcasts playlist, 0 otherwise. */
int rpodlib_playlist_is_podcast(const RpodlibPlaylist *playlist);

/**
 * Return 1 if this is the master playlist (contains all tracks), 0 otherwise.
 *
 * Mirrors itdb_playlist_is_mpl().  Alias for rpodlib_playlist_is_master.
 */
int rpodlib_playlist_is_mpl(const RpodlibPlaylist *playlist);

/**
 * Return 1 if this is the special Podcasts playlist, 0 otherwise.
 *
 * Mirrors itdb_playlist_is_podcasts().  Alias for rpodlib_playlist_is_podcast.
 */
int rpodlib_playlist_is_podcasts(const RpodlibPlaylist *playlist);

/**
 * Return the mhsd type-5 playlist subtype.
 *
 * Returns -1 when playlist is NULL or is not from the private type-5 list.
 */
int32_t rpodlib_playlist_mhsd5_type(const RpodlibPlaylist *playlist);

/** Return the number of track IDs in the playlist. */
size_t rpodlib_playlist_track_count(const RpodlibPlaylist *playlist);

/**
 * Return the track ID at idx within the playlist's track-ID list.
 *
 * Returns 0 when playlist is NULL or idx is out of bounds.
 * Note: 0 is not a valid track ID in libgpod, so this unambiguously signals
 * an absent entry.
 */
uint32_t rpodlib_playlist_track_id_at(const RpodlibPlaylist *playlist, size_t idx);

/* -------------------------------------------------------------------------
 * Time conversion helpers
 *
 * Mirrors itdb_time_get_mac_time / itdb_time_mac_to_host / itdb_time_host_to_mac.
 * Since libgpod 0.6 the "mac time" and "host time" representations are both
 * plain Unix timestamps (seconds since 1970-01-01), so mac_to_host and
 * host_to_mac are identity no-ops kept for API compatibility.
 * ------------------------------------------------------------------------- */

/**
 * Return the current time as a Unix timestamp (seconds since 1970-01-01).
 *
 * Mirrors itdb_time_get_mac_time().  Equivalent to time(NULL).
 */
int64_t rpodlib_time_get_mac_time(void);

/**
 * Convert a libgpod timestamp to a host timestamp.  Identity no-op.
 *
 * Mirrors itdb_time_mac_to_host() (deprecated in libgpod).
 */
int64_t rpodlib_time_mac_to_host(int64_t t);

/**
 * Convert a host timestamp to a libgpod timestamp.  Identity no-op.
 *
 * Mirrors itdb_time_host_to_mac() (deprecated in libgpod).
 */
int64_t rpodlib_time_host_to_mac(int64_t t);

/* -------------------------------------------------------------------------
 * ItunesDb mountpoint, music-directory count, and database duplication
 * ------------------------------------------------------------------------- */

/**
 * Set the host-filesystem mountpoint on db and reset the cached music-dir count.
 *
 * Mirrors itdb_set_mountpoint().  Passing NULL for mountpoint clears the path.
 *
 * @param db         Handle produced by rpodlib_itunesdb_parse or
 *                   rpodlib_itunesdb_new.  NULL is a no-op.
 * @param mountpoint NUL-terminated UTF-8 path, or NULL to clear.
 */
void rpodlib_itunesdb_set_mountpoint(RpodlibItunesDb *db, const char *mountpoint);

/**
 * Return the current mountpoint of db, or NULL when none is set.
 *
 * The returned string is a fresh copy; free with rpodlib_string_free.
 * Mirrors itdb_get_mountpoint().
 *
 * @param db  Handle produced by rpodlib_itunesdb_parse or rpodlib_itunesdb_new.
 * @return    Owned UTF-8 string (free with rpodlib_string_free), or NULL.
 */
char *rpodlib_itunesdb_get_mountpoint(const RpodlibItunesDb *db);

/**
 * Return the number of Fnn music directories under the iPod mountpoint.
 *
 * Mirrors itdb_musicdirs_number().  Returns 0 when db is NULL or no
 * mountpoint is set.
 */
int32_t rpodlib_itunesdb_musicdirs_number(const RpodlibItunesDb *db);

/**
 * Return a deep clone of db as a new heap-allocated handle.
 *
 * Mirrors itdb_duplicate() (which is a stub returning NULL in the C library).
 * Free the returned handle with rpodlib_itunesdb_free.  Returns NULL on NULL
 * input.
 *
 * @param db  Handle to clone.  NULL returns NULL.
 * @return    New independent handle, or NULL on failure.
 */
RpodlibItunesDb *rpodlib_itunesdb_duplicate(const RpodlibItunesDb *db);

#ifdef __cplusplus
}
#endif
