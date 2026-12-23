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
