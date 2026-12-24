/**
 * rpodlib.h — C API for the rpodlib Rust library.
 *
 * This header covers the ported surface area:
 *   - iPod model/identity lookup (mirrors itdb_device_get_ipod_info and friends)
 *   - Generation-based device capability queries (mirrors itdb_device_supports_*)
 *   - iPod filesystem path helpers (mirrors itdb_get_*)
 *   - Timezone offset reading from the iPod Preferences binary file
 *   - Bounded image metadata and iTunesDB checksum helpers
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

/** Owned flat SysInfo key/value store; free with rpodlib_flat_sysinfo_free. */
typedef struct RpodlibFlatSysInfo RpodlibFlatSysInfo;

/** Owned snapshot of retained PhotoDB or SysInfo recovery entries. */
typedef struct RpodlibPhotoDbRecoveryEntries RpodlibPhotoDbRecoveryEntries;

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

/**
 * Opaque handle for a Track that has been constructed but not yet inserted
 * into any database.
 *
 * Created by rpodlib_track_new; freed by rpodlib_track_free, or ownership
 * transferred (and pointer invalidated) by rpodlib_itunesdb_add_track.
 * Do NOT free after rpodlib_itunesdb_add_track returns.
 */
typedef struct RpodlibOwnedTrack RpodlibOwnedTrack;

/**
 * Opaque handle for a Playlist that has been constructed but not yet inserted
 * into any database.
 *
 * Created by rpodlib_playlist_new or rpodlib_playlist_duplicate; freed by
 * rpodlib_playlist_free, or ownership transferred (and pointer invalidated)
 * by rpodlib_itunesdb_playlist_add.
 * Do NOT free after rpodlib_itunesdb_playlist_add returns.
 */
typedef struct RpodlibOwnedPlaylist RpodlibOwnedPlaylist;

/**
 * Parsed mhni image-item metadata.
 *
 * Filled by rpodlib_ipod_image_from_mhni.  The format_* fields mirror the
 * resolved Itdb_ArtworkFormat; offset/size/width/height/padding mirror the
 * Itdb_Thumb_Ipod_Item values from the mhni record.
 */
typedef struct RpodlibIpodImageItem {
    int32_t format_id;
    int32_t format_width;
    int32_t format_height;
    int32_t thumb_format;
    int32_t padding;
    int32_t crop;
    int32_t rotation;
    uint8_t back_color[4];
    int32_t display_width;
    int32_t interlaced;
    int32_t color_adjustment;
    double gamma;
    int32_t associated_format;
    int32_t row_bytes_alignment;
    uint32_t offset;
    uint32_t size;
    int16_t width;
    int16_t height;
    int16_t horizontal_padding;
    int16_t vertical_padding;
} RpodlibIpodImageItem;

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
 * Return the human-readable model name for an IpodModel discriminant.
 *
 * Mirrors itdb_info_get_ipod_model_name_string() from itdb_device.c.
 * The returned string is heap-allocated; free with rpodlib_string_free.
 * Returns NULL for unrecognised discriminants.
 *
 * @param model  IpodModel discriminant (libgpod Itdb_IpodModel value).
 * @return       Heap-allocated name string, or NULL.
 */
char *rpodlib_ipod_info_model_name_string(int32_t model);

/**
 * Return the human-readable generation name for an IpodGeneration discriminant.
 *
 * Mirrors itdb_info_get_ipod_generation_string() from itdb_device.c.
 * The returned string is heap-allocated; free with rpodlib_string_free.
 * Returns NULL for unrecognised discriminants.
 *
 * @param generation  IpodGeneration discriminant (libgpod Itdb_IpodGeneration value).
 * @return            Heap-allocated name string, or NULL.
 */
char *rpodlib_ipod_info_generation_name_string(int32_t generation);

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
 * SysInfo property accessors
 *
 * These mirror itdb_sysinfo_properties_get_* from itdb_sysinfo_extended_parser.c.
 * String-returning functions return a heap-allocated copy; free with
 * rpodlib_string_free.  NULL input always returns NULL / 0.
 * -------------------------------------------------------------------------*/

/**
 * Returns the iPod serial number from sysinfo, or NULL.
 * Free the returned string with rpodlib_string_free.
 */
char *rpodlib_sysinfo_serial_number(const RpodlibSysInfo *sysinfo);

/**
 * Returns the iPod FireWire / device GUID from sysinfo, or NULL.
 * Also set on USB iPods; needed for Classic/Nano Video DB checksums.
 * Free the returned string with rpodlib_string_free.
 */
char *rpodlib_sysinfo_firewire_id(const RpodlibSysInfo *sysinfo);

/**
 * Returns the iPod firmware version string (VisibleBuildID) from sysinfo,
 * or NULL.  Free the returned string with rpodlib_string_free.
 */
char *rpodlib_sysinfo_firmware_version(const RpodlibSysInfo *sysinfo);

/**
 * Returns the FamilyID integer from sysinfo, or 0 on NULL input.
 */
int32_t rpodlib_sysinfo_family_id(const RpodlibSysInfo *sysinfo);

/**
 * Returns the DBVersion integer from sysinfo, or 0 on NULL input.
 */
int32_t rpodlib_sysinfo_db_version(const RpodlibSysInfo *sysinfo);

/**
 * Returns the shadow DB version integer from sysinfo, or 0 on NULL input.
 *
 * Unlike rpodlib_device_caps_shadow_db_version this is a direct field read
 * with no generation fallback.
 */
int32_t rpodlib_sysinfo_shadow_db_version(const RpodlibSysInfo *sysinfo);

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
 * Image metadata and checksum helpers
 * ------------------------------------------------------------------------- */

/**
 * Return G_LITTLE_ENDIAN (1234) or G_BIG_ENDIAN (4321) for a libgpod
 * ItdbThumbFormat value. Returns -1 for invalid formats.
 */
int32_t rpodlib_thumb_format_byte_order(int32_t thumb_format);

/**
 * Return 1 if thumb_format is one of libgpod's rotated _90 formats,
 * 0 otherwise. Invalid formats return 0.
 */
int32_t rpodlib_thumb_format_is_rotated(int32_t thumb_format);

/**
 * Parse one mhni record into image item metadata.
 *
 * byte_order must be 1234 (G_LITTLE_ENDIAN) or 4321 (G_BIG_ENDIAN).
 * sysinfo may be NULL; when present its image format lists take precedence
 * over generation fallbacks.
 *
 * Returns 1 when out_item is filled, 0 when the mhni record is valid but its
 * format ID is unknown, and -1 on NULL input, invalid generation/byte-order,
 * or parse failure.
 */
int32_t rpodlib_ipod_image_from_mhni(int32_t generation,
                                     const RpodlibSysInfo *sysinfo,
                                     const uint8_t *mhni,
                                     size_t len,
                                     int32_t byte_order,
                                     RpodlibIpodImageItem *out_item);

/**
 * Compute a hash58 HMAC-SHA1 digest for already-normalized iTunesDB data.
 * out_digest20 must point to 20 writable bytes. Returns 1 on success, 0 on
 * invalid input.
 */
int32_t rpodlib_hash58_checksum(const char *firewire_id_hex,
                                const uint8_t *data,
                                size_t len,
                                uint8_t *out_digest20);

/**
 * Apply libgpod hash58 header mutation and checksum writing to an iTunesDB
 * buffer. out_digest20 may be NULL; when non-NULL it receives the 20-byte
 * digest. Returns 1 on success, 0 on invalid input.
 */
int32_t rpodlib_write_hash58(uint8_t *data,
                             size_t len,
                             const char *firewire_id_hex,
                             uint8_t *out_digest20);

/**
 * Compute the normalized iTunesDB SHA-1 input used by hash72 signatures.
 * out_digest20 must point to 20 writable bytes. Returns 1 on success, 0 on
 * invalid input.
 */
int32_t rpodlib_hash72_itunesdb_sha1(const uint8_t *data,
                                     size_t len,
                                     uint8_t *out_digest20);

/**
 * Extract and persist the hash72 signing key from an iTunesDB buffer.
 * uuid20 must point to exactly 20 bytes of binary UUID.
 * hash_info_path is the path where the HashInfo file will be written.
 * Returns 1 on success, 0 on invalid input or I/O failure.
 */
int32_t rpodlib_hash72_extract_hash_info(const uint8_t *data,
                                         size_t len,
                                         const uint8_t *uuid20,
                                         const char *hash_info_path);

/**
 * Compute and write a hash72 signature into an iTunesDB buffer.
 * uuid20 must point to exactly 20 bytes of binary UUID.
 * hash_info_path is the path to the HashInfo file.
 * out_sig46 may be NULL; when non-NULL it receives the 46-byte signature.
 * Returns 1 on success, 0 on invalid input or I/O failure.
 */
int32_t rpodlib_hash72_write_hash(uint8_t *data,
                                  size_t len,
                                  const uint8_t *uuid20,
                                  const char *hash_info_path,
                                  uint8_t *out_sig46);

/**
 * Compute the normalized iTunesDB SHA-1 input used by hashAB signatures.
 * out_digest20 must point to 20 writable bytes. Returns 1 on success, 0 on
 * invalid input.
 */
int32_t rpodlib_hashab_itunesdb_sha1(const uint8_t *data,
                                     size_t len,
                                     uint8_t *out_digest20);

/**
 * Recover the 23-byte random component from a 57-byte hashAB signature.
 * Direct reconstruction of libhashab's get_random_bytes_from_hashAB.
 * out_random23 must point to 23 writable bytes. Returns 1 on success, 0 on
 * invalid input.
 */
int32_t rpodlib_hash_ab_random_bytes(const uint8_t *hash_ab57,
                                     uint8_t *out_random23);

/**
 * Compute and write a hashAB signature into an iTunesDB buffer.
 * uuid20 must point to exactly 20 bytes of binary UUID. out_sig57 may be NULL;
 * when non-NULL it receives the 57-byte signature. Returns 1 on success, 0 on
 * invalid input.
 */
int32_t rpodlib_hash_ab_write_hash(uint8_t *data,
                                   size_t len,
                                   const uint8_t *uuid20,
                                   uint8_t *out_sig57);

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

/** Return the Device subdirectory under the control directory. Mirrors itdb_get_device_dir(). */
char *rpodlib_get_device_dir(const char *mountpoint);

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

/**
 * Query filesystem capacity and free space in bytes, like
 * itdb_device_get_storage_info(). On Windows free space is available to the
 * calling user; on Unix it is the filesystem's total free space.
 * Returns 1 on success, or 0 on invalid input or query failure. Outputs are
 * unchanged on failure. Both output pointers must be writable and non-NULL.
 */
int rpodlib_storage_info(const char *mountpoint, uint64_t *capacity, uint64_t *free_bytes);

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
 * iTunesCDB compression
 * ------------------------------------------------------------------------- */

/**
 * Compress an uncompressed iTunesCDB buffer using zlib deflate (level 1).
 *
 * If the compression flag at offset 0xa8 is already set the input is returned
 * unchanged.  On success writes the compressed length to *out_len and returns
 * a heap buffer.  Free the returned buffer with rpodlib_photodb_bytes_free.
 *
 * Mirrors itdb_zlib_check_compress_fexp() from itdb_zlib.c.
 *
 * @param data     Pointer to uncompressed iTunesCDB bytes.
 * @param len      Number of bytes in data.
 * @param out_len  Written with the byte count of the returned buffer.
 * @return         Heap buffer, or NULL on error or NULL input.
 */
uint8_t *rpodlib_compress_itunescdb(const uint8_t *data, size_t len, size_t *out_len);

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
 * Parse the iTunesDB from a mounted iPod filesystem.
 *
 * Mirrors itdb_parse() from itdb_itunesdb.c: searches for iTunesCDB first,
 * then iTunesDB, parses the database, and stores mountpoint on the returned
 * handle.
 *
 * @param mountpoint  iPod mount point (NUL-terminated UTF-8).
 * @return            Database handle on success, NULL on error.
 */
RpodlibItunesDb *rpodlib_itunesdb_parse_from_mountpoint(const char *mountpoint);

/**
 * Parse a mounted database and report the ancillary play-count import.
 * The optional status is RPODLIB_PLAYCOUNTS_SOURCE_* on success, -1 if the
 * ancillary import failed, or -2 if the database could not be parsed. The
 * database remains available when the ancillary import fails. The optional
 * warning receives a caller-owned string on ancillary failure, or NULL;
 * release it with rpodlib_string_free. Outputs must not overlap.
 */
RpodlibItunesDb *rpodlib_itunesdb_parse_from_mountpoint_with_status(
    const char *mountpoint, int32_t *status, char **warning);

/**
 * Parse a mounted database and report both ancillary imports. Play-count
 * status follows the preceding function. OTG status is 0 for no base file,
 * 1 for a complete import, -1 for an OTG failure, and -2 for database failure.
 * File and playlist counts describe successfully processed files before any
 * failure. All outputs are optional and must not overlap. Warning strings
 * are caller-owned and must be released with rpodlib_string_free.
 */
RpodlibItunesDb *rpodlib_itunesdb_parse_from_mountpoint_with_import_status(
    const char *mountpoint, int32_t *playcounts_status, char **playcounts_warning,
    int32_t *otg_status, size_t *otg_files, size_t *otg_playlists, char **otg_warning);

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
/* Writes compressed binary data only; signing and companion databases are separate. */
int rpodlib_itunesdb_write_compressed_file(const RpodlibItunesDb *db, const char *path);

/**
 * Write db to its stored mountpoint.
 *
 * Writes a device-appropriate database and its supported companions.
 * Pending artwork is generated and installed with the database. iPhone sync
 * requires the optional iphone feature. The handle must have a mountpoint set.
 * Use the refresh variant when the handle will be written again.
 *
 * @param db  Handle produced by rpodlib_itunesdb_parse_from_mountpoint,
 *            rpodlib_itunesdb_parse, or rpodlib_itunesdb_new.
 * @return    1 on success, 0 on error.
 */
int rpodlib_itunesdb_write_to_mountpoint(const RpodlibItunesDb *db);

/* Write and update the database handle with installed artwork IDs. */
int rpodlib_itunesdb_write_to_mountpoint_and_refresh(RpodlibItunesDb *db);

/**
 * Configure logical UYVY dimensions for a device format with a known even
 * physical canvas. Dimensions must round up to that canvas. Pass zero for
 * both dimensions to clear the override. The setting is not serialized and
 * must be reapplied after parsing a database. Returns 1 on valid input and 0
 * on invalid input; the device format is checked during the write. Device
 * compatibility must be established by the caller.
 */
int rpodlib_itunesdb_set_uyvy_logical_size(RpodlibItunesDb *db,
                                           int32_t format_id,
                                           uint32_t width,
                                           uint32_t height);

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
 * Copy a host media file to the mounted iPod and finalize the track.
 *
 * Mirrors itdb_cp_track_to_ipod() from itdb_itunesdb.c.  If the track is
 * already marked transferred, this is a successful no-op.  Otherwise the
 * function selects a libgpod-style destination, copies the file, and updates
 * transfer metadata on the track in db.
 *
 * @param db        Mutable database handle with mountpoint set.
 * @param track_id  Track ID to copy/finalize.
 * @param filename  Host source path (NUL-terminated UTF-8).
 * @return          1 on success, 0 on error.
 */
int rpodlib_itunesdb_cp_track_to_ipod(RpodlibItunesDb *db,
                                      uint32_t track_id,
                                      const char *filename);

/**
 * Discover and merge an on-device Play Counts file into db.
 *
 * Mirrors playcounts_init() from itdb_itunesdb.c over an already-resolved
 * iTunes directory.  Search priority is "Play Counts", then "iTunesStats",
 * then "PlayCounts.plist"; path lookup uses libgpod-style case repair.
 * Mac timestamps use the database mountpoint's device timezone (or the host
 * timezone if device preferences are unavailable); without a mountpoint UTC
 * is used. iTunesStats timestamps are unaffected. A mounted device selects
 * the iTunesStats format by its shadow database version; without a mountpoint
 * the library attempts to detect the format from the data.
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
 * Return a borrowed pointer to the playlist at position num (0-based), or
 * NULL if num is out of range or db is NULL.
 *
 * Mirrors itdb_playlist_by_nr.  Do NOT free the returned pointer.
 */
const RpodlibPlaylist *rpodlib_itunesdb_playlist_by_nr(const RpodlibItunesDb *db,
                                                        uint32_t num);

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
 * Move the playlist with playlist_id to position pos.
 *
 * Pass a negative pos to move to the end of the list.
 * Returns 1 on success, 0 when no playlist with that ID exists or db is NULL.
 * Mirrors itdb_playlist_move() from itdb_playlist.c.
 */
int rpodlib_itunesdb_playlist_move(RpodlibItunesDb *db, uint64_t playlist_id, int32_t pos);

/**
 * Mark the playlist with playlist_id as the master playlist.
 *
 * Returns 1 on success, 0 when no playlist with that ID exists or db is NULL.
 * Mirrors itdb_playlist_set_mpl() from itdb_playlist.c.
 */
int rpodlib_itunesdb_playlist_set_mpl(RpodlibItunesDb *db, uint64_t playlist_id);

/**
 * Mark the playlist with playlist_id as the Podcasts special playlist.
 *
 * Returns 1 on success, 0 when no playlist with that ID exists or db is NULL.
 * Mirrors itdb_playlist_set_podcasts() from itdb_playlist.c.
 */
int rpodlib_itunesdb_playlist_set_podcasts(RpodlibItunesDb *db, uint64_t playlist_id);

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

/** Return the associated ArtworkDB ID, or zero when absent or NULL. */
uint32_t rpodlib_track_artwork_id(const RpodlibTrack *track);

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
/** Full in-memory rating; rpodlib_track_rating returns its low byte. */
uint32_t rpodlib_track_rating_u32(const RpodlibTrack *track);

/** Return the release year. */
uint32_t rpodlib_track_year(const RpodlibTrack *track);

/** Return the bitrate in kbps. */
uint32_t rpodlib_track_bitrate(const RpodlibTrack *track);

/** Return the track number within its album. */
uint32_t rpodlib_track_track_number(const RpodlibTrack *track);

/** Return 1 if the track's media file is already transferred, 0 otherwise. */
int rpodlib_track_transferred(const RpodlibTrack *track);

/** Return the total number of tracks on the album.  Returns 0 on NULL. */
uint32_t rpodlib_track_track_count(const RpodlibTrack *track);

/** Return the disc number.  Returns 0 on NULL. */
uint32_t rpodlib_track_disc_number(const RpodlibTrack *track);

/** Return the total disc count.  Returns 0 on NULL. */
uint32_t rpodlib_track_disc_count(const RpodlibTrack *track);

/** Return the sample rate in Hz.  Returns 0 on NULL. */
uint16_t rpodlib_track_sample_rate(const RpodlibTrack *track);

/** Return the file size in bytes.  Returns 0 on NULL. */
uint32_t rpodlib_track_size(const RpodlibTrack *track);

/** Return the BPM.  Returns 0 on NULL. */
uint16_t rpodlib_track_bpm(const RpodlibTrack *track);

/** Return the media type flags.  Returns 0 on NULL. */
uint32_t rpodlib_track_media_type(const RpodlibTrack *track);

/** Return the volume adjustment.  Returns 0 on NULL. */
int32_t rpodlib_track_volume(const RpodlibTrack *track);

/** Return the last-modified timestamp (seconds since Unix epoch).  Returns 0 on NULL. */
int64_t rpodlib_track_time_modified(const RpodlibTrack *track);

/** Return the 64-bit database ID.  Returns 0 on NULL. */
uint64_t rpodlib_track_dbid(const RpodlibTrack *track);

/** Return 1 if this is a compilation track, 0 otherwise.  Returns 0 on NULL. */
int rpodlib_track_compilation(const RpodlibTrack *track);

/** Return 1 if this track is visible in the library, 0 otherwise.  Returns 0 on NULL. */
int rpodlib_track_visible(const RpodlibTrack *track);

/** Return 1 if this track is checked (enabled), 0 otherwise.  Returns 0 on NULL. */
int rpodlib_track_checked(const RpodlibTrack *track);

/** Return the filetype string, or NULL if absent.  Free with rpodlib_string_free(). */
char *rpodlib_track_filetype(const RpodlibTrack *track);

/** Return the comment string, or NULL if absent.  Free with rpodlib_string_free(). */
char *rpodlib_track_comment(const RpodlibTrack *track);

/* -------------------------------------------------------------------------
 * Owned Track lifecycle — mirrors itdb_track_new / itdb_track_add
 *
 * Typical usage:
 *   RpodlibOwnedTrack *t = rpodlib_track_new();
 *   rpodlib_owned_track_set_title(t, "My Song");
 *   rpodlib_owned_track_set_artist(t, "Artist Name");
 *   // ... set other fields ...
 *   uint32_t id = rpodlib_itunesdb_add_track(db, t, 0, -1);
 *   // t is now invalid — do NOT free it.
 * ------------------------------------------------------------------------- */

/**
 * Create a new empty track with visible=1 and all other fields zeroed.
 *
 * Mirrors itdb_track_new().  Free unused tracks with rpodlib_track_free.
 * To add the track to a database, pass it to rpodlib_itunesdb_add_track,
 * which consumes and invalidates this pointer.
 */
RpodlibOwnedTrack *rpodlib_track_new(void);

/**
 * Free an owned track that was NOT passed to rpodlib_itunesdb_add_track.
 * NULL is a no-op.  Do NOT call after rpodlib_itunesdb_add_track.
 */
void rpodlib_track_free(RpodlibOwnedTrack *track);

/** Set the track title.  Pass NULL to clear. */
void rpodlib_owned_track_set_title(RpodlibOwnedTrack *track, const char *value);
/** Set the artist name.  Pass NULL to clear. */
void rpodlib_owned_track_set_artist(RpodlibOwnedTrack *track, const char *value);
/** Set the album name.  Pass NULL to clear. */
void rpodlib_owned_track_set_album(RpodlibOwnedTrack *track, const char *value);
/** Set the album artist.  Pass NULL to clear. */
void rpodlib_owned_track_set_album_artist(RpodlibOwnedTrack *track, const char *value);
/** Set the composer.  Pass NULL to clear. */
void rpodlib_owned_track_set_composer(RpodlibOwnedTrack *track, const char *value);
/** Set the genre.  Pass NULL to clear. */
void rpodlib_owned_track_set_genre(RpodlibOwnedTrack *track, const char *value);
/** Set the filetype string (e.g. "MPEG audio file").  Pass NULL to clear. */
void rpodlib_owned_track_set_filetype(RpodlibOwnedTrack *track, const char *value);
/** Set the comment.  Pass NULL to clear. */
void rpodlib_owned_track_set_comment(RpodlibOwnedTrack *track, const char *value);
/** Set the colon-separated iPod path.  Pass NULL to clear. */
void rpodlib_owned_track_set_ipod_path(RpodlibOwnedTrack *track, const char *value);

/** Set the track duration in milliseconds. */
void rpodlib_owned_track_set_duration_ms(RpodlibOwnedTrack *track, uint32_t value);
/** Set the track number within its album. */
void rpodlib_owned_track_set_track_number(RpodlibOwnedTrack *track, uint32_t value);
/** Set the total track count for the album. */
void rpodlib_owned_track_set_track_count(RpodlibOwnedTrack *track, uint32_t value);
/** Set the disc number. */
void rpodlib_owned_track_set_disc_number(RpodlibOwnedTrack *track, uint32_t value);
/** Set the disc count. */
void rpodlib_owned_track_set_disc_count(RpodlibOwnedTrack *track, uint32_t value);
/** Set the release year. */
void rpodlib_owned_track_set_year(RpodlibOwnedTrack *track, uint32_t value);
/** Set the bitrate in kbps. */
void rpodlib_owned_track_set_bitrate(RpodlibOwnedTrack *track, uint32_t value);
/** Set the sample rate in Hz. */
void rpodlib_owned_track_set_sample_rate(RpodlibOwnedTrack *track, uint16_t value);
/** Set the file size in bytes. */
void rpodlib_owned_track_set_size(RpodlibOwnedTrack *track, uint32_t value);
/** Set the play count. */
void rpodlib_owned_track_set_play_count(RpodlibOwnedTrack *track, uint32_t value);
/** Set the star rating (0–100; iTunes uses multiples of 20). */
void rpodlib_owned_track_set_rating(RpodlibOwnedTrack *track, uint8_t value);
/** Set the full in-memory rating; the iTunesDB record stores its low byte. */
void rpodlib_owned_track_set_rating_u32(RpodlibOwnedTrack *track, uint32_t value);
/** Set the BPM. */
void rpodlib_owned_track_set_bpm(RpodlibOwnedTrack *track, uint16_t value);
/** Set the media type (1=audio, 2=video, 4=podcast). */
void rpodlib_owned_track_set_media_type(RpodlibOwnedTrack *track, uint32_t value);
/** Set the volume adjustment. */
void rpodlib_owned_track_set_volume(RpodlibOwnedTrack *track, int32_t value);
/** Set the time the track was added (Unix timestamp). */
void rpodlib_owned_track_set_time_added(RpodlibOwnedTrack *track, int64_t value);
/** Set the time the track was last modified (Unix timestamp). */
void rpodlib_owned_track_set_time_modified(RpodlibOwnedTrack *track, int64_t value);
/** Set the unique database ID.  When 0, rpodlib_itunesdb_add_track auto-assigns. */
void rpodlib_owned_track_set_dbid(RpodlibOwnedTrack *track, uint64_t value);
/** Set visible flag (non-zero = visible on device). */
void rpodlib_owned_track_set_visible(RpodlibOwnedTrack *track, int value);
/** Set compilation flag (non-zero = part of a compilation). */
void rpodlib_owned_track_set_compilation(RpodlibOwnedTrack *track, int value);
/** Set the checked/enabled flag (non-zero = checked in iTunes). */
void rpodlib_owned_track_set_checked(RpodlibOwnedTrack *track, int value);

/**
 * Add an owned track to a database, applying default field values.
 *
 * Mirrors itdb_track_add().  The database takes ownership of track; the
 * RpodlibOwnedTrack pointer is invalidated after this call — do NOT free it.
 *
 * pos is 0-based; pass -1 to append at the end.
 * device_supports_video should be non-zero for iPod Video / Classic.
 *
 * Returns the assigned track id (always >= 1) on success, 0 on NULL input.
 */
uint32_t rpodlib_itunesdb_add_track(RpodlibItunesDb *db,
                                    RpodlibOwnedTrack *track,
                                    int device_supports_video,
                                    int32_t pos);

/**
 * Add a track (by id) to a playlist (by id) in the given database.
 *
 * Mirrors itdb_playlist_add_track().
 * pos is 0-based; pass -1 to append at the end.
 *
 * Returns 1 on success, 0 on NULL db or if either ID is not found.
 */
int rpodlib_itunesdb_playlist_add_track(RpodlibItunesDb *db,
                                        uint64_t playlist_id,
                                        uint32_t track_id,
                                        int32_t pos);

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

/* ---------------------------------------------------------------------------
 * ChapterData — mirrors itdb_chapterdata.c
 * ---------------------------------------------------------------------------
 *
 * Ownership rules:
 *   - Pointers from rpodlib_chapterdata_new() are OWNED — free with
 *     rpodlib_chapterdata_free(), or transfer ownership to a track via
 *     rpodlib_owned_track_set_chapterdata().
 *   - Pointers from rpodlib_track_chapterdata() are BORROWED — valid only
 *     while the owning RpodlibItunesDb is alive.  Do NOT free them.
 */

/** Opaque chapter-data handle. */
typedef struct RpodlibChapter RpodlibChapter;
typedef struct RpodlibChapterData RpodlibChapterData;

/* Standalone chapters from new, duplicate and unlink are independently
 * owned. Release each with rpodlib_chapter_free. New chapters have start
 * time zero and no title. Duplicate returns NULL for NULL input. */
RpodlibChapter *rpodlib_chapter_new(void);
RpodlibChapter *rpodlib_chapter_duplicate(const RpodlibChapter *chapter);
void rpodlib_chapter_free(RpodlibChapter *chapter);
/* Detach by zero-based index from an owned collection. NULL input or an
 * invalid index returns NULL and leaves the collection unchanged. */
RpodlibChapter *rpodlib_chapterdata_unlink_chapter(RpodlibChapterData *cd, uint32_t idx);
/* Milliseconds, or zero for NULL. */
uint32_t rpodlib_chapter_startpos(const RpodlibChapter *chapter);
/* Free the returned copy with rpodlib_string_free. NULL for absent title or handle. */
char *rpodlib_chapter_title(const RpodlibChapter *chapter);

/** Create a new empty ChapterData.  Free with rpodlib_chapterdata_free().
 *  Mirrors itdb_chapterdata_new(). */
RpodlibChapterData *rpodlib_chapterdata_new(void);

/** Free an owned ChapterData.  NULL is a no-op.
 *  Mirrors itdb_chapterdata_free().  Do NOT call on borrowed pointers. */
void rpodlib_chapterdata_free(RpodlibChapterData *cd);

/** Return the number of chapters.  Returns 0 on NULL. */
uint32_t rpodlib_chapterdata_chapter_count(const RpodlibChapterData *cd);

/** Return the start position (ms) of chapter idx.  Returns 0 on NULL or
 *  out-of-bounds. */
uint32_t rpodlib_chapterdata_chapter_startpos(const RpodlibChapterData *cd,
                                               uint32_t idx);

/** Return the title of chapter idx as a newly-allocated C string that the
 *  caller must free with rpodlib_string_free().  Returns NULL when cd is NULL,
 *  idx is out of bounds, or the chapter has no title. */
char *rpodlib_chapterdata_chapter_title(const RpodlibChapterData *cd,
                                        uint32_t idx);

/** Append a chapter with startpos (ms) and title.  NULL cd or NULL title is a
 *  no-op.  Mirrors itdb_chapterdata_add_chapter(). */
void rpodlib_chapterdata_add_chapter(RpodlibChapterData *cd,
                                     uint32_t startpos,
                                     const char *title);

/** Remove the chapter at zero-based idx.  NULL cd or out-of-bounds idx is a
 *  no-op.  Mirrors itdb_chapterdata_remove_chapter(). */
void rpodlib_chapterdata_remove_chapter(RpodlibChapterData *cd, uint32_t idx);

/** Remove all chapters from cd.  NULL cd is a no-op.
 *  Mirrors itdb_chapterdata_remove_chapters(). */
void rpodlib_chapterdata_remove_all(RpodlibChapterData *cd);

/** Return a BORROWED pointer to the track's chapter data, or NULL if none.
 *  Valid only while the owning RpodlibItunesDb is alive.  Do NOT free. */
const RpodlibChapterData *rpodlib_track_chapterdata(const RpodlibTrack *track);

/** Set chapter data on an owned (not-yet-added) track, transferring ownership
 *  of cd to the track.  Pass NULL to clear.  After this call, cd is invalid.
 *  Mirrors track->chapterdata = chapterdata. */
void rpodlib_owned_track_set_chapterdata(RpodlibOwnedTrack *track,
                                         RpodlibChapterData *cd);

/* ---------------------------------------------------------------------------
 * Playlist track count
 * ---------------------------------------------------------------------------
 */

/** Return the number of tracks in the playlist.  Returns 0 on NULL.
 *  Mirrors itdb_playlist_tracks_number(). */
uint32_t rpodlib_playlist_tracks_number(const RpodlibPlaylist *playlist);

/* ---------------------------------------------------------------------------
 * Track removal — mirrors itdb_track_remove
 * ---------------------------------------------------------------------------
 */

/** Remove the track with track_id from the database and drop it.  Does NOT
 *  remove it from playlists.  Returns 1 on success, 0 on NULL or not found.
 *  Mirrors itdb_track_remove(). */
int rpodlib_itunesdb_remove_track(RpodlibItunesDb *db, uint32_t track_id);

/* ---------------------------------------------------------------------------
 * Smart playlist field-type constants — mirrors ItdbSPLFieldType in itdb.h
 * ---------------------------------------------------------------------------
 */
#define RPODLIB_SPLFT_STRING     1
#define RPODLIB_SPLFT_INT        2
#define RPODLIB_SPLFT_BOOLEAN    3
#define RPODLIB_SPLFT_DATE       4
#define RPODLIB_SPLFT_PLAYLIST   5
#define RPODLIB_SPLFT_UNKNOWN    6
#define RPODLIB_SPLFT_BINARY_AND 7

/* ---------------------------------------------------------------------------
 * Smart playlist action-type constants — mirrors ItdbSPLActionType in itdb.h
 * ---------------------------------------------------------------------------
 */
#define RPODLIB_SPLAT_STRING     1
#define RPODLIB_SPLAT_INT        2
#define RPODLIB_SPLAT_DATE       3
#define RPODLIB_SPLAT_RANGE_INT  4
#define RPODLIB_SPLAT_RANGE_DATE 5
#define RPODLIB_SPLAT_INTHELAST  6
#define RPODLIB_SPLAT_PLAYLIST   7
#define RPODLIB_SPLAT_NONE       8
#define RPODLIB_SPLAT_INVALID    9
#define RPODLIB_SPLAT_UNKNOWN    10
#define RPODLIB_SPLAT_BINARY_AND 11

/* ---------------------------------------------------------------------------
 * Smart playlist match-operator constants
 * ---------------------------------------------------------------------------
 */
#define RPODLIB_SPLMATCH_AND 0
#define RPODLIB_SPLMATCH_OR  1

/* ---------------------------------------------------------------------------
 * Smart playlist limit-type constants — mirrors ItdbLimitType in itdb.h
 * ---------------------------------------------------------------------------
 */
#define RPODLIB_LIMITTYPE_MINUTES 0x01
#define RPODLIB_LIMITTYPE_MB      0x02
#define RPODLIB_LIMITTYPE_SONGS   0x03
#define RPODLIB_LIMITTYPE_HOURS   0x04
#define RPODLIB_LIMITTYPE_GB      0x05

/* ---------------------------------------------------------------------------
 * Smart playlist evaluation FFI — mirrors itdb_spl_update()
 * ---------------------------------------------------------------------------
 */

/** Evaluate the smart playlist with playlist_id against all tracks in db,
 *  returning a new owned RpodlibTrackList of the matching tracks.
 *  Returns NULL when db is NULL, the playlist is not found, or the playlist is
 *  not a smart playlist.  Free with rpodlib_track_list_free().  Track pointers
 *  inside the list are borrowed from db and must not outlive it.
 *  Mirrors itdb_spl_update(). */
RpodlibTrackList *rpodlib_itunesdb_spl_update(const RpodlibItunesDb *db,
                                               uint64_t playlist_id);

/** Re-evaluate all smart playlists in db, updating each playlist's track
 *  membership in-place.  Returns the number of smart playlists updated, or 0
 *  when db is NULL.  Mirrors itdb_spl_update_all(). */
size_t rpodlib_itunesdb_spl_update_all(RpodlibItunesDb *db);

/** Re-evaluate all smart playlists that have the live_update flag set,
 *  updating each matching playlist's track membership in-place.  Returns the
 *  number of playlists updated, or 0 when db is NULL.
 *  Mirrors itdb_spl_update_live(). */
size_t rpodlib_itunesdb_spl_update_live(RpodlibItunesDb *db);

/* ---------------------------------------------------------------------------
 * Playlist randomize — mirrors itdb_playlist_randomize()
 * ---------------------------------------------------------------------------
 */

/** Shuffle the playlist's track-id list in-place using Fisher-Yates.
 *  Returns 1 on success, 0 on NULL input or missing playlist.
 *  Mirrors itdb_playlist_randomize(). */
int rpodlib_itunesdb_playlist_randomize(RpodlibItunesDb *db, uint64_t playlist_id);

/* ---------------------------------------------------------------------------
 * ChapterData duplicate — mirrors itdb_chapterdata_duplicate()
 * ---------------------------------------------------------------------------
 */

/** Deep-copy a RpodlibChapterData.  Returns an owned pointer that the caller
 *  must free with rpodlib_chapterdata_free().  Returns NULL on NULL input.
 *  Mirrors itdb_chapterdata_duplicate(). */
RpodlibChapterData *rpodlib_chapterdata_duplicate(const RpodlibChapterData *cd);

/* ---------------------------------------------------------------------------
 * Smart playlist predicate and preference accessors
 * ---------------------------------------------------------------------------
 */

/** Return 1 if the playlist is a smart playlist (is_spl), 0 if not.
 *  Returns 0 on NULL. */
int rpodlib_playlist_is_spl(const RpodlibPlaylist *playlist);

/** Return 1 if live_update is set, 0 if not or absent SPL prefs.
 *  Returns 0 on NULL. */
int rpodlib_playlist_spl_live_update(const RpodlibPlaylist *playlist);

/** Return 1 if check_rules is set, 0 if not or absent SPL prefs.
 *  Returns 0 on NULL. */
int rpodlib_playlist_spl_check_rules(const RpodlibPlaylist *playlist);

/** Return 1 if check_limits is set, 0 if not or absent SPL prefs.
 *  Returns 0 on NULL. */
int rpodlib_playlist_spl_check_limits(const RpodlibPlaylist *playlist);

/** Return the limit_type code (RPODLIB_LIMITTYPE_*).
 *  Returns -1 on NULL or absent SPL prefs. */
int rpodlib_playlist_spl_limit_type(const RpodlibPlaylist *playlist);

/** Return the limit_sort raw value.  "Opposite" variants carry the high bit
 *  (0x80000000), matching libgpod's limitsort_opposite encoding.
 *  Returns -1 on NULL or absent SPL prefs. */
int rpodlib_playlist_spl_limit_sort(const RpodlibPlaylist *playlist);

/** Return the limit_value (tracks / minutes / MB count).
 *  Returns 0 on NULL or absent SPL prefs. */
uint32_t rpodlib_playlist_spl_limit_value(const RpodlibPlaylist *playlist);

/** Return 1 if match_checked_only is set, 0 otherwise.
 *  Returns 0 on NULL or absent SPL prefs. */
int rpodlib_playlist_spl_match_checked_only(const RpodlibPlaylist *playlist);

/** Return the match operator: 0 = AND (RPODLIB_SPLMATCH_AND), 1 = OR.
 *  Returns -1 on NULL or absent SPL rules. */
int rpodlib_playlist_spl_match_operator(const RpodlibPlaylist *playlist);

/* ---------------------------------------------------------------------------
 * Smart playlist rule accessors
 * ---------------------------------------------------------------------------
 */

/** Return the number of rules in the smart playlist.
 *  Returns 0 on NULL or absent SPL rules. */
uint32_t rpodlib_playlist_spl_rule_count(const RpodlibPlaylist *playlist);

/** Return the raw field code (ITDB_SPLFIELD_*) for rule at idx.
 *  Returns -1 on NULL, absent rules, or out-of-bounds idx. */
int rpodlib_playlist_spl_rule_field(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the raw action code (ITDB_SPLACTION_*) for rule at idx.
 *  Returns -1 on NULL, absent rules, or out-of-bounds idx. */
int rpodlib_playlist_spl_rule_action(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the RPODLIB_SPLFT_* field-type for rule at idx.
 *  Mirrors itdb_splr_get_field_type().
 *  Returns -1 on NULL, absent rules, or out-of-bounds idx. */
int rpodlib_playlist_spl_rule_field_type(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the RPODLIB_SPLAT_* action-type for rule at idx.
 *  Mirrors itdb_splr_get_action_type().
 *  Returns -1 on NULL, absent rules, or out-of-bounds idx. */
int rpodlib_playlist_spl_rule_action_type(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the fromvalue for a Numeric rule at idx.
 *  Returns 0 on NULL, absent rules, out-of-bounds, or String-type rules. */
uint64_t rpodlib_playlist_spl_rule_fromvalue(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the tovalue for a Numeric rule at idx.
 *  Returns 0 on NULL, absent rules, out-of-bounds, or String-type rules. */
uint64_t rpodlib_playlist_spl_rule_tovalue(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the fromdate (Unix timestamp) for a Numeric rule at idx.
 *  Returns 0 on NULL, absent rules, out-of-bounds, or String-type rules. */
int64_t rpodlib_playlist_spl_rule_fromdate(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the todate (Unix timestamp) for a Numeric rule at idx.
 *  Returns 0 on NULL, absent rules, out-of-bounds, or String-type rules. */
int64_t rpodlib_playlist_spl_rule_todate(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the fromunits for a Numeric rule at idx.
 *  Returns 0 on NULL, absent rules, out-of-bounds, or String-type rules. */
uint64_t rpodlib_playlist_spl_rule_fromunits(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the tounits for a Numeric rule at idx.
 *  Returns 0 on NULL, absent rules, out-of-bounds, or String-type rules. */
uint64_t rpodlib_playlist_spl_rule_tounits(const RpodlibPlaylist *playlist, uint32_t idx);

/** Return the string value for a String-type rule at idx as a newly-allocated
 *  C string.  Caller must free with rpodlib_string_free().
 *  Returns NULL on NULL input, absent rules, out-of-bounds, or Numeric rules. */
char *rpodlib_playlist_spl_rule_string(const RpodlibPlaylist *playlist, uint32_t idx);

/* -------------------------------------------------------------------------
 * SPL rule field setters (slice 42) — build rules programmatically from C
 * -------------------------------------------------------------------------
 * All setters return 1 on success, 0 on NULL db / missing playlist /
 * non-smart playlist / out-of-range rule_idx.
 * Numeric setters (set_fromvalue … set_tounits) switch the rule value to
 * Numeric type if it is currently a String rule. */

/** Set the raw field code (ITDB_SPLFIELD_*) for rule rule_idx.
 *  Mirrors writing Itdb_SPLRule::field. */
int rpodlib_itunesdb_playlist_spl_rule_set_field(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, uint32_t field);

/** Set the raw action code (ITDB_SPLACTION_*) for rule rule_idx.
 *  Mirrors writing Itdb_SPLRule::action. */
int rpodlib_itunesdb_playlist_spl_rule_set_action(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, uint32_t action);

/** Set the string value for rule rule_idx, switching to String-type.
 *  Pass NULL to set an empty string.
 *  Mirrors writing Itdb_SPLRule::string. */
int rpodlib_itunesdb_playlist_spl_rule_set_string(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, const char *value);

/** Set fromvalue for rule rule_idx; switches to Numeric-type if needed. */
int rpodlib_itunesdb_playlist_spl_rule_set_fromvalue(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, uint64_t value);

/** Set tovalue for rule rule_idx; switches to Numeric-type if needed. */
int rpodlib_itunesdb_playlist_spl_rule_set_tovalue(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, uint64_t value);

/** Set fromdate for rule rule_idx; switches to Numeric-type if needed. */
int rpodlib_itunesdb_playlist_spl_rule_set_fromdate(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, int64_t value);

/** Set todate for rule rule_idx; switches to Numeric-type if needed. */
int rpodlib_itunesdb_playlist_spl_rule_set_todate(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, int64_t value);

/** Set fromunits for rule rule_idx; switches to Numeric-type if needed. */
int rpodlib_itunesdb_playlist_spl_rule_set_fromunits(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, uint64_t value);

/** Set tounits for rule rule_idx; switches to Numeric-type if needed. */
int rpodlib_itunesdb_playlist_spl_rule_set_tounits(RpodlibItunesDb *db, uint64_t playlist_id, uint32_t rule_idx, uint64_t value);

/** Return 1 if playlist playlist_id contains track_id, 0 otherwise.
 *  Returns 0 on NULL db or missing playlist.
 *  Mirrors itdb_playlist_contains_track() in itdb_playlist.c. */
int rpodlib_itunesdb_playlist_contains_track(const RpodlibItunesDb *db, uint64_t playlist_id, uint32_t track_id);

/* -------------------------------------------------------------------------
 * Owned-playlist lifecycle  (mirrors itdb_playlist_new/free/add/duplicate)
 * ------------------------------------------------------------------------- */

/**
 * Create a new unattached playlist.
 *
 * Mirrors itdb_playlist_new().  smart != 0 produces a smart playlist with
 * libgpod's default SPL preferences and one default rule (Artist contains "").
 * The playlist ID is zero until added via rpodlib_itunesdb_playlist_add.
 *
 * Returns NULL on NULL or invalid title.
 * Free with rpodlib_playlist_free if not passed to rpodlib_itunesdb_playlist_add.
 */
RpodlibOwnedPlaylist *rpodlib_playlist_new(const char *title, int32_t smart);

/**
 * Free an owned playlist that was NOT passed to rpodlib_itunesdb_playlist_add.
 *
 * NULL is a no-op.  Do NOT call after rpodlib_itunesdb_playlist_add.
 * Mirrors itdb_playlist_free().
 */
void rpodlib_playlist_free(RpodlibOwnedPlaylist *pl);

/**
 * Add an owned playlist to the database and return its assigned ID.
 *
 * Mirrors itdb_playlist_add().  A unique ID is assigned when the incoming ID
 * is zero.  pos is 0-based; pass -1 to append at the end.  Transfers
 * ownership of pl — the pointer is invalid after this call.
 *
 * Returns the assigned playlist ID on success, 0 on NULL input.
 */
uint64_t rpodlib_itunesdb_playlist_add(RpodlibItunesDb *db,
                                       RpodlibOwnedPlaylist *pl,
                                       int32_t pos);

/**
 * Deep-clone a playlist from the database, returning a new owned handle.
 *
 * Mirrors itdb_playlist_duplicate().  The clone's ID is reset to zero so
 * that rpodlib_itunesdb_playlist_add assigns a fresh unique value.  The
 * original playlist stays in the database.
 *
 * Returns NULL on NULL input or when playlist_id is not found.
 * Free with rpodlib_playlist_free.
 */
RpodlibOwnedPlaylist *rpodlib_playlist_duplicate(const RpodlibItunesDb *db,
                                                  uint64_t playlist_id);

/**
 * Check whether the playlist with playlist_id exists in the database.
 *
 * Returns 1 when found, 0 otherwise (including NULL db).
 * Mirrors itdb_playlist_exists().
 */
int32_t rpodlib_itunesdb_playlist_exists(const RpodlibItunesDb *db,
                                          uint64_t playlist_id);

/**
 * Remove the first occurrence of track_id from the playlist with playlist_id.
 *
 * Returns 1 on success, 0 when either ID is not found or db is NULL.
 * Does not remove the track from the database.
 * Mirrors itdb_playlist_remove_track().
 */
int32_t rpodlib_itunesdb_playlist_remove_track(RpodlibItunesDb *db,
                                                uint64_t playlist_id,
                                                uint32_t track_id);

/**
 * Remove the playlist with playlist_id from the database without freeing it,
 * returning an owned handle the caller can re-add elsewhere.
 *
 * Returns NULL when playlist_id is not found or db is NULL.
 * Mirrors itdb_playlist_unlink().  Free with rpodlib_playlist_free, or
 * transfer ownership via rpodlib_itunesdb_playlist_add.
 */
RpodlibOwnedPlaylist *rpodlib_itunesdb_playlist_unlink(RpodlibItunesDb *db,
                                                        uint64_t playlist_id);

/* -------------------------------------------------------------------------
 * SPL rule write operations on DB playlists
 * (mirrors itdb_splr_add_new, itdb_splr_remove, itdb_spl_copy_rules,
 *  itdb_splr_validate)
 * ------------------------------------------------------------------------- */

/**
 * Add a new default smart-playlist rule to the playlist with playlist_id at
 * position pos (0-based; -1 to append at the end).
 *
 * Returns the 0-based index of the inserted rule on success, -1 on NULL db,
 * missing playlist, or non-smart playlist.
 * Mirrors itdb_splr_add_new().
 */
int32_t rpodlib_itunesdb_playlist_spl_add_rule(RpodlibItunesDb *db,
                                                uint64_t playlist_id,
                                                int32_t pos);

/**
 * Remove the smart-playlist rule at rule_idx from the playlist with
 * playlist_id.
 *
 * Returns 1 on success, 0 on NULL db, missing IDs, non-SPL playlist, or
 * out-of-range rule_idx.
 * Mirrors itdb_splr_remove().
 */
int32_t rpodlib_itunesdb_playlist_spl_remove_rule(RpodlibItunesDb *db,
                                                   uint64_t playlist_id,
                                                   uint32_t rule_idx);

/**
 * Copy all SPL preferences and rules from src_id to dest_id, replacing any
 * existing rules in the destination.
 *
 * Returns 1 on success, 0 on NULL db, missing IDs, or non-smart playlists.
 * Mirrors itdb_spl_copy_rules().
 */
int32_t rpodlib_itunesdb_playlist_spl_copy_rules(RpodlibItunesDb *db,
                                                  uint64_t dest_id,
                                                  uint64_t src_id);

/**
 * Validate and normalise the numeric sub-fields of the SPL rule at rule_idx
 * in the playlist with playlist_id.
 *
 * Returns 1 on success, 0 on NULL db, missing IDs, non-SPL playlist,
 * out-of-range rule_idx, or invalid/unknown action type.
 * Mirrors itdb_splr_validate().
 */
int32_t rpodlib_itunesdb_playlist_spl_validate_rule(RpodlibItunesDb *db,
                                                     uint64_t playlist_id,
                                                     uint32_t rule_idx);

/* -------------------------------------------------------------------------
 * Track duplicate  (mirrors itdb_track_duplicate)
 * ------------------------------------------------------------------------- */

/**
 * Deep-clone the track with track_id from the database, returning a new
 * owned handle.
 *
 * Mirrors itdb_track_duplicate().  All string fields and chapter data are
 * copied.  The clone's ID is preserved; pass 0 as the ID or assign a fresh
 * one before calling rpodlib_itunesdb_add_track to avoid collisions.
 *
 * Returns NULL on NULL db or when track_id is not found.
 * Free with rpodlib_track_free.
 */
RpodlibOwnedTrack *rpodlib_track_duplicate(const RpodlibItunesDb *db,
                                            uint32_t track_id);

/* -------------------------------------------------------------------------
 * Artwork metadata  (mirrors itdb_artwork.c)
 * ------------------------------------------------------------------------- */

/**
 * Opaque handle for an Artwork record.
 *
 * The thumbnail field holds pending-write or already-on-iPod image metadata.
 * Pixel decode and ArtworkDB read/write are out of scope.
 *
 * Free with rpodlib_artwork_free.
 */
typedef struct RpodlibArtwork RpodlibArtwork;

/**
 * Create a new zero-initialised artwork record.
 *
 * Returns an owned handle. Free with rpodlib_artwork_free.
 * Mirrors itdb_artwork_new().
 */
RpodlibArtwork *rpodlib_artwork_new(void);

/**
 * Free an artwork handle.  NULL is a no-op.
 *
 * Mirrors itdb_artwork_free().
 */
void rpodlib_artwork_free(RpodlibArtwork *artwork);

/**
 * Deep-clone an artwork record.  Returns a new owned handle or NULL on NULL
 * input.  Free with rpodlib_artwork_free.
 *
 * Mirrors itdb_artwork_duplicate().
 */
RpodlibArtwork *rpodlib_artwork_duplicate(const RpodlibArtwork *artwork);

/**
 * Remove the thumbnail from an artwork record, resetting artwork_size and id
 * to zero.  NULL is a no-op.
 *
 * Mirrors itdb_artwork_remove_thumbnails().
 */
void rpodlib_artwork_remove_thumbnails(RpodlibArtwork *artwork);

/** Return the ArtworkDB item ID.  Returns 0 on NULL. */
uint32_t rpodlib_artwork_id(const RpodlibArtwork *artwork);

/** Return the associated track dbid.  Returns 0 on NULL. */
uint64_t rpodlib_artwork_dbid(const RpodlibArtwork *artwork);

/**
 * Return the size in bytes of the original source image (PhotoDB only;
 * do not modify for ArtworkDB entries).  Returns 0 on NULL.
 */
uint32_t rpodlib_artwork_artwork_size(const RpodlibArtwork *artwork);

/**
 * Return the stored PhotoDB creation date as a raw Mac-epoch value.
 * For a pending photo this is provisional and may exceed the 32-bit device
 * range until the destination write commits. Returns 0 on NULL.
 */
int64_t rpodlib_artwork_creation_date(const RpodlibArtwork *artwork);

/**
 * Return the stored PhotoDB digitized date (EXIF) as a raw Mac-epoch value.
 * Returns 0 on NULL.
 */
int64_t rpodlib_artwork_digitized_date(const RpodlibArtwork *artwork);

/**
 * Return the iPhoto rating multiplied by 20 (PhotoDB only).
 * Returns 0 on NULL.
 */
uint32_t rpodlib_artwork_rating(const RpodlibArtwork *artwork);

/**
 * Return 1 if the artwork has a thumbnail, 0 if not or on NULL input.
 */
int rpodlib_artwork_has_thumbnail(const RpodlibArtwork *artwork);

/* -------------------------------------------------------------------------
 * Thumb lifecycle  (mirrors itdb_thumb.c)
 * ------------------------------------------------------------------------- */

/**
 * Opaque handle for an owned Thumb value.
 *
 * Created by rpodlib_thumb_new_from_file, rpodlib_thumb_new_from_data,
 * rpodlib_thumb_new_from_pixbuf, rpodlib_thumb_ipod_new, or rpodlib_thumb_duplicate.
 * Freed by rpodlib_thumb_free.
 */
typedef struct RpodlibThumb RpodlibThumb;

/**
 * Create a file-backed thumbnail.
 * Returns an owned handle or NULL on NULL input.
 * Free with rpodlib_thumb_free.
 * Mirrors itdb_thumb_new_from_file().
 */
RpodlibThumb *rpodlib_thumb_new_from_file(const char *filename);

/**
 * Create a memory-backed thumbnail from len bytes at data.
 * Returns an owned handle or NULL on NULL/empty input.
 * Free with rpodlib_thumb_free.
 * Mirrors itdb_thumb_new_from_data().
 */
RpodlibThumb *rpodlib_thumb_new_from_data(const uint8_t *data, size_t len);

/* Copy a live 8-bit RGB or RGBA GdkPixbuf with stable pixels. The caller keeps
 * ownership of the input. Requires matching GdkPixbuf/GObject libraries set
 * via RPODLIB_GDK_PIXBUF_PATH and RPODLIB_GOBJECT_PATH.
 * Returns an owned thumbnail or NULL. Free with rpodlib_thumb_free. */
RpodlibThumb *rpodlib_thumb_new_from_pixbuf(const void *pixbuf);

/**
 * Create an empty on-iPod thumbnail container.
 * Returns an owned handle or NULL on error.
 * Free with rpodlib_thumb_free.
 * Mirrors itdb_thumb_ipod_new().
 */
RpodlibThumb *rpodlib_thumb_ipod_new(void);

/**
 * Free a thumb handle.  NULL is a no-op.
 * Mirrors itdb_thumb_free().
 */
void rpodlib_thumb_free(RpodlibThumb *thumb);

/**
 * Deep-clone a thumb.  Returns a new owned handle or NULL on NULL input.
 * Free with rpodlib_thumb_free.
 * Mirrors itdb_thumb_duplicate().
 */
RpodlibThumb *rpodlib_thumb_duplicate(const RpodlibThumb *thumb);

/**
 * Return the rotation angle stored on a thumb.  Returns 0 on NULL.
 * Mirrors itdb_thumb_get_rotation().
 */
uint32_t rpodlib_thumb_rotation(const RpodlibThumb *thumb);

/**
 * Set the rotation angle on a thumb.  NULL is a no-op.
 * Mirrors itdb_thumb_set_rotation().
 */
void rpodlib_thumb_set_rotation(RpodlibThumb *thumb, uint32_t rotation);

/**
 * Return the number of on-iPod thumbnail items.  Returns 0 on NULL or
 * on a non-Ipod thumb.
 */
size_t rpodlib_thumb_ipod_items_count(const RpodlibThumb *thumb);

/* Copy the thumbnail from owned or borrowed artwork. Free the independent
 * handle with rpodlib_thumb_free. Returns NULL for missing artwork or thumb. */
RpodlibThumb *rpodlib_artwork_duplicate_thumb(const RpodlibArtwork *artwork);

typedef struct RpodlibIpodThumbnailPlan {
    size_t index; /* Source index for the item accessors below. */
    int32_t width;
    int32_t height;
} RpodlibIpodThumbnailPlan;

/* Plan an on-device preview without reading pixels. Either -1 requests the
 * largest item, (0, 0) the smallest. Any zero or -1 disables scaling.
 * Positive bounds preserve aspect ratio and allow upscaling.
 * Returns 1 on success, 0 without changing out on invalid input or no match. */
int32_t rpodlib_thumb_ipod_size_plan(const RpodlibThumb *thumb,
                                     int32_t width, int32_t height,
                                     RpodlibIpodThumbnailPlan *out);

typedef struct RpodlibRgb {
    uint8_t *pixels;
    size_t width;
    size_t height;
} RpodlibRgb;

typedef struct RpodlibEncodedPreview {
    uint8_t *pixels;
    size_t width;
    size_t height;
    size_t channels; /* 3 for RGB, 4 for RGBA. */
} RpodlibEncodedPreview;

typedef struct RpodlibPixbufList RpodlibPixbufList;

/* Read a sized preview from any thumbnail. File inputs fit within the bounds;
 * memory and pixbuf inputs use the requested dimensions, and stored iPod
 * inputs select and resize a stored variant. The existing per-source 0/-1
 * size semantics and pixel limits apply. Preserves RGB/RGBA and alpha.
 *
 * mountpoint, generation and sysinfo are used only for stored iPod inputs.
 * sysinfo may be NULL to use generation defaults. File/memory decoding and
 * pixbuf scaling use the configured GdkPixbuf/GObject libraries.
 * Returns 1 with an owned buffer, or 0 without changing out.
 * Free with rpodlib_encoded_preview_free. */
int32_t rpodlib_thumb_to_pixbuf_at_size(const RpodlibThumb *thumb, const char *mountpoint,
                                        int32_t generation, const RpodlibSysInfo *sysinfo,
                                        int32_t width, int32_t height, RpodlibEncodedPreview *out);
/* Retrieve a full-color artwork preview with the same device arguments and
 * sizing rules. Returns 1 with owned pixels, 0 for absent artwork, or -1 on
 * error. Only success writes out. Free with rpodlib_encoded_preview_free. */
int32_t rpodlib_artwork_get_pixbuf(const RpodlibArtwork *artwork, const char *mountpoint,
                                   int32_t generation, const RpodlibSysInfo *sysinfo,
                                   int32_t width, int32_t height, RpodlibEncodedPreview *out);
/* Read all readable stored iPod variants in database order, or one full-size
 * image for file, memory and pixbuf inputs. The result can be an empty list
 * for stored variants. NULL indicates failure. Device arguments have the
 * same meaning as above. Free the list with rpodlib_pixbuf_list_free. */
RpodlibPixbufList *rpodlib_thumb_to_pixbufs(const RpodlibThumb *thumb, const char *mountpoint,
                                            int32_t generation, const RpodlibSysInfo *sysinfo);
size_t rpodlib_pixbuf_list_count(const RpodlibPixbufList *list);
/* Return an owned copy of one list entry, independent of the list lifetime.
 * Returns 1 on success, or 0 without changing out. Free with
 * rpodlib_encoded_preview_free before reusing out. */
int32_t rpodlib_pixbuf_list_at(const RpodlibPixbufList *list, size_t index,
                               RpodlibEncodedPreview *out);
void rpodlib_pixbuf_list_free(RpodlibPixbufList *list);

/* Read a file, memory, or pixbuf-backed thumbnail at full size with its original
 * orientation and alpha. File and memory reads use the configured GdkPixbuf
 * and GObject libraries. Returns 1 with an owned buffer of
 * width * height * channels bytes, or 0 without changing out.
 * Free before reusing out. */
int32_t rpodlib_thumb_encoded_preview(const RpodlibThumb *thumb, RpodlibEncodedPreview *out);
/* Decode a file or memory thumbnail at a requested size. Files fit the bounds
 * preserving their aspect ratio. Memory thumbnails request the two dimensions
 * directly from the image loader. Zero or -1 on either axis decodes at full
 * size. Positive requests are limited to 16,777,216 pixels. Preserves alpha
 * and ignores stored rotation. Uses the configured GdkPixbuf/GObject libraries.
 * Returns 1 with an owned buffer, or 0 without changing out.
 * Free with rpodlib_encoded_preview_free. */
int32_t rpodlib_thumb_encoded_preview_at_size(const RpodlibThumb *thumb, int32_t width,
                                             int32_t height, RpodlibEncodedPreview *out);
/* Scale a pixbuf-backed thumbnail bilinearly to the exact positive width and
 * height, with a limit of 16,777,216 pixels. An axis of 0 or -1 returns the
 * original size. Preserves alpha and ignores stored rotation. Scaling uses the
 * configured GdkPixbuf and GObject libraries. Returns 1 with an owned buffer,
 * or 0 without changing out. Free with rpodlib_encoded_preview_free. */
int32_t rpodlib_thumb_pixbuf_preview_at_size(const RpodlibThumb *thumb, int32_t width,
                                            int32_t height, RpodlibEncodedPreview *out);
/* Release an unmodified successful result and clear its fields. NULL is OK. */
void rpodlib_encoded_preview_free(RpodlibEncodedPreview *preview);

/* Decode one item from the entire .ithmb file, including its initial offset.
 * sysinfo may be NULL for generation defaults. Returns 1 with an owned,
 * tightly packed RGB buffer (width * height * 3 bytes), in stored orientation.
 * On failure returns 0 and leaves out untouched. Free before reusing out. */
int32_t rpodlib_thumb_ipod_decode_ithmb(const RpodlibThumb *thumb, size_t index,
                                        int32_t generation, const RpodlibSysInfo *sysinfo,
                                        const uint8_t *data, size_t len, RpodlibRgb *out);
/* Select, read and resize a mounted thumbnail. See rpodlib_thumb_ipod_size_plan
 * for size semantics. Zero or -1 returns the native cropped size. Positive
 * requests are limited to 16,777,216 output pixels. sysinfo may be NULL.
 * Returns 1 on success or 0 without changing out. Free with rpodlib_rgb_free
 * before reusing out. */
int32_t rpodlib_thumb_ipod_preview(const RpodlibThumb *thumb, const char *mountpoint,
                                   int32_t generation, const RpodlibSysInfo *sysinfo,
                                   int32_t width, int32_t height, RpodlibRgb *out);
/* Read an item at its native cropped size. Iterate indices from zero to
 * rpodlib_thumb_ipod_items_count(thumb) - 1 and skip failures to get libgpod's
 * stored preview order. sysinfo may be NULL. Returns 1 with owned RGB, or 0
 * without changing out.
 * Free with rpodlib_rgb_free before reusing out. */
int32_t rpodlib_thumb_ipod_preview_at(const RpodlibThumb *thumb, size_t index,
                                      const char *mountpoint, int32_t generation,
                                      const RpodlibSysInfo *sysinfo, RpodlibRgb *out);
/* Release an unmodified successful result and clear its fields. NULL is OK. */
void rpodlib_rgb_free(RpodlibRgb *rgb);

/**
 * Return the format_id of the on-iPod item at index, or -1 on error.
 */
int32_t rpodlib_thumb_ipod_item_format_id(const RpodlibThumb *thumb, size_t index);

/**
 * Return the byte offset of the on-iPod item at index, or 0 on error.
 */
uint32_t rpodlib_thumb_ipod_item_offset(const RpodlibThumb *thumb, size_t index);

/**
 * Return the byte size of the on-iPod item at index, or 0 on error.
 */
uint32_t rpodlib_thumb_ipod_item_size(const RpodlibThumb *thumb, size_t index);

/**
 * Return the pixel width of the on-iPod item at index, or 0 on error.
 */
int16_t rpodlib_thumb_ipod_item_width(const RpodlibThumb *thumb, size_t index);

/**
 * Return the pixel height of the on-iPod item at index, or 0 on error.
 */
int16_t rpodlib_thumb_ipod_item_height(const RpodlibThumb *thumb, size_t index);

/**
 * Resolve the filesystem path for the on-iPod item at index.
 * Returns a newly allocated string (free with rpodlib_string_free) or NULL.
 * Mirrors itdb_thumb_ipod_get_filename().
 */
char *rpodlib_thumb_ipod_get_filename(const RpodlibThumb *thumb,
                                      const char *mountpoint,
                                      size_t index);

/**
 * Set the thumbnail on an artwork record from a file path.
 * Returns 1 on success, 0 on NULL input.
 */
int rpodlib_artwork_set_thumb_from_file(RpodlibArtwork *artwork,
                                         const char *filename);

/**
 * Set the thumbnail on an artwork record from raw image bytes.
 * Returns 1 on success, 0 on NULL input.
 */
int rpodlib_artwork_set_thumb_from_data(RpodlibArtwork *artwork,
                                         const uint8_t *data, size_t len);

/**
 * Replace a thumbnail from a UTF-8 path and record the file size and modification
 * time. The path is copied and the file is read later, when the image is needed.
 * Creation time uses the provisional UTC Mac-epoch representation. Rotation
 * is stored for device writes in degrees counterclockwise (0, 90, 180 or 270).
 * Zero allows EXIF orientation. Returns 1 on success, 0 on failure without
 * changing the artwork. Mirrors itdb_artwork_set_thumbnail().
 */
int32_t rpodlib_artwork_set_thumb_from_file_with_rotation(RpodlibArtwork *artwork,
                                                          const char *filename,
                                                          uint32_t rotation);

/**
 * Replace a thumbnail with a copy of len encoded bytes and record the byte size
 * and current time. data must be non-NULL even when len is zero. Decoding is
 * deferred. Date and rotation use the same conventions as the file setter above.
 * Returns 1 on success, 0 on failure without changing the artwork.
 * Mirrors itdb_artwork_set_thumbnail_from_data().
 */
int32_t rpodlib_artwork_set_thumb_from_data_with_rotation(RpodlibArtwork *artwork,
                                                          const uint8_t *data, size_t len,
                                                          uint32_t rotation);

/* Snapshot a live GdkPixbuf from the configured matching libraries, replacing
 * the artwork thumbnail and recording its source row-stride byte size and
 * provisional UTC Mac-epoch creation date. Rotation is 0, 90, 180 or 270
 * degrees counterclockwise and applies at device write. The caller retains
 * the input pixbuf. Returns 1 on success, 0 on failure without changing artwork. */
int32_t rpodlib_artwork_set_thumb_from_pixbuf(RpodlibArtwork *artwork, const void *pixbuf,
                                              uint32_t rotation);

/**
 * Transfer ownership of a thumb handle into an artwork record as its thumbnail.
 * The thumb handle is consumed after this call and must not be freed separately.
 * NULL thumb clears the thumbnail.
 */
void rpodlib_artwork_set_thumb(RpodlibArtwork *artwork, RpodlibThumb *thumb);

/* -------------------------------------------------------------------------
 * Track thumbnail helpers (itdb_track.c)
 * ------------------------------------------------------------------------- */

/**
 * Read the iTunesDB artwork flag. Returns 1 for flag 0x01 and 0 otherwise
 * or on NULL input. Use rpodlib_itunesdb_track_has_thumbnails to check the
 * attached thumbnail source.
 */
int rpodlib_track_has_thumbnails(const RpodlibTrack *track);

/* Check for a pending or stored source without reading pixels.
 * Mirrors itdb_track_has_thumbnails(). The database must stay live and
 * unmodified during the call. Returns 1 if present, 0 if artwork or track
 * is absent, or -1 for a NULL database or ArtworkDB error. */
int32_t rpodlib_itunesdb_track_has_thumbnails(const RpodlibItunesDb *db,
                                             uint32_t track_id);

typedef struct RpodlibThumbnailMemoryUsage {
    size_t limit_bytes; /* 0: database-wide budget disabled */
    size_t active_rgb_bytes; /* shared active RGB output + native working reservations */
    size_t cached_bytes;
} RpodlibThumbnailMemoryUsage;

/* Set the optional database-wide budget for active RGB output, native
 * packed-record/resize working buffers and retained LRU bytes. Zero disables it; the original cache limits remain.
 * Requires exclusive access, including no active thumbnail retrievals. */
int32_t rpodlib_itunesdb_set_thumbnail_memory_budget(RpodlibItunesDb *db,
                                                     size_t limit_bytes);
/* Snapshot accounting on a live shared database; 1 on success, 0 on error
 * with out unchanged. Caller-owned copies and external decoder allocations
 * are excluded. */
int32_t rpodlib_itunesdb_get_thumbnail_memory_usage(const RpodlibItunesDb *db,
                                                     RpodlibThumbnailMemoryUsage *out);

/* Clear the ArtworkDB index, decoded pixels and resized previews. Useful after
 * an external edit that preserves file size and timestamps. NULL is OK.
 * Previously returned thumbnails and RGB buffers remain valid. */
void rpodlib_itunesdb_clear_artwork_cache(const RpodlibItunesDb *db);

/* Copy the active pending or mounted source. Free with rpodlib_thumb_free.
 * Returns NULL for a missing track, absent artwork or an error. */
RpodlibThumb *rpodlib_itunesdb_track_duplicate_thumb(const RpodlibItunesDb *db,
                                                     uint32_t track_id);

/* Select and resize the current cover. Either 0 or -1 disables resizing.
 * Pending file/memory sources and pixbuf scaling require configured
 * GdkPixbuf/GObject libraries.
 * Returns 1 with an independent RGB copy, 0 for no track or artwork, -1 on
 * invalid input or error. Only success writes out. Release a successful
 * result with rpodlib_rgb_free before reusing out. */
int32_t rpodlib_itunesdb_track_get_thumbnail(const RpodlibItunesDb *db,
                                            uint32_t track_id, int32_t width,
                                            int32_t height, RpodlibRgb *out);
/* Retrieve a full-color track preview, preserving source alpha. Pending
 * inputs use direct unified previews; stored inputs use cached retrieval.
 * Returns 1 with owned pixels, 0 for absent artwork or track, -1 on error.
 * Only success writes out. Free with rpodlib_encoded_preview_free. */
int32_t rpodlib_itunesdb_track_get_thumbnail_pixbuf(const RpodlibItunesDb *db,
                                                    uint32_t track_id, int32_t width,
                                                    int32_t height, RpodlibEncodedPreview *out);

typedef struct RpodlibThumbnailRequest {
    uint32_t track_id;
    int32_t width;
    int32_t height;
} RpodlibThumbnailRequest;

typedef struct RpodlibThumbnailResult {
    int32_t status; /* 1: RGB; 0: absent; -1: request error. */
    RpodlibRgb rgb;
} RpodlibThumbnailResult;

/* Retrieve count previews in request order, including duplicates. The caller
 * participates in the work; max_workers must be positive, and is capped by
 * available CPUs and count. Limit 1 is sequential. Count 0 allows NULL arrays.
 * Returns 1 when every result is written, even with individual failures; -1
 * for invalid batch arguments or unwind without modifying out. Absent/error
 * results have a zeroed rgb. Each success owns an independent RGB buffer:
 * free it with rpodlib_rgb_free before reusing its slot. The request and output
 * arrays must be disjoint and valid for count elements. The database must
 * remain live and must not be mutated during the call. If a database-wide
 * byte budget is configured, collected results hold reservations until
 * return; requests unable to reserve immediately fail individually. */
int32_t rpodlib_itunesdb_track_get_thumbnails(const RpodlibItunesDb *db,
                                             const RpodlibThumbnailRequest *requests,
                                             size_t count, size_t max_workers,
                                             RpodlibThumbnailResult *out);

/* Borrow one RGB result during the callback only. Status matches the batch
 * getter; absent/error results have NULL pixels and zero dimensions.
 * Return zero to stop delivery, nonzero to continue. Copy pixels if needed
 * after the callback; do not free them. */
typedef int32_t (*RpodlibThumbnailVisitor)(void *context, size_t index,
                                          int32_t status, const uint8_t *pixels,
                                          size_t width, size_t height);

/* Stream completion-order results on the calling thread. Index identifies the
 * input request. max_workers and max_rgb_bytes must be positive; visitor must
 * be non-NULL. A count of zero permits NULL requests. The byte limit covers
 * reserved logical RGB output bytes (including delivery), not the separate
 * LRU cache, decoder scratch allocations, or caller copies. A configured
 * database-wide budget additionally counts native working buffers and LRU;
 * matching outputs share their database charge (not the per-call allowance).
 * Oversized results
 * are per-request errors. Returns 1 for full delivery, 0 for early stop, -1
 * for invalid arguments or unwind. Already running work may finish before
 * return; already delivered results are not rolled back. Requests, database,
 * visitor and context must stay valid for the call. Do not mutate/free the
 * database or request array or unwind from the callback. With a configured
 * database budget, do not synchronously re-enter thumbnail retrieval on the
 * same database from the callback. */
int32_t rpodlib_itunesdb_stream_track_thumbnails(const RpodlibItunesDb *db,
                                                 const RpodlibThumbnailRequest *requests,
                                                 size_t count, size_t max_workers,
                                                 size_t max_rgb_bytes,
                                                 RpodlibThumbnailVisitor visitor,
                                                 void *context);

/**
 * Clear artwork thumbnail metadata on the track identified by track_id.
 * A later mountpoint write updates the ArtworkDB and preserves references
 * held by other tracks.
 * Returns 1 on success, 0 on NULL db or unknown track_id.
 *
 * Mirrors itdb_track_remove_thumbnails().
 */
int rpodlib_itunesdb_track_remove_thumbnails(RpodlibItunesDb *db,
                                              uint32_t track_id);

/**
 * Associate artwork with track_id from a local file.  Stats filename for the
 * artwork_size and creation time; sets artwork_count = 1 and has_artwork = 0x01.
 * Returns 1 on success, 0 on NULL db, unknown track, NULL filename, or invalid
 * source metadata. A source metadata error clears the track artwork.
 *
 * Retains the source for a later mountpoint write.
 */
int rpodlib_itunesdb_track_set_thumbnails_from_file(RpodlibItunesDb *db,
                                                     uint32_t track_id,
                                                     const char *filename);

/**
 * Associate artwork with track_id from raw image bytes.
 * Sets artwork_size = len, artwork_count = 1, has_artwork = 0x01.
 * Captures the current time. Returns 1 on success, 0 on NULL db, unknown track,
 * NULL data, or invalid source metadata.
 *
 * Retains a copy of the source for a later mountpoint write.
 */
int rpodlib_itunesdb_track_set_thumbnails_from_data(RpodlibItunesDb *db,
                                                     uint32_t track_id,
                                                     const uint8_t *data,
                                                     size_t len);
/* Associate a snapshot of a borrowed, live 8-bit RGB/RGBA GdkPixbuf and
 * capture the current time.
 * The matching libraries must be configured and pixels stable during the
 * call. Returns 1 on success, 0 on error. Supports previews and device writes. */
int32_t rpodlib_itunesdb_track_set_thumbnails_from_pixbuf(RpodlibItunesDb *db,
                                                         uint32_t track_id, const void *pixbuf);

/* -------------------------------------------------------------------------
 * PhotoDB model and binary parse/serialize
 * (mirrors itdb_photoalbum.c, db-artwork-parser.c, db-artwork-writer.c)
 * ------------------------------------------------------------------------- */

/**
 * Opaque handle for a PhotoDB record.
 *
 * Created by rpodlib_photodb_new, rpodlib_photodb_create, or
 * rpodlib_parse_photo_db; freed by rpodlib_photodb_free.
 */
typedef struct RpodlibPhotoDb RpodlibPhotoDb;

/**
 * Opaque borrowed handle for a PhotoAlbum inside a RpodlibPhotoDb.
 *
 * Valid until the owning PhotoDb is mutated or freed.
 * Do NOT free this pointer.
 */
typedef struct RpodlibPhotoAlbum RpodlibPhotoAlbum;

/**
 * Create an empty PhotoDB with no mountpoint.
 * Free with rpodlib_photodb_free.
 * Mirrors itdb_photodb_new().
 */
RpodlibPhotoDb *rpodlib_photodb_new(void);

/**
 * Create a PhotoDB pre-populated with a "Photo Library" master album.
 * mountpoint may be NULL.
 * Free with rpodlib_photodb_free.
 * Mirrors itdb_photodb_create().
 */
RpodlibPhotoDb *rpodlib_photodb_create(const char *mountpoint);

/**
 * Attach a UTF-8 mountpoint to an existing PhotoDB, or clear it with NULL.
 * Returns 1 on success, 0 for invalid input. No device files are read.
 * Byte order, detached albums, and queued SysInfo are preserved; callers must
 * ensure queued information belongs to the selected device and set byte order
 * explicitly when needed. A non-UTF-8 path leaves the previous path unchanged.
 * Pending photo source times are converted for the destination on commit.
 */
int rpodlib_photodb_set_mountpoint(RpodlibPhotoDb *db, const char *mountpoint);
/** Return an owned UTF-8 mountpoint, or NULL if unset; free with rpodlib_string_free. */
char *rpodlib_photodb_get_mountpoint(const RpodlibPhotoDb *db);

/**
 * Free a PhotoDB handle.  NULL is a no-op.
 */
void rpodlib_photodb_free(RpodlibPhotoDb *db);

/**
 * Parse a PhotoDB binary blob (len bytes at data).
 * Returns a new owned handle on success, NULL on error.
 * Free with rpodlib_photodb_free.
 * Mirrors itdb_photodb_parse() (binary path only).
 */
RpodlibPhotoDb *rpodlib_parse_photo_db(const uint8_t *data, size_t len);

/** Read the PhotoDB from a mountpoint; free the result with rpodlib_photodb_free. */
RpodlibPhotoDb *rpodlib_photodb_parse_from_mountpoint(const char *mountpoint);

/**
 * Write a PhotoDB and its pending thumbnails, then update its IDs. File and
 * memory thumbnails require GdkPixbuf runtime configuration and device photo
 * formats. A queued SysInfo copy is installed after the database commits.
 * Photo creation and digitized dates must fit the unsigned 32-bit device
 * fields after pending creation dates are rebased to the destination.
 * Borrowed photo and album pointers may become invalid even when this returns
 * 0: the database may have committed before cleanup or SysInfo failed.
 * Returns 1 on complete success, 0 otherwise; prevent concurrent synchronization.
 * Retained PhotoDB or SysInfo staging entries block later writes until the
 * caller inspects and resolves them; they are not removed automatically.
 */
int rpodlib_photodb_write_to_mountpoint(RpodlibPhotoDb *db);

/* Status values for rpodlib_photodb_write_to_mountpoint_status. */
#define RPODLIB_PHOTODB_WRITE_FAILED 0
#define RPODLIB_PHOTODB_WRITE_COMPLETE 1
#define RPODLIB_PHOTODB_WRITE_COMMITTED_CLEANUP_FAILED 2

/**
 * Write a PhotoDB with explicit commit/cleanup status. Without queued SysInfo,
 * returns COMPLETE, COMMITTED_CLEANUP_FAILED, or FAILED. With queued SysInfo,
 * it may also return COMMITTED_SYSINFO_FAILED or
 * COMMITTED_CLEANUP_AND_SYSINFO_FAILED. FAILED can include an uncertain
 * rollback. Borrowed pointers may become invalid for any result.
 */
int rpodlib_photodb_write_to_mountpoint_status(RpodlibPhotoDb *db);

/** Create or read a flat device SysInfo store. Returned handles are owned. */
RpodlibFlatSysInfo *rpodlib_flat_sysinfo_new(void);
RpodlibFlatSysInfo *rpodlib_flat_sysinfo_read(const char *mountpoint);
void rpodlib_flat_sysinfo_free(RpodlibFlatSysInfo *info);
/** Set a value, or remove it by passing NULL. */
void rpodlib_flat_sysinfo_set(RpodlibFlatSysInfo *info, const char *field, const char *value);
/** Return an owned value, or NULL; free it with rpodlib_string_free. */
char *rpodlib_flat_sysinfo_get(const RpodlibFlatSysInfo *info, const char *field);
/** Write the flat store separately; returns 1 on success. */
int rpodlib_flat_sysinfo_write(const RpodlibFlatSysInfo *info, const char *mountpoint);

/* Additional results for rpodlib_photodb_write_with_sysinfo_status. */
#define RPODLIB_PHOTODB_WRITE_COMMITTED_SYSINFO_FAILED 3
#define RPODLIB_PHOTODB_WRITE_COMMITTED_CLEANUP_AND_SYSINFO_FAILED 4

/* Kinds returned by rpodlib_photodb_recovery_entry_kind. */
#define RPODLIB_PHOTODB_RECOVERY_INVALID 0
#define RPODLIB_PHOTODB_RECOVERY_PHOTO_DATABASE 1
#define RPODLIB_PHOTODB_RECOVERY_SYSINFO 2

/* File types observed without following the entry; zero means invalid. */
#define RPODLIB_PHOTODB_RECOVERY_TYPE_INVALID 0
#define RPODLIB_PHOTODB_RECOVERY_TYPE_DIRECTORY 1
#define RPODLIB_PHOTODB_RECOVERY_TYPE_FILE 2
#define RPODLIB_PHOTODB_RECOVERY_TYPE_SYMLINK 3
#define RPODLIB_PHOTODB_RECOVERY_TYPE_OTHER 4

/**
 * Take a read-only snapshot of retained staging entries. Returns NULL on
 * error; a non-NULL empty snapshot has count zero. File types are observed
 * without following links; entries are not opened or removed. These are
 * snapshot observations and can become stale. Prevent concurrent sync.
 * If the database is missing, an in-memory handle created for the mountpoint
 * can be used to inspect retained entries without creating or writing files.
 */
RpodlibPhotoDbRecoveryEntries *rpodlib_photodb_recovery_entries(const RpodlibPhotoDb *db);
size_t rpodlib_photodb_recovery_entries_count(const RpodlibPhotoDbRecoveryEntries *entries);
int rpodlib_photodb_recovery_entry_kind(const RpodlibPhotoDbRecoveryEntries *entries, size_t index);
int rpodlib_photodb_recovery_entry_file_type(const RpodlibPhotoDbRecoveryEntries *entries, size_t index);
/** Return an owned UTF-8 path or NULL on error; free with rpodlib_string_free. */
char *rpodlib_photodb_recovery_entry_path(const RpodlibPhotoDbRecoveryEntries *entries, size_t index);
/* Result values for rpodlib_photodb_recovery_entry_read_note. */
#define RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR 0
#define RPODLIB_PHOTODB_RECOVERY_NOTE_ABSENT 1
#define RPODLIB_PHOTODB_RECOVERY_NOTE_READ 2
#define RPODLIB_PHOTODB_RECOVERY_NOTE_MAX_BYTES (1024u * 1024u)
/* Compare raw bytes, excluding the terminating NUL. The end marker's absence
 * may mean an interrupted write or an older note. A truncation marker directly
 * before the end marker means details were omitted. These are advisory; files
 * may have changed since the note was written. */
#define RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER "[End of recovery note]\n"
#define RPODLIB_PHOTODB_RECOVERY_NOTE_TRUNCATED_MARKER "\n[Recovery note truncated; inspect retained files for omitted details.]\n"
/**
 * Read recovery.txt from a current directory entry, limited to 1 MiB. Returns
 * NOTE_READ with an owned byte buffer, NOTE_ABSENT when missing, or NOTE_ERROR.
 * On NOTE_READ, free *out_data with rpodlib_photodb_bytes_free(*out_data,
 * *out_len), including for an empty note. Outputs are reset on other results.
 * Snapshot paths may be stale. The entry and note must still be a directory and
 * regular file, respectively. A single case-equivalent note name is accepted;
 * multiple case-equivalent names are an error. Prevent concurrent changes to
 * the note, the entry, and its parents. On Unix and Windows the final note component is
 * opened without following links.
 */
int rpodlib_photodb_recovery_entry_read_note(const RpodlibPhotoDbRecoveryEntries *entries,
                                              size_t index, uint8_t **out_data, size_t *out_len);
/* Classify only the raw ending; no note or file contents are validated.
 * NO_END may mean an interrupted write or a legacy note. NULL with zero
 * length is an empty note; NULL with nonzero length is invalid. */
#define RPODLIB_PHOTODB_NOTE_ENDING_INVALID 0
#define RPODLIB_PHOTODB_NOTE_ENDING_NO_END 1
#define RPODLIB_PHOTODB_NOTE_ENDING_MARKED 2
#define RPODLIB_PHOTODB_NOTE_ENDING_TRUNCATED 3
int rpodlib_photodb_recovery_note_ending(const uint8_t *data, size_t len);
void rpodlib_photodb_recovery_entries_free(RpodlibPhotoDbRecoveryEntries *entries);

/**
 * Queue a copy of changed SysInfo for the next ordinary PhotoDB write. Passing
 * NULL clears the queue. Returns 1 for a valid PhotoDB handle, 0 otherwise.
 * The input is not consumed. A database failure or unconfirmed SysInfo
 * installation leaves it queued. A confirmed installation clears the queue,
 * including when PhotoDB or SysInfo cleanup fails. An explicit
 * write_with_sysinfo_status call does not alter this queue.
 */
int rpodlib_photodb_set_pending_sysinfo(RpodlibPhotoDb *db, const RpodlibFlatSysInfo *info);
/** Returns 1 if a changed SysInfo copy is queued, otherwise 0. */
int rpodlib_photodb_has_pending_sysinfo(const RpodlibPhotoDb *db);

/**
 * Write a PhotoDB using explicitly changed device information for format
 * discovery, then install SysInfo after the PhotoDB commits. Results 1 through
 * 4 indicate a committed PhotoDB; 2 indicates thumbnail cleanup failed, 3
 * indicates SysInfo failed, and 4 indicates both failed. Result 0 means the
 * PhotoDB write failed and can include an uncertain rollback. For results 3
 * and 4, SysInfo itself may already be committed or its rollback uncertain.
 * Passing info explicitly requests a write; the caller owns it and it is not
 * consumed. Borrowed PhotoDB pointers may be invalidated.
 */
int rpodlib_photodb_write_with_sysinfo_status(RpodlibPhotoDb *db, const RpodlibFlatSysInfo *info);

/**
 * Return an owned copy of the last PhotoDB write error, or NULL after success,
 * before any write, on NULL input, or on allocation failure. Free a non-NULL
 * result with rpodlib_string_free. All PhotoDB mountpoint write entry points update this value.
 */
char *rpodlib_photodb_last_write_error(const RpodlibPhotoDb *db);

/** Set PhotoDB byte order: 0 = little-endian, 1 = big-endian. */
int rpodlib_photodb_set_byte_order(RpodlibPhotoDb *db, int order);

/** Add a pending photo; returns its index or SIZE_MAX on failure. Decoding is deferred. */
size_t rpodlib_photodb_add_photo_from_file(RpodlibPhotoDb *db, const char *filename,
                                          int32_t position, uint32_t rotation);
size_t rpodlib_photodb_add_photo_from_data(RpodlibPhotoDb *db, const uint8_t *data,
                                          size_t len, int32_t position, uint32_t rotation);
/* Snapshot a live RGB/RGBA GdkPixbuf with the configured matching libraries.
 * The caller keeps ownership of the source. Returns the pending photo index
 * or SIZE_MAX on failure. Rotation and transformation take place at write. */
size_t rpodlib_photodb_add_photo_from_pixbuf(RpodlibPhotoDb *db, const void *pixbuf,
                                             int32_t position, uint32_t rotation);

/**
 * Serialize a PhotoDB to a binary blob.
 * On success writes the byte count to *out_len and returns the buffer.
 * Free the buffer with rpodlib_photodb_bytes_free(ptr, *out_len).
 * Returns NULL on NULL input or serialization error.
 * Pending thumbnail sources and their source-time bookkeeping are not included;
 * retain the in-memory PhotoDB until the device write commits.
 * Mirrors itdb_photodb_write() (binary path only).
 */
uint8_t *rpodlib_serialize_photo_db(const RpodlibPhotoDb *db, size_t *out_len);

/**
 * Free a byte buffer returned by rpodlib_serialize_photo_db.
 * len must match the value written by the serialize call.  NULL is a no-op.
 */
void rpodlib_photodb_bytes_free(uint8_t *ptr, size_t len);

/** Return the number of photos in the PhotoDB.  Returns 0 on NULL. */
size_t rpodlib_photodb_photo_count(const RpodlibPhotoDb *db);

/**
 * Return a borrowed pointer to the photo at idx, or NULL on bounds/NULL error.
 * Do NOT free with rpodlib_artwork_free.
 */
const RpodlibArtwork *rpodlib_photodb_photo_at(const RpodlibPhotoDb *db, size_t idx);

/**
 * Return the maximum photo/album ID in the PhotoDB.  Returns 0 on NULL.
 * Mirrors itdb_get_max_photo_id().
 */
int32_t rpodlib_photodb_max_photo_id(const RpodlibPhotoDb *db);

/** Return the number of albums in the PhotoDB.  Returns 0 on NULL. */
size_t rpodlib_photodb_album_count(const RpodlibPhotoDb *db);

/**
 * Return a borrowed pointer to the album at idx, or NULL on error.
 * Valid until the PhotoDb is mutated or freed.
 */
const RpodlibPhotoAlbum *rpodlib_photodb_album_at(const RpodlibPhotoDb *db, size_t idx);

/**
 * Find the album whose name matches name, or the master album (index 0) when
 * name is NULL.  Returns a borrowed pointer or NULL when not found.
 * Mirrors itdb_photodb_photoalbum_by_name().
 */
const RpodlibPhotoAlbum *rpodlib_photodb_album_by_name(const RpodlibPhotoDb *db,
                                                         const char *name);

/**
 * Create a new album named name and insert it at position pos (-1 to append).
 * Returns the index of the new album, or SIZE_MAX on error.
 * Mirrors itdb_photodb_photoalbum_create().
 */
size_t rpodlib_photodb_create_album(RpodlibPhotoDb *db, const char *name, int32_t pos);

/**
 * Remove the album at album_idx.  When remove_pics is non-zero the photos
 * in this album are removed from the database and all other albums.
 * Returns 1 on success, 0 on error.
 * Mirrors itdb_photodb_photoalbum_remove().
 */
int rpodlib_photodb_remove_album(RpodlibPhotoDb *db, size_t album_idx, int remove_pics);

/**
 * Add the photo at photo_idx (in db.photos) to the album at album_idx at
 * position pos (-1 to append).  Returns 1 on success, 0 on error.
 * Mirrors itdb_photodb_photoalbum_add_photo().
 */
int rpodlib_photodb_album_add_photo(RpodlibPhotoDb *db, size_t album_idx,
                                     size_t photo_idx, int32_t pos);

/**
 * Remove the photo at photo_idx from the album at album_idx.  Pass SIZE_MAX
 * for album_idx to remove from all albums and the master photo list (mirrors
 * the C NULL-album branch of itdb_photodb_remove_photo()).
 * Returns 1 on success, 0 on error.
 */
int rpodlib_photodb_remove_photo(RpodlibPhotoDb *db, size_t album_idx, size_t photo_idx);

/**
 * Return the album name as a heap-allocated string.
 * Free with rpodlib_string_free.  Returns NULL on NULL input.
 */
char *rpodlib_photoalbum_name(const RpodlibPhotoAlbum *album);

/**
 * Return the album type (0x01 = Photo Library master, 0x02 = normal).
 * Returns 0 on NULL input.
 */
uint8_t rpodlib_photoalbum_album_type(const RpodlibPhotoAlbum *album);

/** Return the number of photo members in the album.  Returns 0 on NULL. */
size_t rpodlib_photoalbum_member_count(const RpodlibPhotoAlbum *album);

/**
 * Return a borrowed pointer to the photo member at idx, or NULL on error.
 * Valid until the owning PhotoDb is mutated or freed.
 * Do NOT free with rpodlib_artwork_free.
 */
const RpodlibArtwork *rpodlib_photoalbum_member_at(const RpodlibPhotoAlbum *album,
                                                     size_t idx);

/* -------------------------------------------------------------------------
 * PhotoAlbum owned-handle lifecycle (two-step create + add pattern)
 * (mirrors itdb_photodb_photoalbum_new / _add / _unlink / _free)
 * ------------------------------------------------------------------------- */

/**
 * Opaque owned handle for a standalone PhotoAlbum not yet attached to a
 * RpodlibPhotoDb.
 *
 * Created by rpodlib_photodb_photoalbum_new; consumed by
 * rpodlib_photodb_album_add or freed by rpodlib_photodb_photoalbum_free.
 */
typedef struct RpodlibOwnedPhotoAlbum RpodlibOwnedPhotoAlbum;

/**
 * Create a standalone album named name with album_type = 2 (normal).
 * Returns NULL on NULL or invalid name.
 * Free with rpodlib_photodb_photoalbum_free or transfer ownership via
 * rpodlib_photodb_album_add.
 *
 * Mirrors itdb_photodb_photoalbum_new().
 */
RpodlibOwnedPhotoAlbum *rpodlib_photodb_photoalbum_new(const char *name);

/**
 * Free a standalone RpodlibOwnedPhotoAlbum handle.  NULL is a no-op.
 *
 * Mirrors itdb_photodb_photoalbum_free().
 */
void rpodlib_photodb_photoalbum_free(RpodlibOwnedPhotoAlbum *album);

/** Return the number of members in an owned album, or 0 for NULL. */
size_t rpodlib_photodb_owned_album_member_count(const RpodlibOwnedPhotoAlbum *album);

/**
 * Return 1 if the member can be reattached to db. Returns 0 for a removed
 * member, a foreign database, NULL input, or an out-of-range index.
 */
int rpodlib_photodb_owned_album_member_is_live(const RpodlibPhotoDb *db,
                                                const RpodlibOwnedPhotoAlbum *album,
                                                size_t index);

/**
 * Remove all owned-album members that cannot be reattached to db. Returns the
 * number removed, or SIZE_MAX for NULL input or a different origin handle.
 * On failure the album is unchanged. The DB is not modified; retained members
 * keep their order.
 */
size_t rpodlib_photodb_owned_album_prune_stale(const RpodlibPhotoDb *db,
                                               RpodlibOwnedPhotoAlbum *album);

/**
 * Remove one member by index from an owned album. Returns 1 on success, or 0
 * for NULL or an out-of-range index. The photo itself is not removed from a DB.
 */
int rpodlib_photodb_owned_album_remove_member(RpodlibOwnedPhotoAlbum *album, size_t index);

/**
 * Add album to db at position pos (0-based).  Pass pos = -1 to append.
 * On success ownership transfers; do not use or free album afterwards.
 * On failure the caller retains ownership and must free or retry it.
 * Albums detached from this handle can be reattached after writes while their
 * photos remain in the database. A removed photo is not rebound by ID.
 * Returns the album index on success, or SIZE_MAX for NULL input or an album
 * containing a photo that does not belong to this database.
 *
 * Mirrors itdb_photodb_photoalbum_add().
 */
size_t rpodlib_photodb_album_add(RpodlibPhotoDb *db,
                                  RpodlibOwnedPhotoAlbum *album,
                                  int pos);

/**
 * Remove the album at index album_idx from db without freeing it.
 * Returns an owned RpodlibOwnedPhotoAlbum handle the caller must later free
 * with rpodlib_photodb_photoalbum_free, or NULL on error.
 * All borrowed RpodlibPhotoAlbum pointers derived from db are invalidated.
 *
 * Mirrors itdb_photodb_photoalbum_unlink().
 */
RpodlibOwnedPhotoAlbum *rpodlib_photodb_album_unlink(RpodlibPhotoDb *db,
                                                       size_t album_idx);

#ifdef __cplusplus
}
#endif
