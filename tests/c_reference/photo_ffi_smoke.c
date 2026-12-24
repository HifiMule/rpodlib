/* End-to-end C caller for the public PhotoDB ABI. */
#include "rpodlib.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#include <windows.h>
#define LOAD(lib, name) GetProcAddress((HMODULE)(lib), (name))
#else
#include <dlfcn.h>
#include <sys/stat.h>
#include <unistd.h>
#define LOAD(lib, name) dlsym((lib), (name))
#endif

static int create_recovery_directory(const char *path) {
#ifdef _WIN32
    return CreateDirectoryA(path, NULL) != 0;
#else
    return mkdir(path, 0700) == 0;
#endif
}

static int remove_recovery_directory(const char *path) {
#ifdef _WIN32
    return RemoveDirectoryA(path) != 0;
#else
    return rmdir(path) == 0;
#endif
}

typedef RpodlibPhotoDb *(*parse_fn)(const char *);
typedef RpodlibPhotoDb *(*new_db_fn)(void);
typedef RpodlibPhotoDb *(*create_db_fn)(const char *);
typedef int (*set_mount_fn)(RpodlibPhotoDb *, const char *);
typedef char *(*get_mount_fn)(const RpodlibPhotoDb *);
typedef uint8_t *(*serialize_photo_fn)(const RpodlibPhotoDb *, size_t *);
typedef RpodlibPhotoDb *(*parse_photo_bytes_fn)(const uint8_t *, size_t);
typedef void (*free_db_fn)(RpodlibPhotoDb *);
typedef size_t (*count_fn)(const RpodlibPhotoDb *);
typedef int (*set_order_fn)(RpodlibPhotoDb *, int);
typedef int (*write_fn)(RpodlibPhotoDb *);
typedef int (*write_sysinfo_fn)(RpodlibPhotoDb *, const RpodlibFlatSysInfo *);
typedef int (*pending_sysinfo_fn)(RpodlibPhotoDb *, const RpodlibFlatSysInfo *);
typedef int (*has_pending_fn)(const RpodlibPhotoDb *);
typedef RpodlibPhotoDbRecoveryEntries *(*recovery_entries_fn)(const RpodlibPhotoDb *);
typedef size_t (*recovery_count_fn)(const RpodlibPhotoDbRecoveryEntries *);
typedef int (*recovery_kind_fn)(const RpodlibPhotoDbRecoveryEntries *, size_t);
typedef char *(*recovery_path_fn)(const RpodlibPhotoDbRecoveryEntries *, size_t);
typedef void (*recovery_free_fn)(RpodlibPhotoDbRecoveryEntries *);
typedef int (*recovery_read_fn)(const RpodlibPhotoDbRecoveryEntries *, size_t, uint8_t **, size_t *);
typedef void (*free_bytes_fn)(uint8_t *, size_t);
typedef int (*recovery_ending_fn)(const uint8_t *, size_t);
typedef RpodlibFlatSysInfo *(*flat_read_fn)(const char *);
typedef char *(*flat_get_fn)(const RpodlibFlatSysInfo *, const char *);
typedef RpodlibFlatSysInfo *(*flat_new_fn)(void);
typedef void (*flat_set_fn)(RpodlibFlatSysInfo *, const char *, const char *);
typedef void (*flat_free_fn)(RpodlibFlatSysInfo *);
typedef char *(*error_fn)(const RpodlibPhotoDb *);
typedef void (*free_string_fn)(char *);
typedef RpodlibOwnedPhotoAlbum *(*new_album_fn)(const char *);
typedef void (*free_album_fn)(RpodlibOwnedPhotoAlbum *);
typedef size_t (*add_album_fn)(RpodlibPhotoDb *, RpodlibOwnedPhotoAlbum *, int);
typedef RpodlibOwnedPhotoAlbum *(*unlink_fn)(RpodlibPhotoDb *, size_t);
typedef size_t (*owned_count_fn)(const RpodlibOwnedPhotoAlbum *);
typedef int (*member_live_fn)(const RpodlibPhotoDb *, const RpodlibOwnedPhotoAlbum *, size_t);
typedef int (*remove_member_fn)(RpodlibOwnedPhotoAlbum *, size_t);
typedef size_t (*prune_fn)(const RpodlibPhotoDb *, RpodlibOwnedPhotoAlbum *);
typedef size_t (*add_data_fn)(RpodlibPhotoDb *, const uint8_t *, size_t, int32_t, uint32_t);
typedef size_t (*create_album_fn)(RpodlibPhotoDb *, const char *, int32_t);
typedef int (*album_photo_fn)(RpodlibPhotoDb *, size_t, size_t, int32_t);
typedef int (*remove_photo_fn)(RpodlibPhotoDb *, size_t, size_t);
typedef int (*remove_album_fn)(RpodlibPhotoDb *, size_t, int);
typedef const RpodlibPhotoAlbum *(*album_at_fn)(const RpodlibPhotoDb *, size_t);
typedef const RpodlibArtwork *(*member_at_fn)(const RpodlibPhotoAlbum *, size_t);
typedef const RpodlibArtwork *(*photo_at_fn)(const RpodlibPhotoDb *, size_t);

#define REQUIRE(value) do { if (!(value)) { fprintf(stderr, "failed at line %d\n", __LINE__); return 1; } } while (0)

int main(int argc, char **argv) {
    char path[4096], renamed[4096], temporary[4096], note_path[4096];
    void *lib;
    RpodlibPhotoDb *db;
    RpodlibOwnedPhotoAlbum *album;
    RpodlibFlatSysInfo *info, *observed_info;
    char *message;
    FILE *file;
    if (argc != 4 && argc != 5) return 2;
#ifdef _WIN32
    HANDLE locks[10], info_lock;
    char locked_paths[10][4096], path3[4096];
    int i;
    lib = (void *)LoadLibraryExA(argv[1], NULL, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
#else
    lib = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
#endif
    REQUIRE(lib != NULL);
#define GET(type, variable, name) type variable = (type)LOAD(lib, name); REQUIRE(variable != NULL)
    GET(parse_fn, parse, "rpodlib_photodb_parse_from_mountpoint");
    GET(new_db_fn, new_db, "rpodlib_photodb_new");
    GET(create_db_fn, create_db, "rpodlib_photodb_create");
    GET(set_mount_fn, set_mount, "rpodlib_photodb_set_mountpoint");
    GET(get_mount_fn, get_mount, "rpodlib_photodb_get_mountpoint");
    GET(serialize_photo_fn, serialize_photo, "rpodlib_serialize_photo_db");
    GET(parse_photo_bytes_fn, parse_photo_bytes, "rpodlib_parse_photo_db");
    GET(free_db_fn, free_db, "rpodlib_photodb_free");
    GET(count_fn, album_count, "rpodlib_photodb_album_count");
    GET(set_order_fn, set_order, "rpodlib_photodb_set_byte_order");
    GET(write_fn, write_status, "rpodlib_photodb_write_to_mountpoint_status");
    GET(write_sysinfo_fn, write_sysinfo, "rpodlib_photodb_write_with_sysinfo_status");
    GET(pending_sysinfo_fn, set_pending, "rpodlib_photodb_set_pending_sysinfo");
    GET(has_pending_fn, has_pending, "rpodlib_photodb_has_pending_sysinfo");
    GET(recovery_entries_fn, recovery_entries, "rpodlib_photodb_recovery_entries");
    GET(recovery_count_fn, recovery_count, "rpodlib_photodb_recovery_entries_count");
    GET(recovery_kind_fn, recovery_kind, "rpodlib_photodb_recovery_entry_kind");
    GET(recovery_kind_fn, recovery_type, "rpodlib_photodb_recovery_entry_file_type");
    GET(recovery_path_fn, recovery_path, "rpodlib_photodb_recovery_entry_path");
    GET(recovery_free_fn, recovery_free, "rpodlib_photodb_recovery_entries_free");
    GET(recovery_read_fn, recovery_read, "rpodlib_photodb_recovery_entry_read_note");
    GET(free_bytes_fn, free_bytes, "rpodlib_photodb_bytes_free");
    GET(recovery_ending_fn, recovery_ending, "rpodlib_photodb_recovery_note_ending");
    REQUIRE(recovery_ending(NULL, 0) == RPODLIB_PHOTODB_NOTE_ENDING_NO_END);
    REQUIRE(recovery_ending(NULL, 1) == RPODLIB_PHOTODB_NOTE_ENDING_INVALID);
    REQUIRE(recovery_ending((const uint8_t *)RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER,
            sizeof(RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER) - 1) == RPODLIB_PHOTODB_NOTE_ENDING_MARKED);
    GET(flat_read_fn, flat_read, "rpodlib_flat_sysinfo_read");
    GET(flat_get_fn, flat_get, "rpodlib_flat_sysinfo_get");
    GET(flat_new_fn, flat_new, "rpodlib_flat_sysinfo_new");
    GET(flat_set_fn, flat_set, "rpodlib_flat_sysinfo_set");
    GET(flat_free_fn, flat_free, "rpodlib_flat_sysinfo_free");
    GET(error_fn, last_error, "rpodlib_photodb_last_write_error");
    GET(free_string_fn, free_string, "rpodlib_string_free");
    GET(new_album_fn, new_album, "rpodlib_photodb_photoalbum_new");
    GET(free_album_fn, free_album, "rpodlib_photodb_photoalbum_free");
    GET(add_album_fn, add_album, "rpodlib_photodb_album_add");
    GET(unlink_fn, unlink_album, "rpodlib_photodb_album_unlink");
    GET(owned_count_fn, owned_count, "rpodlib_photodb_owned_album_member_count");
    GET(member_live_fn, member_live, "rpodlib_photodb_owned_album_member_is_live");
    GET(remove_member_fn, remove_member, "rpodlib_photodb_owned_album_remove_member");
    GET(prune_fn, prune, "rpodlib_photodb_owned_album_prune_stale");
    GET(add_data_fn, add_data, "rpodlib_photodb_add_photo_from_data");
    GET(create_album_fn, create_album, "rpodlib_photodb_create_album");
    GET(album_photo_fn, album_photo, "rpodlib_photodb_album_add_photo");
    GET(remove_photo_fn, remove_photo, "rpodlib_photodb_remove_photo");
    GET(remove_album_fn, remove_album, "rpodlib_photodb_remove_album");
    GET(album_at_fn, album_at, "rpodlib_photodb_album_at");
    GET(member_at_fn, member_at, "rpodlib_photoalbum_member_at");
    GET(photo_at_fn, photo_at, "rpodlib_photodb_photo_at");
    { typedef RpodlibThumb *(*thumb_new_fn)(void);
      typedef void (*thumb_free_fn)(RpodlibThumb *);
      typedef RpodlibPixbufList *(*pixbufs_fn)(const RpodlibThumb *, const char *, int32_t, const RpodlibSysInfo *);
      typedef int32_t (*pixbuf_size_fn)(const RpodlibThumb *, const char *, int32_t, const RpodlibSysInfo *, int32_t, int32_t, RpodlibEncodedPreview *);
      typedef size_t (*pixbuf_count_fn)(const RpodlibPixbufList *);
      typedef int32_t (*pixbuf_at_fn)(const RpodlibPixbufList *, size_t, RpodlibEncodedPreview *);
      typedef void (*pixbuf_free_fn)(RpodlibPixbufList *);
      GET(thumb_new_fn, thumb_new, "rpodlib_thumb_ipod_new");
      GET(thumb_free_fn, thumb_free, "rpodlib_thumb_free");
      GET(pixbufs_fn, pixbufs, "rpodlib_thumb_to_pixbufs");
      GET(pixbuf_size_fn, pixbuf_size, "rpodlib_thumb_to_pixbuf_at_size");
      GET(pixbuf_count_fn, pixbuf_count, "rpodlib_pixbuf_list_count");
      GET(pixbuf_at_fn, pixbuf_at, "rpodlib_pixbuf_list_at");
      GET(pixbuf_free_fn, pixbuf_free, "rpodlib_pixbuf_list_free");
      RpodlibEncodedPreview out = {NULL, 123, 456, 3};
      RpodlibThumb *thumb = thumb_new();
      RpodlibPixbufList *list;
      REQUIRE(thumb != NULL);
      list = pixbufs(thumb, argv[2], 0, NULL);
      REQUIRE(list != NULL && pixbuf_count(list) == 0);
      REQUIRE(pixbuf_at(list, 0, &out) == 0);
      REQUIRE(pixbuf_size(thumb, argv[2], 0, NULL, -1, -1, &out) == 0);
      REQUIRE(out.pixels == NULL && out.width == 123 && out.height == 456 && out.channels == 3);
      REQUIRE(pixbufs(thumb, NULL, 0, NULL) == NULL);
      pixbuf_free(list); pixbuf_free(NULL); thumb_free(thumb); }
    { typedef RpodlibArtwork *(*artwork_new_fn)(void);
      typedef void (*artwork_free_fn)(RpodlibArtwork *);
      typedef int32_t (*artwork_pixbuf_fn)(RpodlibArtwork *, const void *, uint32_t);
      GET(artwork_new_fn, artwork_new, "rpodlib_artwork_new");
      GET(artwork_free_fn, artwork_free, "rpodlib_artwork_free");
      GET(artwork_pixbuf_fn, artwork_pixbuf, "rpodlib_artwork_set_thumb_from_pixbuf");
      RpodlibArtwork *artwork = artwork_new();
      REQUIRE(artwork != NULL);
      REQUIRE(artwork_pixbuf(artwork, NULL, 0) == 0);
      REQUIRE(artwork_pixbuf(NULL, NULL, 90) == 0);
      artwork_free(artwork); }
    { RpodlibPhotoDb *no_mountpoint = new_db();
      RpodlibFlatSysInfo *queued = flat_new();
      const char invalid_utf8[] = {(char)0xff, 0};
      char *mounted;
      REQUIRE(no_mountpoint != NULL && queued != NULL);
      REQUIRE(recovery_entries(no_mountpoint) == NULL && get_mount(no_mountpoint) == NULL);
      REQUIRE(set_mount(NULL, argv[2]) == 0 && get_mount(NULL) == NULL);
      REQUIRE(set_pending(no_mountpoint, queued) == 1 && set_mount(no_mountpoint, argv[2]) == 1);
      REQUIRE(set_mount(no_mountpoint, invalid_utf8) == 0);
      mounted = get_mount(no_mountpoint); REQUIRE(mounted != NULL && strcmp(mounted, argv[2]) == 0); free_string(mounted);
      REQUIRE(set_mount(no_mountpoint, NULL) == 1 && get_mount(no_mountpoint) == NULL);
      REQUIRE(write_status(no_mountpoint) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(no_mountpoint) == 1);
      REQUIRE(set_mount(no_mountpoint, argv[2]) == 1 && has_pending(no_mountpoint) == 1);
      flat_free(queued); free_db(no_mountpoint); }
    if (argc == 5 && strcmp(argv[4], "relocated") == 0) {
        uint8_t *bytes, *note = NULL;
        size_t length = 0, note_len = 0;
        RpodlibPhotoDbRecoveryEntries *snapshot;
        char *mounted;
        db = create_db(NULL); REQUIRE(db != NULL && set_order(db, atoi(argv[3])) == 1);
        bytes = serialize_photo(db, &length); REQUIRE(bytes != NULL && length > 0);
        free_db(db); db = parse_photo_bytes(bytes, length); free_bytes(bytes, length);
        REQUIRE(db != NULL && get_mount(db) == NULL && album_count(db) == 1);
        free_db(db);
        /* Also mount a parsed library with a detached album and shared members. */
        REQUIRE(snprintf(path, sizeof(path), "%s/seed.bin", argv[2]) > 0);
        file = fopen(path, "rb"); REQUIRE(file != NULL);
        REQUIRE(fseek(file, 0, SEEK_END) == 0);
        { long size = ftell(file); REQUIRE(size > 0 && fseek(file, 0, SEEK_SET) == 0);
          length = (size_t)size; bytes = (uint8_t *)malloc(length); REQUIRE(bytes != NULL);
          REQUIRE(fread(bytes, 1, length, file) == length && fclose(file) == 0); }
        db = parse_photo_bytes(bytes, length); free(bytes);
        REQUIRE(db != NULL && get_mount(db) == NULL && album_count(db) == 2 && photo_at(db, 0) != NULL);
        album = unlink_album(db, 1); REQUIRE(album != NULL && owned_count(album) == 2);
        info = flat_new(); REQUIRE(info != NULL);
        flat_set(info, "ModelNumStr", "MA623");
        flat_set(info, "TestKey", "relocated");
        REQUIRE(set_pending(db, info) == 1 && set_mount(db, argv[2]) == 1);
        mounted = get_mount(db); REQUIRE(mounted != NULL && strcmp(mounted, argv[2]) == 0); free_string(mounted);
        REQUIRE(snprintf(temporary, sizeof(temporary), "%s/Photos/.rpodlib-photo-relocated", argv[2]) > 0);
        REQUIRE(create_recovery_directory(temporary));
        REQUIRE(snprintf(note_path, sizeof(note_path), "%s/RECOVERY.TXT", temporary) > 0);
        file = fopen(note_path, "wb"); REQUIRE(file != NULL);
        REQUIRE(fwrite("inspect", 1, 7, file) == 7 && fclose(file) == 0);
        snapshot = recovery_entries(db); REQUIRE(snapshot != NULL && recovery_count(snapshot) == 1);
        REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ &&
                note_len == 7 && memcmp(note, "inspect", 7) == 0);
        free_bytes(note, note_len); recovery_free(snapshot);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
        REQUIRE(set_mount(db, NULL) == 1 && write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
        REQUIRE(set_mount(db, argv[2]) == 1 && has_pending(db) == 1);
        REQUIRE(remove(note_path) == 0 && remove_recovery_directory(temporary));
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && has_pending(db) == 0);
        REQUIRE(member_live(db, album, 0) == 1 && member_live(db, album, 1) == 1);
        REQUIRE(add_album(db, album, -1) == 1);
        REQUIRE(member_at(album_at(db, 1), 0) == photo_at(db, 0) &&
                member_at(album_at(db, 1), 1) == photo_at(db, 0));
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
        flat_free(info); free_db(db);
        puts("relocated=1");
#ifdef _WIN32
        REQUIRE(FreeLibrary((HMODULE)lib));
#else
        REQUIRE(dlclose(lib) == 0);
#endif
        return 0;
    }
    if (argc == 5 && strcmp(argv[4], "missing-stage") == 0) {
        RpodlibPhotoDbRecoveryEntries *snapshot;
        uint8_t *note = NULL;
        size_t note_len = 0;
        char *stage_path;
        REQUIRE(parse(argv[2]) == NULL);
        db = create_db(argv[2]); REQUIRE(db != NULL && album_count(db) == 1);
        REQUIRE(set_order(db, atoi(argv[3])) == 1);
        snapshot = recovery_entries(db); REQUIRE(snapshot != NULL && recovery_count(snapshot) == 1);
        REQUIRE(recovery_kind(snapshot, 0) == RPODLIB_PHOTODB_RECOVERY_PHOTO_DATABASE &&
                recovery_type(snapshot, 0) == RPODLIB_PHOTODB_RECOVERY_TYPE_DIRECTORY);
        stage_path = recovery_path(snapshot, 0); REQUIRE(stage_path != NULL);
        REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ &&
                note_len == sizeof("inspect retained backup") - 1 && memcmp(note, "inspect retained backup", note_len) == 0);
        free_bytes(note, note_len);
        info = flat_new(); REQUIRE(info != NULL);
        flat_set(info, "ModelNumStr", "MA146");
        REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
        message = last_error(db); REQUIRE(message != NULL && strstr(message, "pending recovery entry") != NULL);
        REQUIRE(snprintf(path, sizeof(path), "%s/previous", stage_path) > 0);
        REQUIRE(snprintf(renamed, sizeof(renamed), "%s/Photos/Photo Database", argv[2]) > 0);
        REQUIRE(rename(path, renamed) == 0);
        REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", stage_path) > 0);
        REQUIRE(remove(note_path) == 0 && remove_recovery_directory(stage_path));
        REQUIRE(recovery_count(snapshot) == 1);
        note = (uint8_t *)1; note_len = 99;
        REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR && note == NULL && note_len == 0);
        recovery_free(snapshot); free_string(stage_path);
        /* Case-sensitive filesystems can expose names that a device treats as
           equivalent. Each collision must block the write and preserve the queue. */
        {
            static const char *names[] = { "photos", "Photos/thumbs", "ipod_control", "iPod_Control/device" };
            static const char *errors[] = { "ambiguous Photos names", "ambiguous Thumbs names", "ambiguous iPod_Control names", "ambiguous Device names" };
            size_t i;
            for (i = 0; i < sizeof(names) / sizeof(names[0]); ++i) {
                REQUIRE(snprintf(temporary, sizeof(temporary), "%s/%s", argv[2], names[i]) > 0);
                if (create_recovery_directory(temporary)) {
                    char *collision;
                    REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
                    collision = last_error(db);
                    REQUIRE(collision != NULL && strstr(collision, errors[i]) != NULL);
                    free_string(collision);
                    REQUIRE(remove_recovery_directory(temporary));
                }
            }
        }
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && has_pending(db) == 0 && last_error(db) == NULL);
        REQUIRE(strstr(message, "pending recovery entry") != NULL); free_string(message);
        flat_free(info); free_db(db);
        puts("missing-stage=1");
#ifdef _WIN32
        REQUIRE(FreeLibrary((HMODULE)lib));
#else
        REQUIRE(dlclose(lib) == 0);
#endif
        return 0;
    }
    if (argc == 5) {
        REQUIRE(strcmp(argv[4], "seeded") == 0);
        db = parse(argv[2]); REQUIRE(db != NULL && album_count(db) == 2);
        REQUIRE(write_sysinfo(db, NULL) == RPODLIB_PHOTODB_WRITE_FAILED);
        message = last_error(db); REQUIRE(message != NULL && strstr(message, "SysInfo handle is null") != NULL);
        free_string(message);
        info = flat_new(); REQUIRE(info != NULL);
        flat_set(info, "ModelNumStr", "MA146");
        flat_set(info, "TestKey", "before");
        REQUIRE(write_sysinfo(db, info) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
        REQUIRE(has_pending(db) == 0 && set_pending(NULL, info) == 0 && has_pending(NULL) == 0);
        REQUIRE(recovery_entries(NULL) == NULL && recovery_count(NULL) == 0);
        REQUIRE(recovery_kind(NULL, 0) == RPODLIB_PHOTODB_RECOVERY_INVALID && recovery_path(NULL, 0) == NULL);
        REQUIRE(recovery_type(NULL, 0) == RPODLIB_PHOTODB_RECOVERY_TYPE_INVALID);
        { uint8_t *note = (uint8_t *)1; size_t len = 99;
          REQUIRE(recovery_read(NULL, 0, &note, &len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR && note == NULL && len == 0);
          REQUIRE(recovery_read(NULL, 0, NULL, &len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR && len == 0); }
        recovery_free(NULL);
        REQUIRE(snprintf(path, sizeof(path), "%s/iPod_Control/Device/SysInfo", argv[2]) > 0);
        file = fopen(path, "rb"); REQUIRE(file != NULL); REQUIRE(fclose(file) == 0);
        {
            RpodlibPhotoDbRecoveryEntries *snapshot, *fresh;
            const char incomplete[] = "PhotoDB recovery note; a missing end marker means this note may be incomplete.\n";
            const RpodlibArtwork *before = photo_at(db, 0);
            uint8_t *note = NULL;
            size_t note_len = 0;
            REQUIRE(snprintf(temporary, sizeof(temporary), "%s/Photos/.rpodlib-photo-dual", argv[2]) > 0);
            REQUIRE(snprintf(renamed, sizeof(renamed), "%s/iPod_Control/Device/.rpodlib-sysinfo-dual", argv[2]) > 0);
            REQUIRE(create_recovery_directory(temporary) && create_recovery_directory(renamed));
            REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", temporary) > 0);
            file = fopen(note_path, "wb"); REQUIRE(file != NULL);
            REQUIRE(fwrite(incomplete, 1, sizeof(incomplete) - 1, file) == sizeof(incomplete) - 1 && fclose(file) == 0);
            REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", renamed) > 0);
            file = fopen(note_path, "wb"); REQUIRE(file != NULL);
            REQUIRE(fwrite("sysinfo", 1, 7, file) == 7 && fclose(file) == 0);
            snapshot = recovery_entries(db); REQUIRE(snapshot != NULL && recovery_count(snapshot) == 2);
            REQUIRE(recovery_kind(snapshot, 0) == RPODLIB_PHOTODB_RECOVERY_PHOTO_DATABASE &&
                    recovery_kind(snapshot, 1) == RPODLIB_PHOTODB_RECOVERY_SYSINFO);
            REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ &&
                    note_len == sizeof(incomplete) - 1 && memcmp(note, incomplete, note_len) == 0);
            REQUIRE(recovery_ending(note, note_len) == RPODLIB_PHOTODB_NOTE_ENDING_NO_END);
            REQUIRE(note_len < sizeof(RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER) - 1 ||
                    memcmp(note + note_len - (sizeof(RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER) - 1),
                           RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER, sizeof(RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER) - 1) != 0);
            free_bytes(note, note_len); note = NULL; note_len = 0;
            REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", temporary) > 0);
            file = fopen(note_path, "ab"); REQUIRE(file != NULL);
            REQUIRE(fputs(RPODLIB_PHOTODB_RECOVERY_NOTE_TRUNCATED_MARKER, file) >= 0 &&
                    fputs(RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER, file) >= 0 && fclose(file) == 0);
            REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ);
            REQUIRE(recovery_ending(note, note_len) == RPODLIB_PHOTODB_NOTE_ENDING_TRUNCATED);
            {
                const size_t end_len = sizeof(RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER) - 1;
                const size_t trunc_len = sizeof(RPODLIB_PHOTODB_RECOVERY_NOTE_TRUNCATED_MARKER) - 1;
                REQUIRE(note_len >= end_len + trunc_len &&
                        memcmp(note + note_len - end_len, RPODLIB_PHOTODB_RECOVERY_NOTE_END_MARKER, end_len) == 0 &&
                        memcmp(note + note_len - end_len - trunc_len, RPODLIB_PHOTODB_RECOVERY_NOTE_TRUNCATED_MARKER, trunc_len) == 0);
            }
            free_bytes(note, note_len); note = NULL; note_len = 0;
            REQUIRE(recovery_read(snapshot, 1, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ &&
                    note_len == 7 && memcmp(note, "sysinfo", 7) == 0);
            free_bytes(note, note_len);
            REQUIRE(set_pending(db, info) == 1 && write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
            REQUIRE(photo_at(db, 0) == before);
            REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", renamed) > 0);
            REQUIRE(remove(note_path) == 0 && remove_recovery_directory(renamed));
            fresh = recovery_entries(db); REQUIRE(fresh != NULL && recovery_count(fresh) == 1 &&
                recovery_kind(fresh, 0) == RPODLIB_PHOTODB_RECOVERY_PHOTO_DATABASE);
            recovery_free(fresh);
            REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
            REQUIRE(photo_at(db, 0) == before);
            REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", temporary) > 0);
            REQUIRE(remove(note_path) == 0);
            /* A note replaced by a directory is an error, even for an old snapshot. */
            REQUIRE(create_recovery_directory(note_path));
            note = (uint8_t *)1; note_len = 99;
            REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR &&
                    note == NULL && note_len == 0);
            REQUIRE(remove_recovery_directory(note_path) && remove_recovery_directory(temporary));
            REQUIRE(recovery_count(snapshot) == 2); recovery_free(snapshot);
            /* Competing capability files must not silently change the formats
               used for thumbnail planning and cleanup. */
            REQUIRE(snprintf(note_path, sizeof(note_path), "%s/iPod_Control/Device/sysinfoextended", argv[2]) > 0);
            file = fopen(note_path, "rb");
            if (file != NULL) {
                REQUIRE(fclose(file) == 0);
            } else {
                file = fopen(note_path, "wb"); REQUIRE(file != NULL && fclose(file) == 0);
                REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
                { char *collision = last_error(db); REQUIRE(collision != NULL &&
                    strstr(collision, "ambiguous SysInfoExtended names") != NULL); free_string(collision); }
                REQUIRE(photo_at(db, 0) == before && remove(note_path) == 0);
            }
            REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && has_pending(db) == 0 && last_error(db) == NULL);
        }
        {
            const char *entries[] = {"iPod_Control/Device/.rpodlib-sysinfo-interrupted", "Photos/.rpodlib-photo-interrupted"};
            int k;
            for (k = 0; k < 2; k++) {
                const RpodlibArtwork *before = photo_at(db, 0);
                RpodlibPhotoDbRecoveryEntries *snapshot;
                char *entry_path;
                REQUIRE(snprintf(temporary, sizeof(temporary), "%s/%s", argv[2], entries[k]) > 0);
                if (k == 0) {
                    const unsigned char note[] = {'n', 0, 'x'};
                    REQUIRE(create_recovery_directory(temporary));
                    REQUIRE(snprintf(note_path, sizeof(note_path), "%s/recovery.txt", temporary) > 0);
                    file = fopen(note_path, "wb"); REQUIRE(file != NULL);
                    REQUIRE(fwrite(note, 1, sizeof(note), file) == sizeof(note)); REQUIRE(fclose(file) == 0);
                } else {
                    file = fopen(temporary, "wb"); REQUIRE(file != NULL);
                    REQUIRE(fwrite("held", 1, 4, file) == 4); REQUIRE(fclose(file) == 0);
                }
                snapshot = recovery_entries(db);
                REQUIRE(snapshot != NULL && recovery_count(snapshot) == 1);
                REQUIRE(recovery_kind(snapshot, 0) == (k == 0 ? RPODLIB_PHOTODB_RECOVERY_SYSINFO : RPODLIB_PHOTODB_RECOVERY_PHOTO_DATABASE));
                REQUIRE(recovery_kind(snapshot, 1) == RPODLIB_PHOTODB_RECOVERY_INVALID && recovery_path(snapshot, 1) == NULL);
                REQUIRE(recovery_type(snapshot, 0) == (k == 0 ? RPODLIB_PHOTODB_RECOVERY_TYPE_DIRECTORY : RPODLIB_PHOTODB_RECOVERY_TYPE_FILE) &&
                        recovery_type(snapshot, 1) == RPODLIB_PHOTODB_RECOVERY_TYPE_INVALID);
                {
                    uint8_t *note = (uint8_t *)1;
                    size_t note_len = 99;
                    int status = recovery_read(snapshot, 0, &note, &note_len);
                    if (k == 0) {
                        REQUIRE(status == RPODLIB_PHOTODB_RECOVERY_NOTE_READ && note != NULL && note_len == 3 &&
                                note[0] == 'n' && note[1] == 0 && note[2] == 'x');
                        free_bytes(note, note_len);
                    } else {
                        REQUIRE(status == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR && note == NULL && note_len == 0);
                    }
                }
                entry_path = recovery_path(snapshot, 0); REQUIRE(entry_path != NULL);
                REQUIRE(strstr(entry_path, k == 0 ? ".rpodlib-sysinfo-interrupted" : ".rpodlib-photo-interrupted") != NULL);
                REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
                REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
                message = last_error(db); REQUIRE(message != NULL && strstr(message, "pending recovery entry") != NULL);
                REQUIRE(photo_at(db, 0) == before);
                if (k == 0) {
                    uint8_t *note = (uint8_t *)1;
                    size_t note_len = 99;
                    REQUIRE(remove(note_path) == 0);
                    REQUIRE(snprintf(renamed, sizeof(renamed), "%s/RECOVERY.TXT", temporary) > 0);
                    file = fopen(renamed, "wb"); REQUIRE(file != NULL);
                    REQUIRE(fwrite("case", 1, 4, file) == 4 && fclose(file) == 0);
                    REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ &&
                            note_len == 4 && memcmp(note, "case", 4) == 0);
                    free_bytes(note, note_len);
                    file = fopen(note_path, "rb");
                    if (file != NULL) {
                        REQUIRE(fclose(file) == 0);
                    } else {
                        file = fopen(note_path, "wb"); REQUIRE(file != NULL && fclose(file) == 0);
                        note = (uint8_t *)1; note_len = 99;
                        REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR &&
                                note == NULL && note_len == 0);
                        REQUIRE(remove(note_path) == 0);
                    }
                    REQUIRE(remove(renamed) == 0);
                    file = fopen(note_path, "wb"); REQUIRE(file != NULL && fclose(file) == 0);
                    REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ && note != NULL && note_len == 0);
                    free_bytes(note, note_len);
                    file = fopen(note_path, "wb"); REQUIRE(file != NULL);
                    REQUIRE(fseek(file, (long)RPODLIB_PHOTODB_RECOVERY_NOTE_MAX_BYTES - 1, SEEK_SET) == 0);
                    REQUIRE(fputc('X', file) != EOF && fclose(file) == 0);
                    note = (uint8_t *)1; note_len = 99;
                    REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_READ &&
                            note != NULL && note_len == RPODLIB_PHOTODB_RECOVERY_NOTE_MAX_BYTES &&
                            note[0] == 0 && note[note_len - 1] == 'X');
                    free_bytes(note, note_len);
                    file = fopen(note_path, "ab"); REQUIRE(file != NULL);
                    REQUIRE(fputc('Y', file) != EOF && fclose(file) == 0);
                    note = (uint8_t *)1; note_len = 99;
                    REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR && note == NULL && note_len == 0);
                    REQUIRE(remove(note_path) == 0);
                    note = (uint8_t *)1; note_len = 99;
                    REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ABSENT && note == NULL && note_len == 0);
                    REQUIRE(remove_recovery_directory(temporary));
                } else {
                    REQUIRE(remove(temporary) == 0);
                }
                REQUIRE(recovery_count(snapshot) == 1 && recovery_kind(snapshot, 0) != RPODLIB_PHOTODB_RECOVERY_INVALID &&
                        recovery_type(snapshot, 0) == (k == 0 ? RPODLIB_PHOTODB_RECOVERY_TYPE_DIRECTORY : RPODLIB_PHOTODB_RECOVERY_TYPE_FILE));
                { uint8_t *note = (uint8_t *)1; size_t note_len = 99;
                  REQUIRE(recovery_read(snapshot, 0, &note, &note_len) == RPODLIB_PHOTODB_RECOVERY_NOTE_ERROR && note == NULL && note_len == 0); }
                recovery_free(snapshot);
                REQUIRE(strstr(entry_path, "interrupted") != NULL); free_string(entry_path);
                { RpodlibPhotoDbRecoveryEntries *fresh = recovery_entries(db); REQUIRE(fresh != NULL && recovery_count(fresh) == 0); recovery_free(fresh); }
                REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && has_pending(db) == 0 && last_error(db) == NULL);
                free_string(message);
            }
        }
#ifndef _WIN32
        REQUIRE(snprintf(renamed, sizeof(renamed), "%s/iPod_Control/Device/sYsInFo", argv[2]) > 0);
        file = fopen(renamed, "rb");
        if (file != NULL) {
            REQUIRE(fclose(file) == 0);
        } else {
            file = fopen(renamed, "wb"); REQUIRE(file != NULL);
            REQUIRE(fwrite("other", 1, 5, file) == 5); REQUIRE(fclose(file) == 0);
            REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
            REQUIRE(write_sysinfo(db, info) == RPODLIB_PHOTODB_WRITE_COMMITTED_SYSINFO_FAILED);
            REQUIRE(has_pending(db) == 1);
            REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMMITTED_SYSINFO_FAILED);
            REQUIRE(has_pending(db) == 1);
            message = last_error(db);
            REQUIRE(message != NULL && strstr(message, "ambiguous SysInfo names") != NULL &&
                    strstr(message, "sYsInFo") != NULL);
            REQUIRE(remove(renamed) == 0);
            REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
            REQUIRE(has_pending(db) == 0);
            free_string(message);
        }
#endif
#ifdef _WIN32
        flat_set(info, "TestKey", "middle");
        REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
        flat_set(info, "TestKey", "after");
        /* An explicit write neither consumes nor replaces the queued copy. */
        REQUIRE(write_sysinfo(db, info) == RPODLIB_PHOTODB_WRITE_COMPLETE && has_pending(db) == 1);
        info_lock = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        REQUIRE(info_lock != INVALID_HANDLE_VALUE);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMMITTED_SYSINFO_FAILED && has_pending(db) == 1);
        message = last_error(db); REQUIRE(message != NULL && strstr(message, "SysInfo") != NULL);
        REQUIRE(CloseHandle(info_lock));
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL && has_pending(db) == 0);
        observed_info = flat_read(argv[2]); REQUIRE(observed_info != NULL);
        { char *value = flat_get(observed_info, "TestKey"); REQUIRE(value != NULL && strcmp(value, "middle") == 0); free_string(value); }
        flat_free(observed_info);
        REQUIRE(strstr(message, "SysInfo") != NULL); free_string(message);
        /* Thumbnail cleanup alone is distinct from a SysInfo failure. */
        REQUIRE(snprintf(locked_paths[0], sizeof(locked_paths[0]), "%s/Photos/Thumbs/F10_47.ithmb", argv[2]) > 0);
        file = fopen(locked_paths[0], "wb"); REQUIRE(file != NULL);
        REQUIRE(fwrite("orphan", 1, 6, file) == 6); REQUIRE(fclose(file) == 0);
        locks[0] = CreateFileA(locked_paths[0], GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                               NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        REQUIRE(locks[0] != INVALID_HANDLE_VALUE);
        REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMMITTED_CLEANUP_FAILED && has_pending(db) == 0);
        message = last_error(db); REQUIRE(message != NULL && strstr(message, "F10_47.ithmb") != NULL);
        REQUIRE(CloseHandle(locks[0]));
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
        free_string(message);
#endif
        flat_set(info, "TestKey", "after");
        REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
        album = unlink_album(db, 1); REQUIRE(album != NULL && owned_count(album) == 3);
        REQUIRE(remove_photo(db, SIZE_MAX, 0) == 1);
        REQUIRE(remove_photo(db, SIZE_MAX, 0) == 1);
        REQUIRE(member_live(db, album, 0) == 0 && member_live(db, album, 1) == 1 &&
                member_live(db, album, 2) == 0);
#ifdef _WIN32
        for (i = 0; i < 2; i++) {
            REQUIRE(snprintf(locked_paths[i], sizeof(locked_paths[i]),
                             "%s/Photos/Thumbs/F10_%d.ithmb", argv[2], 48 + i) > 0);
            file = fopen(locked_paths[i], "wb"); REQUIRE(file != NULL);
            REQUIRE(fwrite("orphan", 1, 6, file) == 6); REQUIRE(fclose(file) == 0);
            locks[i] = CreateFileA(locked_paths[i], GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                   NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
            REQUIRE(locks[i] != INVALID_HANDLE_VALUE);
        }
        info_lock = CreateFileA(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                                NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        REQUIRE(info_lock != INVALID_HANDLE_VALUE);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMMITTED_CLEANUP_AND_SYSINFO_FAILED && has_pending(db) == 1);
        message = last_error(db);
        REQUIRE(message != NULL && strstr(message, "F10_48.ithmb") != NULL &&
                strstr(message, "F10_49.ithmb") != NULL && strstr(message, "SysInfo") != NULL);
#else
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && has_pending(db) == 0);
        message = NULL;
#endif
        /* Even after a committed cleanup error and a failed SysInfo write,
           the surviving detached member must refer to the committed photo. */
        REQUIRE(member_live(db, album, 0) == 0 && member_live(db, album, 1) == 1 &&
                member_live(db, album, 2) == 0);
        REQUIRE(add_album(db, album, -1) == SIZE_MAX);
        REQUIRE(prune(db, album) == 2 && owned_count(album) == 1);
        REQUIRE(add_album(db, album, -1) == 1);
        REQUIRE(member_at(album_at(db, 1), 0) == photo_at(db, 0));
#ifdef _WIN32
        for (i = 0; i < 2; i++) REQUIRE(CloseHandle(locks[i]));
        REQUIRE(CloseHandle(info_lock));
#endif
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL && has_pending(db) == 0);
        REQUIRE(member_at(album_at(db, 1), 0) == photo_at(db, 0));
        {
            RpodlibPhotoDbRecoveryEntries *empty = recovery_entries(db);
            REQUIRE(empty != NULL && recovery_count(empty) == 0);
            free_db(db);
            REQUIRE(recovery_count(empty) == 0);
            recovery_free(empty);
        }
        flat_free(info);
        if (message != NULL) { REQUIRE(strstr(message, "F10_48.ithmb") != NULL); free_string(message); }
        puts("seeded=1");
#ifdef _WIN32
        REQUIRE(FreeLibrary((HMODULE)lib));
#else
        REQUIRE(dlclose(lib) == 0);
#endif
        return 0;
    }
    REQUIRE(write_sysinfo(NULL, NULL) == RPODLIB_PHOTODB_WRITE_FAILED);
    REQUIRE(write_status(NULL) == RPODLIB_PHOTODB_WRITE_FAILED);
    REQUIRE(last_error(NULL) == NULL);
    db = parse(argv[2]);
    REQUIRE(db != NULL && album_count(db) == 1);
    REQUIRE(set_order(db, atoi(argv[3])) == 1);
    REQUIRE(last_error(db) == NULL);
    REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE);
    REQUIRE(last_error(db) == NULL);
    /* Preserve a case-repaired existing name across subsequent writes. */
    REQUIRE(snprintf(path, sizeof(path), "%s/Photos/Photo Database", argv[2]) > 0);
    REQUIRE(snprintf(temporary, sizeof(temporary), "%s/Photos/photo-temp", argv[2]) > 0);
    REQUIRE(snprintf(renamed, sizeof(renamed), "%s/Photos/pHoTo dAtAbAsE", argv[2]) > 0);
    REQUIRE(rename(path, temporary) == 0);
    REQUIRE(rename(temporary, renamed) == 0);
    REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
    file = fopen(renamed, "rb"); REQUIRE(file != NULL); REQUIRE(fclose(file) == 0);
#ifndef _WIN32
    /* Only create a second spelling when this filesystem distinguishes it. */
    file = fopen(path, "rb");
    if (file != NULL) {
        REQUIRE(fclose(file) == 0);
    } else {
        long length;
        unsigned char *original;
        file = fopen(renamed, "rb"); REQUIRE(file != NULL);
        REQUIRE(fseek(file, 0, SEEK_END) == 0);
        length = ftell(file); REQUIRE(length > 0);
        REQUIRE(fseek(file, 0, SEEK_SET) == 0);
        original = (unsigned char *)malloc((size_t)length); REQUIRE(original != NULL);
        REQUIRE(fread(original, 1, (size_t)length, file) == (size_t)length);
        REQUIRE(fclose(file) == 0);
        file = fopen(path, "wb"); REQUIRE(file != NULL);
        REQUIRE(fwrite(original, 1, (size_t)length, file) == (size_t)length);
        REQUIRE(fclose(file) == 0); free(original);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED);
        message = last_error(db);
        REQUIRE(message != NULL && strstr(message, "ambiguous Photo Database names") != NULL &&
                strstr(message, "pHoTo dAtAbAsE") != NULL);
        REQUIRE(remove(path) == 0);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
        REQUIRE(strstr(message, "ambiguous Photo Database names") != NULL);
        free_string(message);
    }
#endif
    album = new_album("Detached");
    REQUIRE(album != NULL && add_album(db, album, -1) == 1);
    album = unlink_album(db, 1);
    REQUIRE(album != NULL && owned_count(album) == 0);
    REQUIRE(member_live(db, album, 0) == 0 && remove_member(album, 0) == 0);
    free_album(album);
    {
        const uint8_t pending = 1;
        /* On a case-sensitive filesystem ambiguous timezone sources must not
           create a photo with an arbitrarily selected timestamp. */
        REQUIRE(snprintf(temporary, sizeof(temporary), "%s/iPod_Control/Device/Preferences", argv[2]) > 0);
        REQUIRE(snprintf(renamed, sizeof(renamed), "%s/iPod_Control/Device/preferences", argv[2]) > 0);
        file = fopen(temporary, "wb"); REQUIRE(file != NULL && fclose(file) == 0);
        file = fopen(renamed, "rb");
        if (file != NULL) {
            REQUIRE(fclose(file) == 0);
        } else {
            file = fopen(renamed, "wb"); REQUIRE(file != NULL && fclose(file) == 0);
            REQUIRE(add_data(db, &pending, 1, -1, 0) == SIZE_MAX);
            REQUIRE(remove(renamed) == 0);
        }
        REQUIRE(remove(temporary) == 0);
        REQUIRE(add_data(db, &pending, 1, -1, 0) == 0);
        REQUIRE(add_data(db, &pending, 1, -1, 0) == 1);
        REQUIRE(add_data(db, &pending, 1, -1, 0) == 2);
        REQUIRE(create_album(db, "Recovery", -1) == 1);
        REQUIRE(album_photo(db, 1, 0, -1) == 1);
        REQUIRE(album_photo(db, 1, 2, -1) == 1);
        REQUIRE(album_photo(db, 1, 1, -1) == 1);
        REQUIRE(album_photo(db, 1, 2, -1) == 1);
        album = unlink_album(db, 1); REQUIRE(album != NULL);
        REQUIRE(remove_photo(db, SIZE_MAX, 0) == 1);
        REQUIRE(member_live(db, album, 0) == 0 && member_live(db, album, 1) == 1);
        {
            RpodlibPhotoDb *foreign = parse(argv[2]);
            REQUIRE(foreign != NULL);
            REQUIRE(prune(foreign, album) == SIZE_MAX && owned_count(album) == 4);
            free_db(foreign);
        }
        REQUIRE(prune(db, album) == 1 && owned_count(album) == 3);
        REQUIRE(prune(db, album) == 0 && add_album(db, album, -1) == 1);
        REQUIRE(member_at(album_at(db, 1), 0) == photo_at(db, 1));
        REQUIRE(member_at(album_at(db, 1), 1) == photo_at(db, 0));
        REQUIRE(member_at(album_at(db, 1), 2) == photo_at(db, 1));
        REQUIRE(remove_photo(db, SIZE_MAX, 0) == 1);
        REQUIRE(remove_photo(db, SIZE_MAX, 0) == 1);
        REQUIRE(remove_album(db, 1, 0) == 1);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE);
    }
#ifdef _WIN32
    for (i = 0; i < 10; i++) {
        REQUIRE(snprintf(locked_paths[i], sizeof(locked_paths[i]),
                         "%s/Photos/Thumbs/F10_%d.ithmb", argv[2], 40 + i) > 0);
        file = fopen(locked_paths[i], "wb"); REQUIRE(file != NULL);
        REQUIRE(fwrite("orphan", 1, 6, file) == 6); REQUIRE(fclose(file) == 0);
        locks[i] = CreateFileA(locked_paths[i], GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                               NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        REQUIRE(locks[i] != INVALID_HANDLE_VALUE);
    }
    REQUIRE(snprintf(path3, sizeof(path3), "%s/Photos/Thumbs/F10_39.ithmb", argv[2]) > 0);
    file = fopen(path3, "wb"); REQUIRE(file != NULL);
    REQUIRE(fwrite("orphan", 1, 6, file) == 6); REQUIRE(fclose(file) == 0);
    REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMMITTED_CLEANUP_FAILED);
    message = last_error(db);
    REQUIRE(message != NULL && strstr(message, "F10_40.ithmb") != NULL &&
            strstr(message, "F10_47.ithmb") != NULL &&
            strstr(message, "2 additional thumbnail cleanup failures") != NULL);
    REQUIRE(GetFileAttributesA(path3) == INVALID_FILE_ATTRIBUTES);
    for (i = 0; i < 10; i++) REQUIRE(CloseHandle(locks[i]));
    REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
    REQUIRE(strstr(message, "F10_40.ithmb") != NULL);
    free_string(message);
#endif
    REQUIRE(snprintf(path, sizeof(path), "%s/Photos/pHoTo dAtAbAsE", argv[2]) > 0);
    {
        long length;
        unsigned char *original;
        file = fopen(path, "rb"); REQUIRE(file != NULL);
        REQUIRE(fseek(file, 0, SEEK_END) == 0);
        length = ftell(file); REQUIRE(length > 0);
        REQUIRE(fseek(file, 0, SEEK_SET) == 0);
        original = (unsigned char *)malloc((size_t)length); REQUIRE(original != NULL);
        REQUIRE(fread(original, 1, (size_t)length, file) == (size_t)length);
        REQUIRE(fclose(file) == 0);
        file = fopen(path, "wb"); REQUIRE(file != NULL);
        REQUIRE(fwrite("corrupt", 1, 7, file) == 7); REQUIRE(fclose(file) == 0);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED);
        message = last_error(db); REQUIRE(message != NULL && message[0] != '\0');
        info = flat_new(); REQUIRE(info != NULL);
        flat_set(info, "TestKey", "must-not-be-written");
        REQUIRE(write_sysinfo(db, info) == RPODLIB_PHOTODB_WRITE_FAILED);
        REQUIRE(set_pending(db, info) == 1 && has_pending(db) == 1);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_FAILED && has_pending(db) == 1);
        REQUIRE(set_pending(db, NULL) == 1 && has_pending(db) == 0);
        REQUIRE(snprintf(temporary, sizeof(temporary), "%s/iPod_Control/Device/SysInfo", argv[2]) > 0);
        file = fopen(temporary, "rb"); REQUIRE(file == NULL);
        flat_free(info);
        file = fopen(path, "wb"); REQUIRE(file != NULL);
        REQUIRE(fwrite(original, 1, (size_t)length, file) == (size_t)length);
        REQUIRE(fclose(file) == 0); free(original);
        REQUIRE(write_status(db) == RPODLIB_PHOTODB_WRITE_COMPLETE && last_error(db) == NULL);
        REQUIRE(message[0] != '\0');
        free_db(db);
        REQUIRE(message[0] != '\0'); free_string(message);
    }
    puts("initialized=1;complete=1;invalid=0");
#ifdef _WIN32
    REQUIRE(FreeLibrary((HMODULE)lib));
#else
    REQUIRE(dlclose(lib) == 0);
#endif
    return 0;
}
