/* Exercise the upstream public PhotoDB writer. The test owns the mountpoint. */
#include "itdb.h"
#include "db-itunes-parser.h"
#include "itdb_device.h"
#include "itdb_thumb.h"
#include <stddef.h>
#include <stdio.h>
#include <string.h>

static int add_photo(Itdb_PhotoDB *db, const char *path, GError **error)
{
    Itdb_Artwork *photo = itdb_photodb_add_photo(db, path, -1, 0, error);
    if (!photo) return 0;
    /* Use libgpod's unset-date sentinel on both sides. */
    photo->creation_date = 0;
    photo->digitized_date = 0;
    return 1;
}

static int inspect_thumbnails(Itdb_PhotoDB *db)
{
    GList *photo;
    for (photo = db->photos; photo; photo = photo->next) {
        Itdb_Artwork *artwork = photo->data;
        Itdb_Thumb_Ipod *thumbnail = (Itdb_Thumb_Ipod *)artwork->thumbnail;
        GList *item;
        if (!thumbnail || thumbnail->parent.data_type != ITDB_THUMB_TYPE_IPOD) return 2;
        for (item = thumbnail->thumbs; item; item = item->next) {
            Itdb_Thumb_Ipod_Item *thumb = item->data;
            if (!thumb->format || !thumb->filename) return 2;
            printf("%d %u %u %s\n", thumb->format->format_id, thumb->offset,
                   thumb->size, thumb->filename);
        }
    }
    return 0;
}

static int inspect_album_names(Itdb_PhotoDB *db)
{
    GList *entry;
    for (entry = db->photoalbums; entry; entry = entry->next) {
        Itdb_PhotoAlbum *album = entry->data;
        if (!album->name) return 2;
        puts(album->name);
    }
    return 0;
}

static int inspect_members(Itdb_PhotoDB *db)
{
    GList *entry;
    for (entry = db->photoalbums; entry; entry = entry->next) {
        Itdb_PhotoAlbum *album = entry->data;
        GList *member;
        if (!album->name) return 2;
        printf("%s:", album->name);
        for (member = album->members; member; member = member->next) {
            Itdb_Artwork *photo = member->data;
            if (!photo) return 2;
            printf(" %u", photo->id);
        }
        putchar('\n');
    }
    return 0;
}

static int write_track_artwork(const char *mount, const char *path)
{
    Itdb_iTunesDB *db = itdb_new();
    Itdb_Playlist *playlist = itdb_playlist_new("Device", FALSE);
    Itdb_Track *file_track = itdb_track_new();
    Itdb_Track *data_track = itdb_track_new();
    GError *error = NULL;
    gchar *bytes = NULL;
    gsize length = 0;
    int ok;

    itdb_set_mountpoint(db, mount);
    itdb_playlist_set_mpl(playlist);
    itdb_playlist_add(db, playlist, -1);
    file_track->dbid = 101;
    data_track->dbid = 102;
    itdb_track_add(db, file_track, -1);
    itdb_track_add(db, data_track, -1);
    itdb_playlist_add_track(playlist, file_track, -1);
    itdb_playlist_add_track(playlist, data_track, -1);
    ok = g_file_get_contents(path, &bytes, &length, &error) &&
         itdb_track_set_thumbnails(file_track, path) &&
         itdb_track_set_thumbnails_from_data(data_track, (const guchar *)bytes, length) &&
         itdb_write(db, &error);
    if (!ok) {
        fprintf(stderr, "Could not write track artwork: %s\n", error ? error->message : "no error");
    }
    g_clear_error(&error);
    g_free(bytes);
    itdb_free(db);
    return ok ? 0 : 2;
}

static int inspect_track_thumbnails(const char *mount)
{
    GError *error = NULL;
    Itdb_iTunesDB *db = itdb_parse(mount, &error);
    GList *entry;
    if (!db) {
        fprintf(stderr, "Could not read iTunesDB: %s\n", error ? error->message : "no error");
        g_clear_error(&error);
        return 2;
    }
    for (entry = db->tracks; entry; entry = entry->next) {
        Itdb_Track *track = entry->data;
        printf("%" G_GUINT64_FORMAT " %d\n", track->dbid, itdb_track_has_thumbnails(track) != 0);
    }
    itdb_free(db);
    return 0;
}

/* Dump the track <-> artwork wiring after itdb_parse ran
 * mhfd_associate_itunesdb_artwork on the mount's ArtworkDB. */
static int inspect_association(const char *mount)
{
    GError *error = NULL;
    Itdb_iTunesDB *db = itdb_parse(mount, &error);
    GList *entry;
    if (!db) {
        fprintf(stderr, "Could not read iTunesDB: %s\n", error ? error->message : "no error");
        g_clear_error(&error);
        return 2;
    }
    for (entry = db->tracks; entry; entry = entry->next) {
        Itdb_Track *track = entry->data;
        int has = itdb_track_has_thumbnails(track) != 0;
        printf("%" G_GUINT64_FORMAT " %u %d %u\n", track->dbid, track->mhii_link,
               track->has_artwork, (has && track->artwork) ? track->artwork->id : 0);
    }
    itdb_free(db);
    return 0;
}

static int rewrite_track_artwork(const char *mount, int remove_first)
{
    GError *error = NULL;
    Itdb_iTunesDB *db = itdb_parse(mount, &error);
    int ok = 0;
    if (db) {
        if (remove_first && db->tracks) {
            itdb_track_remove_thumbnails(db->tracks->data);
        }
        ok = itdb_write(db, &error);
        itdb_free(db);
    }
    if (!ok) {
        fprintf(stderr, "Could not rewrite track artwork: %s\n", error ? error->message : "no error");
    }
    g_clear_error(&error);
    return ok ? 0 : 2;
}

static int replace_track_artwork(const char *mount, const char *path, int replace_last)
{
    GError *error = NULL;
    Itdb_iTunesDB *db = itdb_parse(mount, &error);
    int ok = 0;
    if (db && db->tracks) {
        GList *entry = replace_last ? g_list_last(db->tracks) : db->tracks;
        ok = itdb_track_set_thumbnails(entry->data, path) && itdb_write(db, &error);
    }
    if (!ok) {
        fprintf(stderr, "Could not replace track artwork: %s\n", error ? error->message : "no error");
    }
    g_clear_error(&error);
    if (db) itdb_free(db);
    return ok ? 0 : 2;
}

int main(int argc, char **argv)
{
    Itdb_PhotoDB *db;
    Itdb_PhotoAlbum *album;
    GError *error = NULL;
    int create, metadata, ok;
    if (argc == 2 && strcmp(argv[1], "layout") == 0) {
        printf("%zu %zu\n", offsetof(MhbaHeader, song_id), offsetof(MhbaHeader, prev_album_id));
        return 0;
    }
    if (argc != 4) return 2;
    if (strcmp(argv[1], "track-artwork") == 0) return write_track_artwork(argv[2], argv[3]);
    if (strcmp(argv[1], "inspect-track-thumbnails") == 0) return inspect_track_thumbnails(argv[2]);
    if (strcmp(argv[1], "inspect-association") == 0) return inspect_association(argv[2]);
    if (strcmp(argv[1], "rewrite-track-artwork") == 0) return rewrite_track_artwork(argv[2], 0);
    if (strcmp(argv[1], "remove-first-track-artwork") == 0) return rewrite_track_artwork(argv[2], 1);
    if (strcmp(argv[1], "replace-first-track-artwork") == 0) return replace_track_artwork(argv[2], argv[3], 0);
    if (strcmp(argv[1], "replace-last-track-artwork") == 0) return replace_track_artwork(argv[2], argv[3], 1);
    create = strcmp(argv[1], "create") == 0;
    metadata = strcmp(argv[1], "metadata") == 0;
    db = (create || metadata) ? itdb_photodb_create(argv[2]) : itdb_photodb_parse(argv[2], &error);
    if (!db) {
        fprintf(stderr, "Could not open PhotoDB: %s\n", error ? error->message : "no error");
        return 2;
    }
    if (strcmp(argv[1], "inspect") == 0) {
        ok = inspect_thumbnails(db);
        itdb_photodb_free(db);
        return ok;
    }
    if (strcmp(argv[1], "inspect-albums") == 0) {
        ok = inspect_album_names(db);
        itdb_photodb_free(db);
        return ok;
    }
    if (strcmp(argv[1], "inspect-members") == 0) {
        ok = inspect_members(db);
        itdb_photodb_free(db);
        return ok;
    }
    if (metadata) {
        album = itdb_photodb_photoalbum_create(db, "Sélection 📷", -1);
        if (!album) goto failed;
        album->song_id = G_GINT64_CONSTANT(0x0102030405060708);
    } else if (create) {
        if (!add_photo(db, argv[3], &error) || !add_photo(db, argv[3], &error)) goto failed;
        album = itdb_photodb_photoalbum_create(db, "Selection", -1);
        if (!album) goto failed;
        album->song_id = G_GINT64_CONSTANT(0x0102030405060708);
        itdb_photodb_photoalbum_add_photo(db, album, db->photos->next->data, -1);
        itdb_device_set_sysinfo(db->device, "TestKey", "changed");
    } else if (strcmp(argv[1], "append") == 0) {
        if (!add_photo(db, argv[3], &error)) goto failed;
    } else if (strcmp(argv[1], "prune") == 0) {
        if (!db->photos || !db->photos->next) goto failed;
        itdb_photodb_remove_photo(db, NULL, db->photos->data);
    } else if (strcmp(argv[1], "sysinfo") == 0) {
        if (!itdb_photodb_photoalbum_create(db, "SysInfo write", -1)) goto failed;
        itdb_device_set_sysinfo(db->device, "TestKey", "changed");
    } else if (strcmp(argv[1], "rewrite") != 0) {
        goto failed;
    }
    ok = itdb_photodb_write(db, &error);
    printf("%d %d\n", ok != 0, error != NULL);
    if (error) fprintf(stderr, "%s\n", error->message);
    itdb_photodb_free(db);
    return 0;

failed:
    fprintf(stderr, "Could not prepare PhotoDB: %s\n", error ? error->message : "no error");
    itdb_photodb_free(db);
    return 2;
}
