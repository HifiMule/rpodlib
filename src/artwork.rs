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

/// Artwork metadata model — cover art and photo records.
///
/// Ports parts of `itdb_artwork.c` and `itdb_thumb.c` along with
/// the `Itdb_Artwork` / `Itdb_Thumb` types from `itdb_thumb.h`. Pixel processing
/// and ArtworkDB serialization are provided by separate modules.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::image::{OwnedThumbnailPixels, PixelLayout};

/// String encoding tag in a PhotoDB name record. UTF-16 uses the database byte order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum PhotoDbStringTag {
    LegacyUtf8 = 0,
    #[default]
    Utf8 = 1,
    Utf16 = 2,
}

impl PhotoDbStringTag {
    pub(crate) fn from_byte(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::LegacyUtf8),
            1 => Some(Self::Utf8),
            2 => Some(Self::Utf16),
            _ => None,
        }
    }
}

/// Encoding tag for a big-endian PhotoDB name.
pub type BigEndianStringTag = PhotoDbStringTag;

/// Encoding tag for a big-endian PhotoDB thumbnail filename.
pub type BigEndianFilenameTag = PhotoDbStringTag;

/// Reserved header bytes, terminators, and padding retained from a PhotoDB string record.
///
/// The default writes zeroed reserved bytes and aligns the record without a terminator.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhotoDbStringTail {
    pub(crate) reserved_header: [u8; 16],
    pub(crate) terminators: usize,
    pub(crate) uncounted: Vec<u8>,
    pub(crate) padding: Vec<u8>,
    pub(crate) unaligned: bool,
}

/// One thumbnail image item as stored inside an ArtworkDB or PhotoDB on the
/// iPod.  Mirrors `Itdb_Thumb_Ipod_Item` from `itdb_thumb.h`, with the
/// `filename` field added (normally inherited from the parent `mhii` record
/// in the database, not present in the `mhni` atom itself).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IpodThumbItem {
    /// Path to the ArtworkDB file that holds the pixel data for this item,
    /// stored in iPod colon-separated format (leading `:`).
    pub filename: String,
    /// Original filename tag in a big-endian PhotoDB. New items use tag 1.
    pub big_endian_filename_tag: BigEndianFilenameTag,
    /// Little-endian PhotoDB filename tag. `None` uses the UTF-16LE default.
    pub little_endian_filename_tag: Option<PhotoDbStringTag>,
    /// Reserved header bytes and trailing data from the filename record.
    pub filename_tail: PhotoDbStringTail,
    /// Opaque bytes after the type-2 MHOD type field. `None` uses standard zero padding.
    pub mhod_container_header_padding: Option<Vec<u8>>,
    /// Opaque bytes after the MHNI record within the enclosing type-2 MHOD.
    pub mhod_container_tail: Vec<u8>,
    /// Opaque bytes after the known MHNI fields. `None` uses the standard zero padding.
    pub mhni_header_padding: Option<Vec<u8>>,
    /// Opaque bytes after the type-3 filename record within the enclosing MHNI.
    pub mhni_tail: Vec<u8>,
    /// Image format ID as used by `image_format_from_id`.
    pub format_id: i32,
    /// Byte offset of the pixel data within the ArtworkDB file.
    pub offset: u32,
    /// Byte length of the pixel data.
    pub size: u32,
    pub width: i16,
    pub height: i16,
    pub horizontal_padding: i16,
    pub vertical_padding: i16,
}

impl IpodThumbItem {
    /// Create a zero-initialised item for the given image format.
    ///
    /// Mirrors `itdb_thumb_new_item_from_ipod()`.
    pub fn new_for_format(format_id: i32) -> Self {
        Self {
            format_id,
            ..Self::default()
        }
    }
}

/// Source item and output dimensions for an on-device thumbnail preview.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpodThumbnailPlan {
    /// Index in the original on-disk order returned by `Thumb::ipod_items`.
    pub index: usize,
    pub width: i32,
    pub height: i32,
}

/// Shared, validated full-size pixels of a pixbuf-backed thumbnail.
#[derive(Clone, Debug, PartialEq)]
pub struct PixbufPixels {
    pub(crate) image: Arc<OwnedThumbnailPixels>,
    pub(crate) source_size: usize,
    pub(crate) exif_rotation: u32,
}

/// Thumbnail data in one of several storage forms.
///
/// Mirrors `Itdb_Thumb` and its concrete subtypes from `itdb_thumb.h`.
#[derive(Clone, Debug, PartialEq)]
pub enum Thumb {
    /// Thumbnail to be loaded from a file when written to the iPod.
    /// Mirrors `Itdb_Thumb_File`.
    File { filename: PathBuf, rotation: u32 },
    /// Thumbnail as raw image file bytes (not yet written to the iPod).
    /// Mirrors `Itdb_Thumb_Memory`.
    Memory { data: Vec<u8>, rotation: u32 },
    /// Full-size RGB or RGBA pixels shared across previews and duplicates.
    Pixbuf { pixels: PixbufPixels, rotation: u32 },
    /// Thumbnail items as stored in an ArtworkDB or PhotoDB on the iPod.
    /// Mirrors `Itdb_Thumb_Ipod`.
    Ipod {
        items: Vec<IpodThumbItem>,
        rotation: u32,
    },
}

impl Thumb {
    pub(crate) fn is_pending(&self) -> bool {
        !matches!(self, Self::Ipod { .. })
    }

    /// Create a file-backed thumbnail.  Mirrors `itdb_thumb_new_from_file()`.
    pub fn new_from_file(filename: impl Into<PathBuf>) -> Self {
        Thumb::File {
            filename: filename.into(),
            rotation: 0,
        }
    }

    /// Create a memory-backed thumbnail from raw image bytes.
    /// Mirrors `itdb_thumb_new_from_data()`.
    pub fn new_from_data(data: impl Into<Vec<u8>>) -> Self {
        Thumb::Memory {
            data: data.into(),
            rotation: 0,
        }
    }

    /// Create a pixbuf-backed thumbnail from tightly packed RGB or RGBA pixels.
    /// Ownership of the pixel buffer transfers to the thumbnail.
    pub fn new_from_pixels(pixels: OwnedThumbnailPixels) -> crate::Result<Self> {
        let source_size = pixels.pixels.len();
        Self::new_from_pixels_with_metadata(pixels, source_size, 0)
    }

    pub(crate) fn new_from_pixels_with_metadata(
        pixels: OwnedThumbnailPixels,
        source_size: usize,
        exif_rotation: u32,
    ) -> crate::Result<Self> {
        let channels = match pixels.layout {
            PixelLayout::Rgb => 3,
            PixelLayout::Rgba => 4,
        };
        let bytes = pixels
            .width
            .checked_mul(pixels.height)
            .and_then(|area| area.checked_mul(channels));
        if pixels.width == 0 || pixels.height == 0 || bytes != Some(pixels.pixels.len()) {
            return Err(crate::Error::parse(
                crate::ErrorKind::Image,
                "invalid pixbuf dimensions or pixel length",
            ));
        }
        Ok(Self::Pixbuf {
            pixels: PixbufPixels {
                image: Arc::new(pixels),
                source_size,
                exif_rotation,
            },
            rotation: 0,
        })
    }

    /// Return the single full-size preview of a pixbuf-backed thumbnail.
    /// The returned reference shares the original pixels and keeps them alive.
    pub fn pixbuf_preview(&self) -> Option<Arc<OwnedThumbnailPixels>> {
        match self {
            Self::Pixbuf { pixels, .. } => Some(Arc::clone(&pixels.image)),
            _ => None,
        }
    }

    /// Create an empty on-iPod thumbnail container.
    /// Mirrors `itdb_thumb_ipod_new()`.  Internal — used by the ArtworkDB
    /// parser when building `Thumb::Ipod` records.
    pub(crate) fn ipod_new() -> Self {
        Thumb::Ipod {
            items: Vec::new(),
            rotation: 0,
        }
    }

    /// Return the rotation angle stored on this thumbnail.
    /// Mirrors `itdb_thumb_get_rotation()`.
    pub fn rotation(&self) -> u32 {
        match self {
            Thumb::File { rotation, .. }
            | Thumb::Memory { rotation, .. }
            | Thumb::Pixbuf { rotation, .. }
            | Thumb::Ipod { rotation, .. } => *rotation,
        }
    }

    /// Set the rotation angle on this thumbnail.
    /// Mirrors `itdb_thumb_set_rotation()`.
    pub fn set_rotation(&mut self, value: u32) {
        match self {
            Thumb::File { rotation, .. }
            | Thumb::Memory { rotation, .. }
            | Thumb::Pixbuf { rotation, .. }
            | Thumb::Ipod { rotation, .. } => *rotation = value,
        }
    }

    /// Prepend an item to an `Ipod` thumbnail.  Panics if `self` is not
    /// `Thumb::Ipod`.  Mirrors the `itdb_thumb_ipod_add()` internal helper;
    /// items are stored in insertion order (the C `g_list_prepend` + final
    /// `g_list_reverse` in `itdb_thumb_duplicate` means callers see insertion
    /// order).
    #[allow(dead_code)]
    pub(crate) fn ipod_add_item(&mut self, item: IpodThumbItem) {
        if let Thumb::Ipod { items, .. } = self {
            items.push(item);
        } else {
            panic!("ipod_add_item called on non-Ipod Thumb");
        }
    }

    /// Return the slice of on-iPod thumbnail items, or an empty slice if
    /// `self` is not `Thumb::Ipod`.  Mirrors `itdb_thumb_ipod_get_thumbs()`.
    pub fn ipod_items(&self) -> &[IpodThumbItem] {
        if let Thumb::Ipod { items, .. } = self {
            items.as_slice()
        } else {
            &[]
        }
    }

    /// Plan the iPod branch of libgpod's `itdb_thumb_to_pixbuf_at_size`.
    /// Either -1 requests the largest item. Zero on both axes requests the
    /// smallest. Either sentinel disables scaling. Positive bounds preserve
    /// aspect ratio and may upscale. No pixel data is read.
    ///
    /// Returns None for absent items, invalid requests or unusable dimensions.
    pub fn ipod_size_plan(&self, width: i32, height: i32) -> Option<IpodThumbnailPlan> {
        if width < -1 || height < -1 {
            return None;
        }
        let (w, h) = if width == -1 || height == -1 {
            (i32::MAX, i32::MAX)
        } else {
            (width, height)
        };

        // libgpod prepends each parsed record. Preserve its tie-breaking
        // without changing the order used to serialize the database.
        let mut items = self.ipod_items().iter().enumerate().rev();
        let (mut index, mut chosen) = items.next()?;
        for (i, item) in items {
            let (cw, ch) = (i32::from(chosen.width), i32::from(chosen.height));
            let (iw, ih) = (i32::from(item.width), i32::from(item.height));
            let closer_fit = cw > w && ch > h && iw >= w && ih >= h && (iw < cw || ih < ch);
            let larger = (cw < w || ch < h) && (iw > cw || ih > ch);
            if closer_fit || larger {
                index = i;
                chosen = item;
            }
        }

        let (mut x, mut y) = (i32::from(chosen.width), i32::from(chosen.height));
        if x <= 0 || y <= 0 {
            return None;
        }
        if width > 0 && height > 0 {
            // Match gdouble arithmetic and truncation in the C scale call.
            let scale = (f64::from(width) / f64::from(x)).min(f64::from(height) / f64::from(y));
            x = (f64::from(x) * scale) as i32;
            y = (f64::from(y) * scale) as i32;
        }
        (x > 0 && y > 0).then_some(IpodThumbnailPlan {
            index,
            width: x,
            height: y,
        })
    }

    /// Find the first on-iPod item with the given `format_id`, or `None`.
    /// Mirrors `itdb_thumb_ipod_get_item_by_type()`.
    pub fn ipod_get_item_by_format_id(&self, format_id: i32) -> Option<&IpodThumbItem> {
        self.ipod_items()
            .iter()
            .find(|item| item.format_id == format_id)
    }

    /// Resolve the absolute filesystem path for an on-iPod thumbnail item.
    ///
    /// `item.filename` is expected to be in iPod colon-separated format with a
    /// leading `:`, e.g. `:F00001.ithmb`.  The function tries the artwork
    /// directory first, then falls back to the photos thumbnail directory using
    /// the component after the second `:`.
    ///
    /// Mirrors `itdb_thumb_ipod_get_filename()`.
    pub fn ipod_get_filename(mountpoint: &Path, item: &IpodThumbItem) -> Option<PathBuf> {
        if item.filename.len() < 2 {
            return None;
        }
        // Strip the mandatory leading ':'.
        let relative = &item.filename[1..];

        // Primary: look under the artwork directory.
        if let Some(artwork_dir) = crate::paths::get_artwork_dir(mountpoint) {
            if let Some(path) = crate::paths::get_path(&artwork_dir, relative) {
                return Some(path);
            }
        }

        // Fallback: photos thumbnail directory, using the name after the second
        // colon — mirrors `strchr(item->filename+1, ':') + 1` in C.
        if let Some(thumb_dir) = crate::paths::get_photos_thumb_dir(mountpoint) {
            if let Some(colon_pos) = relative.find(':') {
                let name_on_disk = &relative[colon_pos + 1..];
                if let Some(path) = crate::paths::get_path(&thumb_dir, name_on_disk) {
                    return Some(path);
                }
            }
        }

        None
    }
}

/// Source time retained for pending photo or track artwork until its first commit.
/// This bookkeeping is not serialized and is preserved when artwork is cloned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPhotoTimestamp {
    pub(crate) unix_seconds: i64,
    pub(crate) initial_creation_date: i64,
}

impl PendingPhotoTimestamp {
    pub(crate) fn from_system_time(
        created: std::time::SystemTime,
        shift: i32,
    ) -> crate::Result<Self> {
        use std::time::UNIX_EPOCH;
        let seconds = match created.duration_since(UNIX_EPOCH) {
            Ok(duration) => i64::try_from(duration.as_secs()).ok(),
            Err(error) => {
                let duration = error.duration();
                duration
                    .as_secs()
                    .checked_add(u64::from(duration.subsec_nanos() != 0))
                    .and_then(|value| i64::try_from(value).ok())
                    .and_then(i64::checked_neg)
            }
        }
        .ok_or_else(|| {
            crate::Error::parse(
                crate::ErrorKind::ArtworkDb,
                "photo timestamp is out of range",
            )
        })?;
        Ok(Self {
            unix_seconds: seconds,
            initial_creation_date: photo_provisional_timestamp(seconds, shift)?,
        })
    }
}

pub(crate) fn photo_provisional_timestamp(seconds: i64, shift: i32) -> crate::Result<i64> {
    if seconds == 0 {
        return Ok(0);
    }
    seconds
        .checked_add(2_082_844_800)
        .and_then(|value| value.checked_add(i64::from(shift)))
        .ok_or_else(|| {
            crate::Error::parse(
                crate::ErrorKind::ArtworkDb,
                "photo timestamp is out of range",
            )
        })
}

/// Cover-art or photo metadata.
///
/// Mirrors `Itdb_Artwork` from `itdb.h` / `itdb_artwork.c`.  The `thumbnail`
/// field holds pending-write or already-on-iPod image metadata.
///
/// The `usertype`, `userdata`, `userdata_duplicate`, and `userdata_destroy`
/// application-reserved fields from the C struct have no Rust equivalent and
/// are omitted.  The reserved padding fields (`reserved_int1/2`,
/// `reserved1/2`) are also omitted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Artwork {
    /// ArtworkDB item ID.  Set automatically at write time; starts at 0x40.
    pub id: u32,
    /// The `dbid` of the associated track.  Used internally by libgpod.
    pub dbid: u64,
    /// Opaque bytes after the known PhotoDB MHII fields. `None` uses standard padding.
    pub mhii_header_padding: Option<Vec<u8>>,
    /// Opaque bytes after the thumbnail containers within the PhotoDB MHII record.
    pub mhii_tail: Vec<u8>,
    pub unk028: i32,
    /// Rating from iPhoto × 20 (PhotoDB only).
    pub rating: u32,
    pub unk036: i32,
    /// PhotoDB creation timestamp as a raw Mac-epoch value. For pending photos
    /// this is provisional, possibly outside the on-device 32-bit range, until
    /// the destination write commits.
    pub creation_date: i64,
    /// PhotoDB digitized timestamp as a raw Mac-epoch value.
    pub digitized_date: i64,
    /// Size in bytes of the original source image (PhotoDB only; do not
    /// modify for ArtworkDB entries).
    pub artwork_size: u32,
    /// Thumbnail data: pending source or on-iPod items.
    pub thumbnail: Option<Thumb>,
    /// Source-time bookkeeping for pending PhotoDB writes; not serialized.
    /// If replacing a pending thumbnail directly, clear this field and set the
    /// intended creation date, or remove and re-add the photo through PhotoDb.
    /// Use `..Artwork::default()` to initialize this field in struct literals.
    pub pending_photo_timestamp: Option<PendingPhotoTimestamp>,
}

impl Artwork {
    /// Creates a zero-initialised artwork record.
    ///
    /// Mirrors `itdb_artwork_new()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the thumbnail with a file-backed source. The file's size and
    /// modification time are recorded now. Its contents are read when needed.
    /// The creation date uses the provisional UTC Mac-epoch representation.
    /// Rotation is stored for device generation, in degrees counterclockwise
    /// (0, 90, 180 or 270). Zero allows EXIF orientation to apply at write time.
    /// On error the artwork is unchanged.
    ///
    /// Mirrors `itdb_artwork_set_thumbnail()`.
    pub fn set_thumbnail_from_file(
        &mut self,
        filename: impl AsRef<Path>,
        rotation: u32,
    ) -> crate::Result<()> {
        let filename = filename.as_ref();
        let metadata = std::fs::metadata(filename)?;
        let size = u32::try_from(metadata.len()).map_err(|_| {
            crate::Error::parse(crate::ErrorKind::Image, "file artwork size overflow")
        })?;
        let timestamp = PendingPhotoTimestamp::from_system_time(metadata.modified()?, 0)?;
        self.replace_pending_thumbnail(Thumb::new_from_file(filename), size, timestamp, rotation);
        Ok(())
    }

    /// Replace the thumbnail with an owned copy of the encoded source bytes.
    /// Records their length and the current time without decoding the image.
    /// Time and rotation use the same conventions as [`Self::set_thumbnail_from_file`].
    /// On error the artwork is unchanged.
    ///
    /// Mirrors `itdb_artwork_set_thumbnail_from_data()`.
    pub fn set_thumbnail_from_data(&mut self, data: &[u8], rotation: u32) -> crate::Result<()> {
        let size = u32::try_from(data.len()).map_err(|_| {
            crate::Error::parse(crate::ErrorKind::Image, "data artwork size overflow")
        })?;
        let timestamp = PendingPhotoTimestamp::from_system_time(std::time::SystemTime::now(), 0)?;
        self.replace_pending_thumbnail(Thumb::new_from_data(data), size, timestamp, rotation);
        Ok(())
    }

    /// Replace the thumbnail with a pixbuf-backed source, preserving the
    /// original source size and recording the current creation time.
    /// Rotation is deferred until device generation. The creation date uses
    /// the provisional UTC Mac-epoch representation used by PhotoDB; a later
    /// PhotoDB write applies its destination timezone. Invalid input leaves
    /// this artwork unchanged.
    pub fn set_thumbnail_from_pixbuf(
        &mut self,
        thumbnail: Thumb,
        rotation: u32,
    ) -> crate::Result<()> {
        let Thumb::Pixbuf { pixels, .. } = &thumbnail else {
            return Err(crate::Error::parse(
                crate::ErrorKind::Image,
                "expected a pixbuf thumbnail",
            ));
        };
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(crate::Error::parse(
                crate::ErrorKind::Image,
                "rotation must be 0, 90, 180 or 270",
            ));
        }
        let size = u32::try_from(pixels.source_size).map_err(|_| {
            crate::Error::parse(crate::ErrorKind::Image, "pixbuf artwork size overflow")
        })?;
        let timestamp = PendingPhotoTimestamp::from_system_time(std::time::SystemTime::now(), 0)?;
        self.replace_pending_thumbnail(thumbnail, size, timestamp, rotation);
        Ok(())
    }

    fn replace_pending_thumbnail(
        &mut self,
        mut thumbnail: Thumb,
        size: u32,
        timestamp: PendingPhotoTimestamp,
        rotation: u32,
    ) {
        thumbnail.set_rotation(rotation);
        self.artwork_size = size;
        self.creation_date = timestamp.initial_creation_date;
        self.pending_photo_timestamp = Some(timestamp);
        self.thumbnail = Some(thumbnail);
    }

    /// Replace the thumbnail from owned, tightly packed RGB or RGBA pixels.
    pub fn set_thumbnail_from_pixels(
        &mut self,
        pixels: OwnedThumbnailPixels,
        rotation: u32,
    ) -> crate::Result<()> {
        self.set_thumbnail_from_pixbuf(Thumb::new_from_pixels(pixels)?, rotation)
    }

    /// Removes the thumbnail and resets `artwork_size` and `id` to zero.
    ///
    /// Mirrors `itdb_artwork_remove_thumbnails()`.
    pub fn remove_thumbnails(&mut self) {
        self.thumbnail = None;
        self.pending_photo_timestamp = None;
        self.artwork_size = 0;
        self.id = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artwork_pixbuf_setter_replaces_source_and_preserves_other_metadata() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let pixels = OwnedThumbnailPixels {
            pixels: vec![20, 40, 60, 128, 80, 100, 120, 0],
            width: 2,
            height: 1,
            layout: PixelLayout::Rgba,
        };
        let mut artwork = Artwork {
            id: 64,
            dbid: 42,
            rating: 80,
            artwork_size: 100,
            creation_date: 77,
            digitized_date: 88,
            thumbnail: Some(Thumb::new_from_data([1, 2, 3])),
            pending_photo_timestamp: Some(PendingPhotoTimestamp {
                unix_seconds: 10,
                initial_creation_date: 77,
            }),
            ..Artwork::default()
        };
        let now = || {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64
        };
        let before = now();
        let thumb = Thumb::new_from_pixels_with_metadata(pixels.clone(), 12, 270).unwrap();
        artwork.set_thumbnail_from_pixbuf(thumb, 90).unwrap();
        let after = now();
        assert_eq!(
            (
                artwork.id,
                artwork.dbid,
                artwork.rating,
                artwork.digitized_date
            ),
            (64, 42, 80, 88)
        );
        assert_eq!(artwork.artwork_size, 12);
        let pending = artwork.pending_photo_timestamp.as_ref().unwrap();
        assert!((before..=after).contains(&pending.unix_seconds));
        assert_eq!(artwork.creation_date, pending.unix_seconds + 2_082_844_800);
        assert_eq!(pending.initial_creation_date, artwork.creation_date);
        let thumbnail = artwork.thumbnail.as_ref().unwrap();
        assert_eq!(thumbnail.rotation(), 90);
        assert_eq!(*thumbnail.pixbuf_preview().unwrap(), pixels);
        let Thumb::Pixbuf { pixels: source, .. } = thumbnail else {
            panic!("expected pixbuf");
        };
        assert_eq!(source.exif_rotation, 270);

        let unchanged = artwork.clone();
        assert!(artwork
            .set_thumbnail_from_pixbuf(Thumb::new_from_pixels(pixels.clone()).unwrap(), 45)
            .is_err());
        assert!(artwork
            .set_thumbnail_from_pixbuf(Thumb::new_from_data([1]), 0)
            .is_err());
        if let Some(size) = (u32::MAX as usize).checked_add(1) {
            let oversized = Thumb::new_from_pixels_with_metadata(pixels.clone(), size, 0).unwrap();
            assert!(artwork.set_thumbnail_from_pixbuf(oversized, 0).is_err());
        }
        assert_eq!(artwork, unchanged);

        artwork.set_thumbnail_from_pixels(pixels, 0).unwrap();
        assert_eq!(artwork.artwork_size, 8);
        assert_eq!(artwork.thumbnail.as_ref().unwrap().rotation(), 0);
    }

    #[test]
    fn artwork_new_zeroed() {
        let a = Artwork::new();
        assert_eq!(a.id, 0);
        assert_eq!(a.dbid, 0);
        assert_eq!(a.artwork_size, 0);
        assert_eq!(a.creation_date, 0);
        assert_eq!(a.digitized_date, 0);
        assert_eq!(a.rating, 0);
        assert!(a.thumbnail.is_none());
    }

    #[test]
    fn artwork_remove_thumbnails_resets_fields() {
        let mut a = Artwork {
            id: 0x40,
            artwork_size: 4096,
            pending_photo_timestamp: Some(PendingPhotoTimestamp {
                unix_seconds: 1_700_000_000,
                initial_creation_date: 3_782_844_800,
            }),
            thumbnail: Some(Thumb::Memory {
                data: vec![0, 1, 2],
                rotation: 90,
            }),
            ..Artwork::default()
        };
        a.remove_thumbnails();
        assert!(a.thumbnail.is_none());
        assert!(a.pending_photo_timestamp.is_none());
        assert_eq!(a.id, 0);
        assert_eq!(a.artwork_size, 0);
    }

    #[test]
    fn artwork_remove_thumbnails_noop_when_already_empty() {
        let mut a = Artwork::new();
        a.remove_thumbnails(); // must not panic
        assert!(a.thumbnail.is_none());
    }

    #[test]
    fn artwork_duplicate_deep_copies_memory_thumb() {
        let a = Artwork {
            id: 5,
            dbid: 0x1234,
            artwork_size: 100,
            thumbnail: Some(Thumb::Memory {
                data: vec![1, 2, 3, 4],
                rotation: 0,
            }),
            ..Artwork::default()
        };
        let mut dup = a.clone();
        // Mutating the duplicate must not affect the original.
        if let Some(Thumb::Memory { data, .. }) = dup.thumbnail.as_mut() {
            data.push(99);
        }
        assert_eq!(
            a.thumbnail,
            Some(Thumb::Memory {
                data: vec![1, 2, 3, 4],
                rotation: 0
            })
        );
        assert_eq!(dup.id, 5);
        assert_eq!(dup.dbid, 0x1234);
    }

    #[test]
    fn artwork_duplicate_deep_copies_file_thumb() {
        let a = Artwork {
            thumbnail: Some(Thumb::File {
                filename: PathBuf::from("/tmp/cover.jpg"),
                rotation: 180,
            }),
            ..Artwork::default()
        };
        let dup = a.clone();
        assert_eq!(dup.thumbnail, a.thumbnail);
        // Verify it's a distinct allocation by checking equality after mutation.
        let mut dup2 = a.clone();
        if let Some(Thumb::File { filename, .. }) = dup2.thumbnail.as_mut() {
            *filename = PathBuf::from("/other/path.jpg");
        }
        assert_eq!(
            a.thumbnail,
            Some(Thumb::File {
                filename: PathBuf::from("/tmp/cover.jpg"),
                rotation: 180
            })
        );
    }

    #[test]
    fn ipod_thumb_item_new_for_format() {
        let item = IpodThumbItem::new_for_format(5);
        assert_eq!(item.format_id, 5);
        assert_eq!(item.offset, 0);
        assert_eq!(item.size, 0);
        assert!(item.filename.is_empty());
    }

    #[test]
    fn thumb_new_from_file_sets_rotation_zero() {
        let t = Thumb::new_from_file("/tmp/cover.jpg");
        assert_eq!(t.rotation(), 0);
        if let Thumb::File { filename, .. } = &t {
            assert_eq!(filename.to_str().unwrap(), "/tmp/cover.jpg");
        } else {
            panic!("expected File variant");
        }
    }

    #[test]
    fn thumb_new_from_data_roundtrip() {
        let bytes = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let t = Thumb::new_from_data(bytes.clone());
        assert_eq!(t.rotation(), 0);
        if let Thumb::Memory { data, .. } = &t {
            assert_eq!(*data, bytes);
        } else {
            panic!("expected Memory variant");
        }
    }

    #[test]
    fn thumb_rotation_get_set_all_variants() {
        let mut file_t = Thumb::new_from_file("/a.jpg");
        file_t.set_rotation(90);
        assert_eq!(file_t.rotation(), 90);

        let mut mem_t = Thumb::new_from_data(vec![1, 2]);
        mem_t.set_rotation(180);
        assert_eq!(mem_t.rotation(), 180);

        let mut ipod_t = Thumb::ipod_new();
        ipod_t.set_rotation(270);
        assert_eq!(ipod_t.rotation(), 270);
    }

    fn sized_thumb(sizes: &[(i16, i16)]) -> Thumb {
        let mut thumb = Thumb::ipod_new();
        for &(width, height) in sizes {
            thumb.ipod_add_item(IpodThumbItem {
                width,
                height,
                ..Default::default()
            });
        }
        thumb
    }

    #[test]
    fn ipod_size_plan_handles_sentinels_and_aspect_ratio() {
        let thumb = sized_thumb(&[(64, 32), (240, 120), (120, 60)]);
        let plan = |w, h| {
            let p = thumb.ipod_size_plan(w, h).unwrap();
            (p.index, p.width, p.height)
        };
        assert_eq!(plan(0, 0), (0, 64, 32));
        assert_eq!(plan(-1, 0), (1, 240, 120));
        assert_eq!(plan(10, -1), (1, 240, 120));
        assert_eq!(plan(0, 80), (1, 240, 120));
        assert_eq!(plan(101, 55), (2, 101, 50));
        assert_eq!(plan(500, 300), (1, 500, 250));
    }

    #[test]
    fn ipod_size_plan_follows_prepend_order_and_strict_comparisons() {
        let thumb = sized_thumb(&[(80, 80), (80, 80), (80, 100)]);
        assert_eq!(thumb.ipod_size_plan(80, 70).unwrap().index, 2);
        assert_eq!(thumb.ipod_size_plan(60, 60).unwrap().index, 1);
        let mixed = sized_thumb(&[(60, 140), (100, 100)]);
        assert_eq!(mixed.ipod_size_plan(50, 50).unwrap().index, 0);
        assert_eq!(mixed.ipod_size_plan(-1, -1).unwrap().index, 0);
    }

    #[test]
    fn ipod_size_plan_rejects_unusable_dimensions() {
        assert!(Thumb::ipod_new().ipod_size_plan(1, 1).is_none());
        assert!(Thumb::new_from_data([1]).ipod_size_plan(0, 0).is_none());
        assert!(sized_thumb(&[(0, 5)]).ipod_size_plan(-1, -1).is_none());
        let thumb = sized_thumb(&[(100, 1)]);
        assert!(thumb.ipod_size_plan(1, 1).is_none());
        assert!(thumb.ipod_size_plan(-2, 20).is_none());
    }

    #[test]
    fn thumb_ipod_add_and_get_items() {
        let mut t = Thumb::ipod_new();
        assert!(t.ipod_items().is_empty());

        let item1 = IpodThumbItem::new_for_format(3);
        let mut item2 = IpodThumbItem::new_for_format(7);
        item2.size = 512;

        t.ipod_add_item(item1.clone());
        t.ipod_add_item(item2.clone());

        assert_eq!(t.ipod_items().len(), 2);
        assert_eq!(t.ipod_items()[0], item1);
        assert_eq!(t.ipod_items()[1], item2);
    }

    #[test]
    fn thumb_ipod_get_item_by_format_id() {
        let mut t = Thumb::ipod_new();
        let mut item = IpodThumbItem::new_for_format(4);
        item.size = 256;
        t.ipod_add_item(item.clone());

        assert!(t.ipod_get_item_by_format_id(4).is_some());
        assert_eq!(t.ipod_get_item_by_format_id(4).unwrap().size, 256);
        assert!(t.ipod_get_item_by_format_id(99).is_none());
    }

    #[test]
    fn thumb_ipod_items_on_non_ipod_is_empty() {
        let t = Thumb::new_from_file("/a.jpg");
        assert!(t.ipod_items().is_empty());
        assert!(t.ipod_get_item_by_format_id(1).is_none());
    }

    #[test]
    fn artwork_duplicate_deep_copies_ipod_thumb() {
        let item = IpodThumbItem {
            filename: "ArtworkDB".into(),
            format_id: 3,
            offset: 512,
            size: 1024,
            width: 100,
            height: 100,
            ..IpodThumbItem::default()
        };
        let a = Artwork {
            thumbnail: Some(Thumb::Ipod {
                items: vec![item.clone()],
                rotation: 0,
            }),
            ..Artwork::default()
        };
        let mut dup = a.clone();
        if let Some(Thumb::Ipod { items, .. }) = dup.thumbnail.as_mut() {
            items[0].filename = "PhotoDB".into();
        }
        assert_eq!(
            a.thumbnail,
            Some(Thumb::Ipod {
                items: vec![item],
                rotation: 0,
            })
        );
    }
}
