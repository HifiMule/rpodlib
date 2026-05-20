//! PhotoDB and PhotoAlbum model layer.
//!
//! Ports the lifecycle and membership functions from `itdb_photoalbum.c`.
//! ArtworkDB parse/write (`itdb_photodb_parse`, `itdb_photodb_write`) and
//! pixbuf-based photo-add helpers are out of scope and not ported here.

use std::path::PathBuf;
use std::sync::Arc;

use crate::artwork::Artwork;

/// In-memory representation of an iPod Photo database.
///
/// Mirrors `Itdb_PhotoDB`.  The `device` pointer from the C struct is replaced
/// by a plain `mountpoint` field; the application-reserved userdata/usertype
/// fields and reserved padding are omitted.
#[derive(Debug, Default)]
pub struct PhotoDb {
    pub mountpoint: Option<PathBuf>,
    /// All photos in the database.  Each entry is the authoritative owner.
    pub photos: Vec<Arc<Artwork>>,
    /// Albums, first entry is always the master "Photo Library" album.
    pub photo_albums: Vec<PhotoAlbum>,
    /// Format entries from the MHLF section: `(format_id, image_size)`.
    /// Populated by `parse_photo_db`; written back by `serialize_photo_db`.
    pub file_formats: Vec<(i32, u32)>,
}

/// A named collection of photos inside a [`PhotoDb`].
///
/// Mirrors `Itdb_PhotoAlbum`.
#[derive(Debug)]
pub struct PhotoAlbum {
    pub name: String,
    /// Shared references into `PhotoDb::photos`.
    pub members: Vec<Arc<Artwork>>,
    /// 0x01 = Photo Library (master), 0x02 = normal album.
    pub album_type: u8,
    pub playmusic: bool,
    pub repeat: bool,
    pub random: bool,
    pub show_titles: bool,
    pub transition_direction: u8,
    pub slide_duration: i32,
    pub transition_duration: i32,
    pub song_id: i64,
    pub unk024: i32,
    pub unk028: i16,
    pub unk044: i32,
    pub unk048: i32,
    /// Set automatically at PhotoDB write time.
    pub album_id: i32,
    /// Set automatically at PhotoDB write time.
    pub prev_album_id: i32,
}

impl PhotoDb {
    /// Creates an empty PhotoDB with no mountpoint.
    ///
    /// Mirrors `itdb_photodb_new()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a PhotoDB pre-populated with a Photo Library master album.
    ///
    /// Mirrors `itdb_photodb_create()`.
    pub fn create(mountpoint: Option<impl Into<PathBuf>>) -> Self {
        let mut db = Self::new();
        db.mountpoint = mountpoint.map(|mp| mp.into());
        let mut album = PhotoAlbum::new("Photo Library");
        album.album_type = 1;
        db.photo_albums.push(album);
        db
    }

    /// Returns the maximum photo/album ID seen across the database.
    ///
    /// Mirrors `itdb_get_max_photo_id()`.
    pub fn max_photo_id(&self) -> i32 {
        let mut max: i32 = 0;
        for photo in &self.photos {
            let id = photo.id as i32;
            if id > max {
                max = id;
            }
        }
        for album in &self.photo_albums {
            if album.album_id > max {
                max = album.album_id;
            }
        }
        max
    }

    /// Finds the index of the first album whose name matches `name`, or the
    /// index of the master album (0) when `name` is `None`.
    ///
    /// Mirrors `itdb_photodb_photoalbum_by_name()`.
    pub fn album_by_name(&self, name: Option<&str>) -> Option<usize> {
        match name {
            None => {
                if self.photo_albums.is_empty() {
                    None
                } else {
                    Some(0)
                }
            }
            Some(n) => self.photo_albums.iter().position(|a| a.name == n),
        }
    }

    /// Appends or inserts a pre-built album at `pos` (`-1` = append).
    ///
    /// Mirrors `itdb_photodb_photoalbum_add()`.
    pub fn add_album(&mut self, album: PhotoAlbum, pos: i32) {
        let idx = insert_index(pos, self.photo_albums.len());
        self.photo_albums.insert(idx, album);
    }

    /// Creates a normal album named `name` and inserts it at `pos`.
    /// Returns the index at which the album was inserted.
    ///
    /// Mirrors `itdb_photodb_photoalbum_create()`.
    pub fn create_album(&mut self, name: &str, pos: i32) -> usize {
        let idx = insert_index(pos, self.photo_albums.len());
        self.photo_albums.insert(idx, PhotoAlbum::new(name));
        idx
    }

    /// Removes the album at `album_idx`.
    ///
    /// When `remove_pics` is `true`, every photo that belongs to that album is
    /// removed from the entire database (all memberships + master list), exactly
    /// as `itdb_photodb_remove_photo(db, NULL, photo)` would do.
    ///
    /// Mirrors `itdb_photodb_photoalbum_remove()`.
    pub fn remove_album(&mut self, album_idx: usize, remove_pics: bool) {
        assert!(
            album_idx < self.photo_albums.len(),
            "album_idx out of bounds"
        );
        if remove_pics {
            // Drain first to avoid aliasing the album we are about to remove.
            let photos = std::mem::take(&mut self.photo_albums[album_idx].members);
            for photo in &photos {
                for alb in &mut self.photo_albums {
                    alb.members.retain(|m| !Arc::ptr_eq(m, photo));
                }
                self.photos.retain(|m| !Arc::ptr_eq(m, photo));
            }
        }
        self.photo_albums.remove(album_idx);
    }

    /// Adds `photo` to the album at `album_idx` at position `pos` (`-1` = append).
    ///
    /// Mirrors `itdb_photodb_photoalbum_add_photo()`.
    pub fn album_add_photo(&mut self, album_idx: usize, photo: Arc<Artwork>, pos: i32) {
        if let Some(alb) = self.photo_albums.get_mut(album_idx) {
            let idx = insert_index(pos, alb.members.len());
            alb.members.insert(idx, photo);
        }
    }

    /// Removes `photo` from the specified album, or from all albums and the
    /// master photo list when `album_idx` is `None` or `Some(0)`.
    ///
    /// Mirrors `itdb_photodb_remove_photo()`.
    pub fn remove_photo(&mut self, album_idx: Option<usize>, photo: &Arc<Artwork>) {
        let is_master = album_idx.is_none_or(|i| i == 0);
        if is_master {
            for alb in &mut self.photo_albums {
                alb.members.retain(|m| !Arc::ptr_eq(m, photo));
            }
            self.photos.retain(|m| !Arc::ptr_eq(m, photo));
        } else if let Some(i) = album_idx {
            if let Some(alb) = self.photo_albums.get_mut(i) {
                alb.members.retain(|m| !Arc::ptr_eq(m, photo));
            }
        }
    }
}

impl PhotoAlbum {
    /// Creates an empty album with `album_type = 2` (normal album).
    ///
    /// Mirrors `itdb_photodb_photoalbum_new()`.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            members: Vec::new(),
            album_type: 2,
            playmusic: false,
            repeat: false,
            random: false,
            show_titles: false,
            transition_direction: 0,
            slide_duration: 0,
            transition_duration: 0,
            song_id: 0,
            unk024: 0,
            unk028: 0,
            unk044: 0,
            unk048: 0,
            album_id: 0,
            prev_album_id: 0,
        }
    }
}

/// Converts a signed insert position to a `Vec` index.
/// Negative values or values past the end map to `len` (append).
fn insert_index(pos: i32, len: usize) -> usize {
    if pos < 0 || pos as usize > len {
        len
    } else {
        pos as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_photo(id: u32) -> Arc<Artwork> {
        Arc::new(Artwork {
            id,
            ..Artwork::default()
        })
    }

    // --- PhotoAlbum::new ---

    #[test]
    fn album_new_defaults() {
        let a = PhotoAlbum::new("Vacation");
        assert_eq!(a.name, "Vacation");
        assert_eq!(a.album_type, 2);
        assert!(a.members.is_empty());
        assert!(!a.playmusic);
        assert_eq!(a.album_id, 0);
    }

    // --- PhotoDb::create ---

    #[test]
    fn create_has_photo_library_album() {
        let db = PhotoDb::create(Some("/mnt/ipod"));
        assert_eq!(db.photo_albums.len(), 1);
        assert_eq!(db.photo_albums[0].name, "Photo Library");
        assert_eq!(db.photo_albums[0].album_type, 1);
        assert_eq!(
            db.mountpoint.as_deref(),
            Some(std::path::Path::new("/mnt/ipod"))
        );
    }

    #[test]
    fn create_no_mountpoint() {
        let db = PhotoDb::create(None::<&str>);
        assert!(db.mountpoint.is_none());
        assert_eq!(db.photo_albums.len(), 1);
    }

    // --- PhotoDb::album_by_name ---

    #[test]
    fn album_by_name_none_returns_first() {
        let db = PhotoDb::create(None::<&str>);
        assert_eq!(db.album_by_name(None), Some(0));
    }

    #[test]
    fn album_by_name_none_empty_db() {
        let db = PhotoDb::new();
        assert_eq!(db.album_by_name(None), None);
    }

    #[test]
    fn album_by_name_found() {
        let mut db = PhotoDb::create(None::<&str>);
        db.create_album("Summer", -1);
        assert_eq!(db.album_by_name(Some("Summer")), Some(1));
    }

    #[test]
    fn album_by_name_not_found() {
        let db = PhotoDb::create(None::<&str>);
        assert_eq!(db.album_by_name(Some("nonexistent")), None);
    }

    // --- PhotoDb::create_album ---

    #[test]
    fn create_album_appends_with_negative_pos() {
        let mut db = PhotoDb::create(None::<&str>);
        let idx = db.create_album("Trips", -1);
        assert_eq!(idx, 1);
        assert_eq!(db.photo_albums[1].name, "Trips");
        assert_eq!(db.photo_albums[1].album_type, 2);
    }

    #[test]
    fn create_album_inserts_at_pos() {
        let mut db = PhotoDb::create(None::<&str>);
        db.create_album("B", -1);
        let idx = db.create_album("A", 1);
        assert_eq!(idx, 1);
        assert_eq!(db.photo_albums[1].name, "A");
        assert_eq!(db.photo_albums[2].name, "B");
    }

    // --- PhotoDb::album_add_photo / remove_photo ---

    #[test]
    fn add_and_remove_photo_from_master() {
        let mut db = PhotoDb::create(None::<&str>);
        let p = make_photo(0x40);
        db.photos.push(Arc::clone(&p));
        db.album_add_photo(0, Arc::clone(&p), -1);

        db.remove_photo(None, &p);

        assert!(db.photos.is_empty());
        assert!(db.photo_albums[0].members.is_empty());
    }

    #[test]
    fn remove_photo_from_specific_album_only() {
        let mut db = PhotoDb::create(None::<&str>);
        db.create_album("Extra", -1);
        let p = make_photo(0x41);
        db.photos.push(Arc::clone(&p));
        db.album_add_photo(0, Arc::clone(&p), -1);
        db.album_add_photo(1, Arc::clone(&p), -1);

        db.remove_photo(Some(1), &p);

        // Still in master and photos list
        assert_eq!(db.photos.len(), 1);
        assert_eq!(db.photo_albums[0].members.len(), 1);
        // Removed from album 1
        assert!(db.photo_albums[1].members.is_empty());
    }

    #[test]
    fn remove_photo_via_master_index_removes_everywhere() {
        let mut db = PhotoDb::create(None::<&str>);
        db.create_album("Extra", -1);
        let p = make_photo(0x42);
        db.photos.push(Arc::clone(&p));
        db.album_add_photo(0, Arc::clone(&p), -1);
        db.album_add_photo(1, Arc::clone(&p), -1);

        db.remove_photo(Some(0), &p);

        assert!(db.photos.is_empty());
        assert!(db.photo_albums[0].members.is_empty());
        assert!(db.photo_albums[1].members.is_empty());
    }

    // --- PhotoDb::max_photo_id ---

    #[test]
    fn max_photo_id_empty() {
        let db = PhotoDb::new();
        assert_eq!(db.max_photo_id(), 0);
    }

    #[test]
    fn max_photo_id_from_photos() {
        let mut db = PhotoDb::new();
        db.photos.push(make_photo(5));
        db.photos.push(make_photo(10));
        assert_eq!(db.max_photo_id(), 10);
    }

    #[test]
    fn max_photo_id_from_albums() {
        let mut db = PhotoDb::create(None::<&str>);
        db.photo_albums[0].album_id = 20;
        assert_eq!(db.max_photo_id(), 20);
    }

    #[test]
    fn max_photo_id_mixed() {
        let mut db = PhotoDb::create(None::<&str>);
        db.photos.push(make_photo(15));
        db.photo_albums[0].album_id = 12;
        assert_eq!(db.max_photo_id(), 15);
    }

    // --- PhotoDb::remove_album ---

    #[test]
    fn remove_album_no_pics() {
        let mut db = PhotoDb::create(None::<&str>);
        db.create_album("Temp", -1);
        let p = make_photo(1);
        db.photos.push(Arc::clone(&p));
        db.album_add_photo(1, Arc::clone(&p), -1);

        db.remove_album(1, false);

        // Album gone, photo still in db
        assert_eq!(db.photo_albums.len(), 1);
        assert_eq!(db.photos.len(), 1);
    }

    #[test]
    fn remove_album_with_pics() {
        let mut db = PhotoDb::create(None::<&str>);
        db.create_album("Temp", -1);
        let p = make_photo(2);
        db.photos.push(Arc::clone(&p));
        db.album_add_photo(0, Arc::clone(&p), -1);
        db.album_add_photo(1, Arc::clone(&p), -1);

        db.remove_album(1, true);

        assert_eq!(db.photo_albums.len(), 1);
        assert!(db.photos.is_empty());
        assert!(db.photo_albums[0].members.is_empty());
    }

    // --- insert_index helper ---

    #[test]
    fn insert_index_negative_gives_len() {
        assert_eq!(insert_index(-1, 5), 5);
    }

    #[test]
    fn insert_index_zero() {
        assert_eq!(insert_index(0, 5), 0);
    }

    #[test]
    fn insert_index_beyond_len_clamps() {
        assert_eq!(insert_index(99, 3), 3);
    }
}
