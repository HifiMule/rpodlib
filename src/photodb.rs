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

//! PhotoDB and PhotoAlbum model layer.
//!
//! Ports the lifecycle and membership functions from `itdb_photoalbum.c`.
//! PhotoDB binary parsing and serialization live in `artworkdb`.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use crate::artwork::{
    photo_provisional_timestamp, Artwork, BigEndianStringTag, PendingPhotoTimestamp,
    PhotoDbStringTag, PhotoDbStringTail,
};

/// Placement of the slideshow song ID and previous-album ID in `mhba`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PhotoAlbumHeaderLayout {
    /// Fields start at offsets 52 and 60.
    #[default]
    Packed,
    /// Fields start at offsets 56 and 64, as written by libgpod on hosts
    /// that align 64-bit integers to eight bytes.
    Aligned,
}

impl PhotoAlbumHeaderLayout {
    pub(crate) fn offsets(self) -> (usize, usize) {
        match self {
            Self::Packed => (52, 60),
            Self::Aligned => (56, 64),
        }
    }

    pub(crate) fn fields_len(self) -> usize {
        self.offsets().1 + 4
    }
}

/// Opaque bytes retained from a PhotoDB MHBA album header.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PhotoAlbumHeaderPadding {
    /// Four bytes before the slideshow song ID in the aligned layout.
    pub(crate) alignment: [u8; 4],
    /// Bytes after the previous-album ID, including any extended header.
    pub(crate) trailing: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub(crate) struct PhotoDbRootHeader {
    pub(crate) unknown1: [u8; 4],
    pub(crate) version: u32,
    pub(crate) unknown3: [u8; 4],
    pub(crate) tail: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) struct PhotoDbFormatHeader {
    pub(crate) unknown: [u8; 4],
    pub(crate) padding: Option<Vec<u8>>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct PhotoDbListMetadata {
    pub(crate) padding: Option<Vec<u8>>,
    pub(crate) tail: Vec<u8>,
}

#[derive(Debug, Clone)]
pub(crate) enum PhotoDbSection {
    List { index: u16, has_list: bool },
    Unknown(Vec<u8>),
}

/// Retained PhotoDB headers, section layout, and opaque data.
#[derive(Debug, Default, Clone)]
pub struct PhotoDbHeaderMetadata {
    pub(crate) mhfd: Option<PhotoDbRootHeader>,
    pub(crate) mhfd_tail: Vec<u8>,
    /// Bytes after the declared MHFD record.
    pub(crate) file_tail: Vec<u8>,
    /// Original section order. A new database uses the standard order.
    pub(crate) sections: Option<Vec<PhotoDbSection>>,
    pub(crate) mhsd: [Option<Vec<u8>>; 3],
    pub(crate) mhl: [PhotoDbListMetadata; 3],
    // Identical format records are matched in occurrence order.
    pub(crate) mhif: HashMap<(i32, u32), Vec<Option<PhotoDbFormatHeader>>>,
}

impl PhotoDbHeaderMetadata {
    fn retain_file_format_headers(&mut self, formats: &[(i32, u32)]) {
        if self.mhif.is_empty() {
            return;
        }
        let mut counts = HashMap::new();
        for &format in formats {
            *counts.entry(format).or_insert(0) += 1;
        }
        self.mhif.retain(|format, headers| {
            headers.truncate(counts.get(format).copied().unwrap_or_default());
            headers.iter().any(Option::is_some)
        });
    }
}

/// In-memory representation of an iPod Photo database.
///
/// Mirrors `Itdb_PhotoDB`.  The `device` pointer from the C struct is replaced
/// by a plain `mountpoint` field; the application-reserved userdata/usertype
/// fields are omitted.
#[derive(Debug, Default, Clone)]
pub struct PhotoDb {
    pub mountpoint: Option<PathBuf>,
    /// Byte order of the PhotoDB records; defaults to little-endian.
    pub byte_order: crate::image::ByteOrder,
    /// Opaque header and trailing data retained from disk.
    pub header_metadata: PhotoDbHeaderMetadata,
    /// Album header layout detected when opening the database. New databases
    /// use packed headers by default.
    pub album_header_layout: PhotoAlbumHeaderLayout,
    /// All photos in the database.  Each entry is the authoritative owner.
    pub photos: Vec<Arc<Artwork>>,
    /// Albums, first entry is always the master "Photo Library" album.
    pub photo_albums: Vec<PhotoAlbum>,
    /// Format entries from the MHLF section: `(format_id, image_size)`.
    /// Populated by `parse_photo_db`; written back by `serialize_photo_db`.
    pub file_formats: Vec<(i32, u32)>,
}

const PHOTO_THUMBNAIL_LIMIT: u64 = 256_000_000;

/// Result of a PhotoDB write that reached the database commit.
#[derive(Debug)]
#[non_exhaustive]
pub enum PhotoDbWriteStatus {
    /// The database and cleanup completed.
    Complete,
    /// The database committed, but at least one obsolete file could not be removed.
    CommittedWithCleanupError(crate::Error),
}

/// Result of a PhotoDB write that can also install changed SysInfo.
/// The database is committed whenever this value is returned.
#[derive(Debug)]
#[non_exhaustive]
pub struct PhotoDbDeviceWriteStatus {
    pub database: PhotoDbWriteStatus,
    /// Whether this write installed SysInfo, including when its cleanup failed.
    pub sysinfo_committed: bool,
    /// A SysInfo installation or cleanup error after the PhotoDB commit. SysInfo
    /// itself may already be committed or its rollback may be uncertain.
    pub sysinfo_error: Option<crate::Error>,
}

/// The kind of retained entry that can block a PhotoDB write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PhotoDbRecoveryKind {
    PhotoDatabase,
    SysInfo,
}

/// File type observed without following the recovery entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PhotoDbRecoveryFileType {
    Directory,
    RegularFile,
    Symlink,
    Other,
}

/// A read-only recovery entry. Its contents have not been inspected or removed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PhotoDbRecoveryEntry {
    pub kind: PhotoDbRecoveryKind,
    pub path: PathBuf,
    /// Type at snapshot time; the entry can change afterward.
    pub file_type: PhotoDbRecoveryFileType,
}

/// Maximum size accepted by [`PhotoDbRecoveryEntry::read_note`].
pub const PHOTO_DB_RECOVERY_NOTE_MAX_BYTES: usize = 1024 * 1024;

/// Suffix written after a newly generated recovery note is finished.
/// Its absence may indicate an interrupted write or an older note. Its
/// presence does not guarantee that the observed files are unchanged.
pub const PHOTO_DB_RECOVERY_NOTE_END_MARKER: &[u8] = b"[End of recovery note]\n";
/// Warning immediately preceding the end marker when details did not fit.
/// Inspect the retained files for omitted details.
pub const PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER: &[u8] =
    b"\n[Recovery note truncated; inspect retained files for omitted details.]\n";

/// The ending of the raw recovery note, without asserting its origin or safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum PhotoDbRecoveryNoteEnding {
    /// A legacy note or an interrupted note may have no end marker.
    NoEndMarker,
    /// The note ends with the normal marker.
    EndMarker,
    /// The truncation warning appears immediately before the end marker.
    Truncated,
}

impl PhotoDbRecoveryNoteEnding {
    /// Examine raw note bytes. This does not inspect files or validate the note.
    pub fn classify(note: &[u8]) -> Self {
        match note.strip_suffix(PHOTO_DB_RECOVERY_NOTE_END_MARKER) {
            None => Self::NoEndMarker,
            Some(prefix) if prefix.ends_with(PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER) => {
                Self::Truncated
            }
            Some(_) => Self::EndMarker,
        }
    }
}

struct PhotoRecoveryNoteWriter {
    file: std::fs::File,
    written: usize,
    truncated: bool,
}

impl PhotoRecoveryNoteWriter {
    fn create(stage: &std::path::Path) -> std::io::Result<Self> {
        // Devices treat names case-insensitively. Do not create another spelling
        // of a note already present on a case-sensitive host filesystem.
        for entry in std::fs::read_dir(stage)? {
            if entry?
                .file_name()
                .to_str()
                .is_some_and(|name| name.eq_ignore_ascii_case("recovery.txt"))
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "case-equivalent recovery note already exists",
                ));
            }
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(stage.join("recovery.txt"))?;
        Ok(Self {
            file,
            written: 0,
            truncated: false,
        })
    }

    fn finish(mut self) -> std::io::Result<()> {
        use std::io::Write;
        if self.truncated {
            self.file
                .write_all(PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER)?;
        }
        self.file.write_all(PHOTO_DB_RECOVERY_NOTE_END_MARKER)?;
        self.file.sync_all()
    }
}

impl std::io::Write for PhotoRecoveryNoteWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.truncated {
            return Ok(bytes.len());
        }
        let available = (PHOTO_DB_RECOVERY_NOTE_MAX_BYTES
            - PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER.len()
            - PHOTO_DB_RECOVERY_NOTE_END_MARKER.len())
        .saturating_sub(self.written);
        let mut keep = available.min(bytes.len());
        if let Ok(text) = std::str::from_utf8(bytes) {
            while !text.is_char_boundary(keep) {
                keep -= 1;
            }
        }
        self.file.write_all(&bytes[..keep])?;
        self.written += keep;
        self.truncated |= keep < bytes.len();
        // Report all bytes consumed so formatting can complete without turning
        // an intentionally truncated note into an unrelated WriteZero error.
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

impl PhotoDbRecoveryEntry {
    /// Read `recovery.txt` from this entry, or return `None` if it is absent.
    /// The entry and note must still be a directory and regular file, and the
    /// note is limited to 1 MiB. Case-equivalent names are rejected as ambiguous.
    /// A single differently cased name is accepted. The snapshot can be stale. Callers must prevent
    /// concurrent changes to the note, the entry, and its parents during the read.
    pub fn read_note(&self) -> crate::Result<Option<Vec<u8>>> {
        use std::io::Read;
        let metadata = std::fs::symlink_metadata(&self.path)?;
        if !metadata.file_type().is_dir() {
            return Err(photo_err("recovery entry is not a directory"));
        }
        let Some(path) = select_photo_named_entry(
            std::fs::read_dir(&self.path)?.map(|entry| entry.map(|entry| entry.path())),
            "recovery.txt",
        )?
        else {
            return Ok(None);
        };
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.file_type().is_file() {
            return Err(photo_err("recovery note is not a regular file"));
        }
        if metadata.len() > PHOTO_DB_RECOVERY_NOTE_MAX_BYTES as u64 {
            return Err(photo_err("recovery note exceeds the size limit"));
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_OPEN_REPARSE_POINT: do not follow a final-component link.
            options.custom_flags(0x0020_0000);
        }
        let file = options.open(&path)?;
        if !file.metadata()?.file_type().is_file() {
            return Err(photo_err("recovery note is not a regular file"));
        }
        let mut bytes = Vec::new();
        file.take((PHOTO_DB_RECOVERY_NOTE_MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > PHOTO_DB_RECOVERY_NOTE_MAX_BYTES {
            return Err(photo_err("recovery note exceeds the size limit"));
        }
        Ok(Some(bytes))
    }
}

/// A caller-owned queue of changed SysInfo for PhotoDB writes.
/// The queued copy remains pending until SysInfo installation is confirmed.
#[derive(Debug, Clone, Default)]
pub struct PhotoDbSysInfoQueue {
    pending: Option<crate::device::FlatSysInfo>,
}

impl PhotoDbSysInfoQueue {
    /// Replace the queued copy, or clear it with `None`.
    pub fn set(&mut self, info: Option<&crate::device::FlatSysInfo>) {
        self.pending = info.cloned();
    }

    /// Whether a changed SysInfo copy is waiting to be installed.
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Write the database and any queued SysInfo, refreshing detached albums.
    /// A confirmed SysInfo installation clears the queue even if cleanup failed.
    pub fn write_to_mountpoint(
        &mut self,
        database: &mut PhotoDb,
        detached: &mut [PhotoAlbum],
    ) -> crate::Result<PhotoDbDeviceWriteStatus> {
        self.write_with_sysinfo_installer(database, detached, write_photo_sysinfo)
    }

    fn write_with_sysinfo_installer(
        &mut self,
        database: &mut PhotoDb,
        detached: &mut [PhotoAlbum],
        install_sysinfo: PhotoSysInfoInstaller,
    ) -> crate::Result<PhotoDbDeviceWriteStatus> {
        let status = database.write_device(detached, self.pending.as_ref(), install_sysinfo)?;
        if status.sysinfo_committed {
            self.pending = None;
        }
        Ok(status)
    }
}

fn photo_write_result(status: PhotoDbWriteStatus) -> crate::Result<()> {
    match status {
        PhotoDbWriteStatus::Complete => Ok(()),
        PhotoDbWriteStatus::CommittedWithCleanupError(error) => Err(error),
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MhiaHeader {
    pub(crate) unknown: [u8; 4],
    pub(crate) padding: Vec<u8>,
}

/// Opaque MHIA data retained for individual occurrences in a PhotoDB album.
#[derive(Debug, Default, Clone)]
pub struct PhotoAlbumMemberHeaders {
    entries: Vec<(Weak<Artwork>, Option<MhiaHeader>)>,
}

/// A named collection of photos inside a [`PhotoDb`].
///
/// Mirrors `Itdb_PhotoAlbum`.
#[derive(Debug, Clone)]
pub struct PhotoAlbum {
    pub name: String,
    /// Original album-name encoding in a big-endian PhotoDB. New albums use tag 0.
    pub big_endian_name_tag: BigEndianStringTag,
    /// Original album-name encoding in a little-endian PhotoDB. New albums use tag 1.
    pub little_endian_name_tag: PhotoDbStringTag,
    /// Reserved header bytes and trailing data from the album-name record.
    pub name_tail: PhotoDbStringTail,
    /// Opaque header bytes apart from the encoded album name.
    pub mhba_header_padding: PhotoAlbumHeaderPadding,
    /// Opaque bytes after the name and member records within the enclosing MHBA.
    pub mhba_tail: Vec<u8>,
    /// Shared references into `PhotoDb::photos`.
    pub members: Vec<Arc<Artwork>>,
    /// MHIA bytes associated with member identities and duplicate occurrences.
    pub mhia_headers: PhotoAlbumMemberHeaders,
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
    /// List retained PhotoDB and SysInfo staging entries without modifying them.
    /// Entries are a snapshot; callers must prevent concurrent synchronization
    /// and inspect their contents before deciding how to resolve them.
    pub fn pending_recovery_entries(&self) -> crate::Result<Vec<PhotoDbRecoveryEntry>> {
        let mountpoint = self
            .mountpoint
            .as_deref()
            .ok_or_else(|| photo_err("PhotoDB requires a mountpoint"))?;
        if !std::fs::metadata(mountpoint)?.is_dir() {
            return Err(photo_err("PhotoDB mountpoint must be a directory"));
        }
        let photos = select_photo_named_entry(
            std::fs::read_dir(mountpoint)?.map(|entry| entry.map(|entry| entry.path())),
            "Photos",
        )?;
        let device = find_photo_recovery_device_dir(mountpoint)?;
        let mut entries = Vec::new();
        for (directory, prefix, kind) in [
            (
                photos,
                ".rpodlib-photo-",
                PhotoDbRecoveryKind::PhotoDatabase,
            ),
            (device, ".rpodlib-sysinfo-", PhotoDbRecoveryKind::SysInfo),
        ] {
            if let Some(directory) = directory {
                if !std::fs::symlink_metadata(&directory)?.file_type().is_dir() {
                    return Err(photo_err(format!(
                        "recovery parent is not a directory: {}",
                        directory.display()
                    )));
                }
                for path in list_pending_photo_write_stages(&directory, prefix)? {
                    let metadata = std::fs::symlink_metadata(&path)?;
                    let file_type = if metadata.file_type().is_symlink() {
                        PhotoDbRecoveryFileType::Symlink
                    } else if metadata.file_type().is_dir() {
                        PhotoDbRecoveryFileType::Directory
                    } else if metadata.file_type().is_file() {
                        PhotoDbRecoveryFileType::RegularFile
                    } else {
                        PhotoDbRecoveryFileType::Other
                    };
                    entries.push(PhotoDbRecoveryEntry {
                        kind,
                        path,
                        file_type,
                    });
                }
            }
        }
        entries.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.path.cmp(&b.path)));
        Ok(entries)
    }

    /// Add a pending file, memory or pixbuf photo to the database and master album.
    /// Image decoding is deferred until the mountpoint write. Returns its index.
    /// The provisional timestamp uses the current device or host timezone and
    /// may be outside the 32-bit on-device range. The destination value is
    /// range-checked at write time. The original source time is retained and
    /// converted using the destination
    /// timezone when a write commits, even if the mountpoint changes. The
    /// source time and pending thumbnail are not preserved by binary-only
    /// PhotoDB serialization; keep this in-memory database until device write.
    pub fn add_pending_photo(
        &mut self,
        thumbnail: crate::artwork::Thumb,
        position: i32,
    ) -> crate::Result<usize> {
        use std::time::SystemTime;
        let (size, created) = match &thumbnail {
            crate::artwork::Thumb::File { filename, .. } => {
                let metadata = std::fs::metadata(filename)?;
                if !metadata.is_file() {
                    return Err(photo_err("photo source must be a regular file"));
                }
                (
                    metadata.len(),
                    metadata.modified().unwrap_or(SystemTime::now()),
                )
            }
            crate::artwork::Thumb::Memory { data, .. } if !data.is_empty() => {
                (data.len() as u64, SystemTime::now())
            }
            crate::artwork::Thumb::Pixbuf { pixels, .. } => {
                (pixels.source_size as u64, SystemTime::now())
            }
            _ => {
                return Err(photo_err(
                    "pending photo requires a nonempty image",
                ))
            }
        };
        if !matches!(thumbnail.rotation(), 0 | 90 | 180 | 270) {
            return Err(photo_err("invalid photo rotation"));
        }
        let artwork_size =
            u32::try_from(size).map_err(|_| photo_err("photo source is too large"))?;
        let shift = match self.mountpoint.as_deref() {
            Some(mountpoint) => photo_timezone_shift(mountpoint)?
                .or_else(crate::tzinfo::host_timezone)
                .unwrap_or(0),
            None => 0,
        };
        let timestamp = PendingPhotoTimestamp::from_system_time(created, shift)?;
        let photo = Arc::new(Artwork {
            thumbnail: Some(thumbnail),
            artwork_size,
            creation_date: timestamp.initial_creation_date,
            pending_photo_timestamp: Some(timestamp),
            ..Default::default()
        });
        if self.photo_albums.is_empty() {
            let mut master = PhotoAlbum::new("Photo Library");
            master.album_type = 1;
            self.photo_albums.push(master);
        }
        let index = insert_index(position, self.photos.len());
        self.photos.insert(index, Arc::clone(&photo));
        let album_index = insert_index(position, self.photo_albums[0].members.len());
        self.photo_albums[0].insert_member(album_index, photo);
        Ok(index)
    }

    /// Read the PhotoDB from a mounted device, preserving the mountpoint.
    /// If the Photos directory exists but its database does not, create an
    /// empty in-memory database with a Photo Library album, as libgpod does.
    /// A retained PhotoDB stage prevents this fallback until it is inspected.
    pub fn parse_from_mountpoint(mountpoint: impl AsRef<std::path::Path>) -> crate::Result<Self> {
        let mountpoint = mountpoint.as_ref();
        let photos_dir = select_photo_named_entry(
            std::fs::read_dir(mountpoint)?.map(|entry| entry.map(|entry| entry.path())),
            "Photos",
        )?
        .ok_or_else(|| photo_err("Photos directory not found"))?;
        if !std::fs::symlink_metadata(&photos_dir)?.file_type().is_dir() {
            return Err(photo_err("Photos must be a directory"));
        }
        let Some(path) = find_photo_database(&photos_dir)? else {
            reject_pending_photo_write_stages(&photos_dir, ".rpodlib-photo-")?;
            return Ok(Self::create(Some(mountpoint.to_owned())));
        };
        if !std::fs::symlink_metadata(&path)?.file_type().is_file() {
            return Err(photo_err("Photo Database must be a regular file"));
        }
        let mut db = crate::artworkdb::parse_photo_db(&std::fs::read(path)?)?;
        db.mountpoint = Some(mountpoint.to_owned());
        // libgpod's mountpoint parser creates the master album for a truly
        // empty database. Keep any file-format records already parsed.
        if db.photos.is_empty() && db.photo_albums.is_empty() {
            let mut master = PhotoAlbum::new("Photo Library");
            master.album_type = 1;
            db.photo_albums.push(master);
        }
        Ok(db)
    }

    /// Write a PhotoDB and its pending thumbnails to its mountpoint.
    /// Photo and album IDs are assigned as in libgpod. Pending file/memory/pixbuf
    /// images require configured GdkPixbuf and device photo formats.
    /// Creation and digitized dates must fit the unsigned 32-bit device fields;
    /// unchanged pending creation dates are first rebased to the destination.
    /// Invalid dates fail before thumbnail generation or database installation.
    /// Duplicate library photo references and album members outside the library
    /// also fail before thumbnail generation.
    /// The caller must prevent concurrent device synchronization. The in-memory
    /// photo and album pointers are replaced after a successful write.
    /// Compaction stages replacement files and removes originals after installing
    /// the database. If cleanup fails, the database is already updated and the
    /// old files may remain. Unreferenced files for advertised photo formats
    /// at indices 0 through 49 are retired in the same way.
    /// Generated thumbnails may be appended to an existing fully referenced
    /// file or to a staged compacted replacement. A failed installation
    /// attempts to roll back in-place appends; a power loss can leave trailing
    /// unreferenced data in that file.
    /// A power loss can interrupt installation. Retained PhotoDB or SysInfo
    /// staging entries block new writes until the caller inspects and resolves
    /// them; they are never removed automatically on a later write.
    pub fn write_to_mountpoint(&mut self) -> crate::Result<()> {
        photo_write_result(self.write_to_mountpoint_with_status()?)
    }

    /// Write the database and distinguish completed cleanup from a cleanup
    /// error after commit. An `Err` can include an uncertain rollback.
    pub fn write_to_mountpoint_with_status(&mut self) -> crate::Result<PhotoDbWriteStatus> {
        self.write_to_mountpoint_with_device_override(PHOTO_THUMBNAIL_LIMIT, None)
    }

    /// Write with explicitly changed device information. The provided model and
    /// serial are used for format discovery before the database commit; SysInfo
    /// is installed afterward. A returned status always means the database was
    /// committed, even if SysInfo or thumbnail cleanup failed.
    pub fn write_to_mountpoint_with_sysinfo_and_status(
        &mut self,
        sysinfo: &crate::device::FlatSysInfo,
    ) -> crate::Result<PhotoDbDeviceWriteStatus> {
        self.write_to_mountpoint_with_sysinfo_and_detached_albums_and_status(sysinfo, &mut [])
    }

    /// As above, refreshing detached albums by identity even after a commit
    /// followed by a SysInfo or thumbnail cleanup error.
    pub fn write_to_mountpoint_with_sysinfo_and_detached_albums_and_status(
        &mut self,
        sysinfo: &crate::device::FlatSysInfo,
        detached: &mut [PhotoAlbum],
    ) -> crate::Result<PhotoDbDeviceWriteStatus> {
        self.write_device(detached, Some(sysinfo), write_photo_sysinfo)
    }

    fn write_device(
        &mut self,
        detached: &mut [PhotoAlbum],
        sysinfo: Option<&crate::device::FlatSysInfo>,
        install_sysinfo: PhotoSysInfoInstaller,
    ) -> crate::Result<PhotoDbDeviceWriteStatus> {
        let database = self.write_and_refresh_detached(detached, sysinfo)?;
        let (sysinfo_committed, sysinfo_error) = match sysinfo {
            Some(info) => match install_sysinfo(self.mountpoint.as_deref().unwrap(), info) {
                Ok(cleanup_error) => (true, cleanup_error),
                Err(error) => (false, Some(error)),
            },
            None => (false, None),
        };
        Ok(PhotoDbDeviceWriteStatus {
            database,
            sysinfo_committed,
            sysinfo_error,
        })
    }

    /// Write the database and refresh members of detached albums that callers
    /// intend to reattach. Pass those albums to each write while detached.
    /// Members removed from the database are left unchanged and are rejected
    /// if subsequently reattached; they are never rebound by an on-disk ID.
    /// Albums are refreshed even if cleanup reports an error after commit.
    pub fn write_to_mountpoint_with_detached_albums(
        &mut self,
        detached: &mut [PhotoAlbum],
    ) -> crate::Result<()> {
        photo_write_result(self.write_to_mountpoint_with_detached_albums_and_status(detached)?)
    }

    /// Write while refreshing detached albums, reporting a cleanup failure
    /// separately when the database has already committed.
    pub fn write_to_mountpoint_with_detached_albums_and_status(
        &mut self,
        detached: &mut [PhotoAlbum],
    ) -> crate::Result<PhotoDbWriteStatus> {
        self.write_and_refresh_detached(detached, None)
    }

    fn write_and_refresh_detached(
        &mut self,
        detached: &mut [PhotoAlbum],
        sysinfo: Option<&crate::device::FlatSysInfo>,
    ) -> crate::Result<PhotoDbWriteStatus> {
        if detached.is_empty() {
            return self.write_to_mountpoint_with_device_override(PHOTO_THUMBNAIL_LIMIT, sysinfo);
        }
        let before = self.photos.clone();
        let status =
            self.write_to_mountpoint_with_device_override(PHOTO_THUMBNAIL_LIMIT, sysinfo)?;
        let replacements: std::collections::HashMap<_, _> = before
            .iter()
            .zip(&self.photos)
            .map(|(old, current)| (Arc::as_ptr(old), current))
            .collect();
        for album in detached {
            album.refresh_member_refs(|member| {
                replacements.get(&Arc::as_ptr(member)).copied().cloned()
            });
        }
        Ok(status)
    }

    #[cfg(test)]
    fn write_to_mountpoint_with_limit(&mut self, thumbnail_limit: u64) -> crate::Result<()> {
        photo_write_result(self.write_to_mountpoint_with_device_override(thumbnail_limit, None)?)
    }

    fn write_to_mountpoint_with_device_override(
        &mut self,
        thumbnail_limit: u64,
        sysinfo: Option<&crate::device::FlatSysInfo>,
    ) -> crate::Result<PhotoDbWriteStatus> {
        let mountpoint = self
            .mountpoint
            .as_deref()
            .ok_or_else(|| photo_err("PhotoDB requires a mountpoint"))?;
        if let Some(device) = find_photo_recovery_device_dir(mountpoint)? {
            if !std::fs::symlink_metadata(&device)?.file_type().is_dir() {
                return Err(photo_err("device directory must be a directory"));
            }
            reject_pending_photo_write_stages(&device, ".rpodlib-sysinfo-")?;
            // Format discovery and orphan cleanup depend on this file. Never
            // select one of several device-equivalent spellings arbitrarily.
            select_photo_named_entry(
                std::fs::read_dir(&device)?.map(|entry| entry.map(|entry| entry.path())),
                "SysInfoExtended",
            )?;
            // Without an override, the flat file selects the device model
            // and therefore which orphan thumbnails can be retired.
            if sysinfo.is_none() {
                select_photo_named_entry(
                    std::fs::read_dir(&device)?.map(|entry| entry.map(|entry| entry.path())),
                    "SysInfo",
                )?;
            }
        }
        let photos_dir = match select_photo_named_entry(
            std::fs::read_dir(mountpoint)?.map(|entry| entry.map(|entry| entry.path())),
            "Photos",
        )? {
            Some(path) => path,
            None => {
                let path = mountpoint.join("Photos");
                std::fs::create_dir(&path)?;
                path
            }
        };
        if !std::fs::symlink_metadata(&photos_dir)?.file_type().is_dir() {
            return Err(photo_err("Photos must be a directory"));
        }
        reject_pending_photo_write_stages(&photos_dir, ".rpodlib-photo-")?;
        let needs_time_conversion = self.photos.iter().any(|photo| {
            photo
                .pending_photo_timestamp
                .as_ref()
                .is_some_and(|entry| photo.creation_date == entry.initial_creation_date)
        });
        let destination_shift = if needs_time_conversion {
            Some(
                photo_timezone_shift(mountpoint)?
                    .or_else(crate::tzinfo::host_timezone)
                    .unwrap_or(0),
            )
        } else {
            None
        };
        // Validate the values actually destined for the 32-bit PhotoDB fields
        // before generating or staging any thumbnails. Pending timestamps may
        // legitimately be outside that range until rebased to this device.
        let creation_dates: Vec<i64> = self
            .photos
            .iter()
            .map(|photo| {
                let creation = match &photo.pending_photo_timestamp {
                    Some(entry) if photo.creation_date == entry.initial_creation_date => {
                        photo_creation_timestamp(
                            entry.unix_seconds,
                            destination_shift
                                .ok_or_else(|| photo_err("photo timezone unavailable"))?,
                        )?
                    }
                    _ => photo.creation_date,
                };
                if !(0..=i64::from(u32::MAX)).contains(&creation) {
                    return Err(photo_err("photo creation timestamp is out of range"));
                }
                if !(0..=i64::from(u32::MAX)).contains(&photo.digitized_date) {
                    return Err(photo_err("photo digitized timestamp is out of range"));
                }
                Ok(creation)
            })
            .collect::<crate::Result<_>>()?;
        // Validate identity before decoding images or creating thumbnail files.
        // An album may repeat a member, but each photo in the library is unique.
        let mut photo_pointers = std::collections::HashSet::new();
        for photo in &self.photos {
            if !photo_pointers.insert(Arc::as_ptr(photo)) {
                return Err(photo_err("duplicate photo reference in PhotoDB"));
            }
        }
        for member in self.photo_albums.iter().flat_map(|album| &album.members) {
            if !photo_pointers.contains(&Arc::as_ptr(member)) {
                return Err(photo_err("album references a photo outside the PhotoDB"));
            }
        }
        let mut snapshot = self.clone();
        let has_pending = self.photos.iter().any(|photo| {
            photo
                .thumbnail
                .as_ref()
                .is_some_and(crate::Thumb::is_pending)
        });
        let needs_thumbs = has_pending
            || self.photos.iter().any(|photo| {
                photo
                    .thumbnail
                    .as_ref()
                    .is_some_and(|thumb| !thumb.ipod_items().is_empty())
            });
        let existing_thumbs = select_photo_named_entry(
            std::fs::read_dir(&photos_dir)?.map(|entry| entry.map(|entry| entry.path())),
            "Thumbs",
        )?;
        let thumbs_dir = if !needs_thumbs {
            let path = existing_thumbs;
            if let Some(path) = &path {
                if !std::fs::symlink_metadata(path)?.file_type().is_dir() {
                    return Err(photo_err("Photos/Thumbs must be a directory"));
                }
            }
            path
        } else {
            let path = match existing_thumbs {
                Some(path) => path,
                None if has_pending => {
                    let path = photos_dir.join("Thumbs");
                    std::fs::create_dir(&path)?;
                    path
                }
                None => return Err(photo_err("Photos/Thumbs directory not found")),
            };
            if !std::fs::symlink_metadata(&path)?.file_type().is_dir() {
                return Err(photo_err("Photos/Thumbs must be a directory"));
            }
            Some(path)
        };
        // libgpod writes the device's photo-format records even when there
        // are no pending images or thumbnail directory.
        let photo_formats = match discover_photo_formats(mountpoint, sysinfo) {
            Ok(formats) => formats,
            Err(error) if has_pending => return Err(error),
            Err(_) => Vec::new(),
        };
        if let Some(directory) = thumbs_dir.as_deref() {
            let relevant = relevant_photo_thumbnail_names(self.photos.iter(), &photo_formats);
            validate_photo_thumbnail_names(directory, &relevant)?;
        }
        merge_photo_formats(&photo_formats, &mut snapshot.file_formats, has_pending)?;
        snapshot
            .header_metadata
            .retain_file_format_headers(&snapshot.file_formats);
        let (generated, mut generated_files) = if has_pending {
            prepare_photo_thumbnails(
                &photo_formats,
                thumbs_dir.as_ref().unwrap(),
                &self.photos,
                thumbnail_limit,
            )?
        } else {
            (vec![None; self.photos.len()], Vec::new())
        };
        for (index, photo) in self.photos.iter().enumerate() {
            let items: &[crate::artwork::IpodThumbItem] = match &photo.thumbnail {
                Some(crate::artwork::Thumb::Ipod { items, .. }) => items,
                Some(thumb) if thumb.is_pending() => &[],
                _ => return Err(photo_err("photo requires an on-device thumbnail")),
            };
            for item in items {
                if !snapshot
                    .file_formats
                    .iter()
                    .any(|(id, _)| *id == item.format_id)
                {
                    return Err(photo_err("photo thumbnail format is absent from PhotoDB"));
                }
                let mut components = item.filename.split(':');
                let valid = components.next() == Some("")
                    && components
                        .next()
                        .is_some_and(|part| part.eq_ignore_ascii_case("Thumbs"));
                let name = components.next().unwrap_or("");
                if !valid
                    || name.is_empty()
                    || name == "."
                    || name == ".."
                    || name.contains(['/', '\\'])
                    || components.next().is_some()
                {
                    return Err(photo_err("invalid photo thumbnail path"));
                }
                let path = crate::paths::get_path(thumbs_dir.as_ref().unwrap(), name)
                    .ok_or_else(|| photo_err("photo thumbnail file not found"))?;
                let metadata = std::fs::symlink_metadata(path)?;
                if !metadata.file_type().is_file()
                    || item.size == 0
                    || u64::from(item.offset) + u64::from(item.size) > metadata.len()
                {
                    return Err(photo_err("invalid photo thumbnail file range"));
                }
            }
            let mut updated = photo.as_ref().clone();
            updated.creation_date = creation_dates[index];
            updated.pending_photo_timestamp = None;
            if let Some(thumbnail) = &generated[index] {
                updated.thumbnail = Some(thumbnail.clone());
            }
            updated.id = 0x40u32
                .checked_add(u32::try_from(index).map_err(|_| photo_err("too many photos"))?)
                .ok_or_else(|| photo_err("photo ID overflow"))?;
            let updated = Arc::new(updated);
            snapshot.photos[index] = updated;
        }
        let mut compacted = if let Some(directory) = thumbs_dir.as_deref() {
            compact_photo_thumbnails(
                directory,
                &mut snapshot.photos,
                &generated_files,
                &photo_formats,
            )?
        } else {
            Vec::new()
        };
        let appended = if let Some(directory) = thumbs_dir.as_deref() {
            plan_photo_appends(
                directory,
                &mut snapshot.photos,
                &mut generated_files,
                &mut compacted,
                &photo_formats,
                thumbnail_limit,
            )?
        } else {
            Vec::new()
        };
        let mut replacements = std::collections::HashMap::new();
        for (original, updated) in self.photos.iter().zip(&snapshot.photos) {
            replacements.insert(Arc::as_ptr(original), Arc::clone(updated));
        }
        let photo_count =
            i32::try_from(snapshot.photos.len()).map_err(|_| photo_err("too many photos"))?;
        let mut id = 100i32
            .checked_add(photo_count)
            .ok_or_else(|| photo_err("album ID overflow"))?;
        let mut previous = 100i32;
        for (index, album) in snapshot.photo_albums.iter_mut().enumerate() {
            // The preflight identity check resolved every member in this snapshot.
            album.refresh_member_refs(|member| replacements.get(&Arc::as_ptr(member)).cloned());
            album.album_id = id;
            album.prev_album_id = previous;
            id = id
                .checked_add(1)
                .ok_or_else(|| photo_err("album ID overflow"))?;
            previous = previous
                .checked_add(1)
                .ok_or_else(|| photo_err("album ID overflow"))?;
            if index != 0 {
                previous = previous
                    .checked_add(
                        i32::try_from(album.members.len())
                            .map_err(|_| photo_err("too many album members"))?,
                    )
                    .ok_or_else(|| photo_err("album ID overflow"))?;
            }
        }
        let bytes = crate::artworkdb::serialize_photo_db(&snapshot)?;
        let cleanup_error = install_photo_database(
            &photos_dir,
            thumbs_dir.as_deref(),
            &generated_files,
            &compacted,
            &appended,
            &photo_formats,
            &snapshot,
            &bytes,
        )?;
        *self = snapshot;
        Ok(match cleanup_error {
            Some(error) => PhotoDbWriteStatus::CommittedWithCleanupError(error),
            None => PhotoDbWriteStatus::Complete,
        })
    }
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
        if let Some(path) = db.mountpoint.as_deref() {
            db.byte_order = detect_photo_byte_order(path);
        }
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

    /// Remove members of a detached album that no longer belong to this database.
    ///
    /// Returns the number removed and preserves the order and duplicates of
    /// remaining members. Membership uses photo identity, never an on-disk ID.
    /// Pass the album to every `write_to_mountpoint_with_detached_albums` call
    /// while it is detached so surviving members continue to be recognized.
    /// Albums have no origin marker in the Rust API: pruning against a different
    /// database will remove members that are not shared with that database.
    pub fn prune_detached_album(&self, album: &mut PhotoAlbum) -> usize {
        let live: std::collections::HashSet<_> = self.photos.iter().map(Arc::as_ptr).collect();
        let previous = album.members.len();
        album.retain_members(|member| live.contains(&Arc::as_ptr(member)));
        previous - album.members.len()
    }

    /// Insert an album only if all its members belong to this database.
    ///
    /// On success, returns the album index. On failure, returns the unchanged
    /// album so the caller can prune stale members and retry. Membership is
    /// checked by photo identity, never by an on-disk ID. Albums do not retain
    /// an originating database marker in the Rust API.
    pub fn try_add_album(&mut self, album: PhotoAlbum, pos: i32) -> Result<usize, PhotoAlbum> {
        let live: std::collections::HashSet<_> = self.photos.iter().map(Arc::as_ptr).collect();
        if album
            .members
            .iter()
            .any(|member| !live.contains(&Arc::as_ptr(member)))
        {
            return Err(album);
        }
        let index = insert_index(pos, self.photo_albums.len());
        self.photo_albums.insert(index, album);
        Ok(index)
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
            // Deduplicate identities before scanning the library. An album
            // can contain the same photo repeatedly, and global removal takes
            // every occurrence from every album.
            let removed: std::collections::HashSet<_> = self.photo_albums[album_idx]
                .members
                .iter()
                .map(Arc::as_ptr)
                .collect();
            for album in &mut self.photo_albums {
                album.retain_members(|photo| !removed.contains(&Arc::as_ptr(photo)));
            }
            self.photos
                .retain(|photo| !removed.contains(&Arc::as_ptr(photo)));
        }
        self.photo_albums.remove(album_idx);
    }

    /// Adds `photo` to the album at `album_idx` at position `pos` (`-1` = append).
    ///
    /// Mirrors `itdb_photodb_photoalbum_add_photo()`.
    pub fn album_add_photo(&mut self, album_idx: usize, photo: Arc<Artwork>, pos: i32) {
        if let Some(alb) = self.photo_albums.get_mut(album_idx) {
            let idx = insert_index(pos, alb.members.len());
            alb.insert_member(idx, photo);
        }
    }

    /// Removes the first occurrence of `photo` from a non-master album, or
    /// removes all album occurrences and the master photo-list entry when
    /// `album_idx` is `None` or `Some(0)`.
    ///
    /// Mirrors `itdb_photodb_remove_photo()`.
    pub fn remove_photo(&mut self, album_idx: Option<usize>, photo: &Arc<Artwork>) {
        let is_master = album_idx.is_none_or(|i| i == 0);
        if is_master {
            for alb in &mut self.photo_albums {
                alb.retain_members(|m| !Arc::ptr_eq(m, photo));
            }
            self.photos.retain(|m| !Arc::ptr_eq(m, photo));
        } else if let Some(i) = album_idx {
            if let Some(alb) = self.photo_albums.get_mut(i) {
                if let Some(position) = alb
                    .members
                    .iter()
                    .position(|member| Arc::ptr_eq(member, photo))
                {
                    alb.remove_member(position);
                }
            }
        }
    }
}

// Mirror the normal control-directory precedence while propagating directory
// errors and recognizing dangling or case-colliding device entries.
fn find_photo_recovery_device_dir(mountpoint: &std::path::Path) -> crate::Result<Option<PathBuf>> {
    fn child(parent: &std::path::Path, name: &str) -> crate::Result<Option<PathBuf>> {
        select_photo_named_entry(
            std::fs::read_dir(parent)?.map(|entry| entry.map(|entry| entry.path())),
            name,
        )
    }
    for name in ["iTunes_Control", "iPod_Control"] {
        if let Some(control) = child(mountpoint, name)? {
            return child(&control, "Device");
        }
    }
    if let Some(itunes) = child(mountpoint, "iTunes")? {
        if std::fs::metadata(&itunes)?.is_dir() {
            if let Some(control) = child(&itunes, "iTunes_Control")? {
                return child(&control, "Device");
            }
        }
    }
    Ok(None)
}

// Never silently bypass a retained or interrupted staging area. The caller can
// inspect its recovery note or artifacts before explicitly removing it.
fn list_pending_photo_write_stages(
    directory: &std::path::Path,
    prefix: &str,
) -> crate::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| {
            name.get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        }) {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

fn reject_pending_photo_write_stages(
    directory: &std::path::Path,
    prefix: &str,
) -> crate::Result<()> {
    if let Some(path) = list_pending_photo_write_stages(directory, prefix)?
        .into_iter()
        .next()
    {
        return Err(photo_err(format!(
            "pending recovery entry must be inspected: {}",
            path.display()
        )));
    }
    Ok(())
}

// Case-repair the database name without following dangling symlinks, hiding
// directory errors, or selecting arbitrarily between case-colliding entries.
fn find_photo_database(directory: &std::path::Path) -> crate::Result<Option<PathBuf>> {
    select_photo_database(
        std::fs::read_dir(directory)?.map(|entry| entry.map(|entry| entry.path())),
    )
}

fn select_photo_database(
    paths: impl IntoIterator<Item = std::io::Result<PathBuf>>,
) -> crate::Result<Option<PathBuf>> {
    select_photo_named_entry(paths, "Photo Database")
}

fn select_photo_named_entry(
    paths: impl IntoIterator<Item = std::io::Result<PathBuf>>,
    name: &str,
) -> crate::Result<Option<PathBuf>> {
    let mut found: Option<PathBuf> = None;
    for path in paths {
        let path = path?;
        if !path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(name))
        {
            continue;
        }
        if let Some(previous) = &found {
            return Err(photo_err(format!(
                "ambiguous {name} names: {previous:?} and {path:?}"
            )));
        }
        found = Some(path);
    }
    Ok(found)
}

// A device treats thumbnail names case-insensitively. Check names this write
// may read or retire, leaving unrelated entries alone.
fn relevant_photo_thumbnail_names<'a>(
    photos: impl Iterator<Item = &'a Arc<Artwork>>,
    formats: &[crate::sysinfo::ArtworkFormat],
) -> std::collections::HashSet<String> {
    let mut names: std::collections::HashSet<_> = photos
        .filter_map(|photo| photo.thumbnail.as_ref())
        .flat_map(|thumb| thumb.ipod_items())
        .filter_map(|item| photo_thumb_name(&item.filename))
        .map(str::to_ascii_lowercase)
        .collect();
    for format in formats {
        for index in 0..50 {
            names.insert(format!("f{}_{index}.ithmb", format.format_id));
        }
    }
    names
}

fn validate_photo_thumbnail_names(
    directory: &std::path::Path,
    relevant: &std::collections::HashSet<String>,
) -> crate::Result<()> {
    let mut conflicts = PhotoNameConflicts::default();
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            conflicts.record(relevant, name);
        }
    }
    conflicts.finish(directory)
}

#[derive(Default)]
struct PhotoNameConflicts {
    names: std::collections::HashMap<String, String>,
    errors: Vec<String>,
    omitted: usize,
}

impl PhotoNameConflicts {
    fn record(&mut self, relevant: &std::collections::HashSet<String>, name: &str) {
        let key = name.to_ascii_lowercase();
        if !relevant.contains(&key) {
            return;
        }
        if let Some(previous) = self.names.get(&key) {
            let (first, second) = if previous.as_str() < name {
                (previous.as_str(), name)
            } else {
                (name, previous.as_str())
            };
            if self.errors.len() < 8 {
                self.errors.push(format!("{first} and {second}"));
            } else {
                self.omitted += 1;
            }
        } else {
            self.names.insert(key, name.to_owned());
        }
    }

    fn finish(mut self, directory: &std::path::Path) -> crate::Result<()> {
        if self.errors.is_empty() {
            return Ok(());
        }
        if self.omitted != 0 {
            self.errors
                .push(format!("{} additional name collisions", self.omitted));
        }
        Err(photo_err(format!(
            "ambiguous photo thumbnail name in {}: {}",
            directory.display(),
            self.errors.join("; ")
        )))
    }
}

fn photo_err(message: impl Into<String>) -> crate::Error {
    crate::Error::parse(crate::ErrorKind::ArtworkDb, message)
}

fn photo_creation_timestamp(seconds: i64, shift: i32) -> crate::Result<i64> {
    let encoded = photo_provisional_timestamp(seconds, shift)?;
    if !(0..=i64::from(u32::MAX)).contains(&encoded) {
        return Err(photo_err("photo timestamp is out of range"));
    }
    Ok(encoded)
}

fn photo_timezone_shift(mountpoint: &std::path::Path) -> crate::Result<Option<i32>> {
    // An absent mountpoint has historically used the host timezone. Preserve
    // that fallback while rejecting ambiguous names on a present device.
    if !mountpoint.is_dir() {
        return Ok(None);
    }
    let Some(device) = find_photo_recovery_device_dir(mountpoint)? else {
        return Ok(None);
    };
    if !std::fs::symlink_metadata(&device)?.file_type().is_dir() {
        return Err(photo_err("device directory must be a directory"));
    }
    let preferences = select_photo_named_entry(
        std::fs::read_dir(device)?.map(|entry| entry.map(|entry| entry.path())),
        "Preferences",
    )?;
    Ok(preferences.and_then(|path| crate::tzinfo::read_prefs_timezone(&path)))
}

fn detect_photo_byte_order(mountpoint: &std::path::Path) -> crate::image::ByteOrder {
    use crate::image::ByteOrder;
    use std::io::Read;
    for (path, magic) in [
        (crate::paths::get_itunesdb_path(mountpoint), *b"mhbd"),
        (crate::paths::get_artworkdb_path(mountpoint), *b"mhfd"),
        (crate::paths::get_photodb_path(mountpoint), *b"mhfd"),
    ] {
        if let Some(path) = path {
            let mut found = [0u8; 4];
            if std::fs::File::open(path)
                .and_then(|mut file| file.read_exact(&mut found))
                .is_ok()
            {
                if found == magic {
                    return ByteOrder::Little;
                }
                if found == [magic[3], magic[2], magic[1], magic[0]] {
                    return ByteOrder::Big;
                }
            }
        }
    }
    if let Some(control) = crate::paths::get_control_dir(mountpoint) {
        if control
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("iTunes_Control"))
            && control
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("iTunes"))
        {
            return ByteOrder::Big;
        }
    }
    ByteOrder::Little
}

struct PhotoCompaction {
    source: PathBuf,
    filename: String,
    size: u64,
    slots: Vec<u64>,
    tail: Vec<Vec<u8>>,
}

// Plan live slots using libgpod's last-slot-into-hole order. The installer
// streams a snapshot and writes these slots without buffering the whole file.
fn compact_photo_thumbnails(
    directory: &std::path::Path,
    photos: &mut [Arc<Artwork>],
    generated: &[crate::artworkdb::GeneratedIthmb],
    formats: &[crate::sysinfo::ArtworkFormat],
) -> crate::Result<Vec<PhotoCompaction>> {
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    let relevant = relevant_photo_thumbnail_names(photos.iter(), &[]);
    validate_photo_thumbnail_names(directory, &relevant)?;
    let mut reserved = HashSet::new();
    for entry in std::fs::read_dir(directory)? {
        if let Some(name) = entry?.file_name().to_str() {
            reserved.insert(name.to_ascii_lowercase());
        }
    }
    let generated_names: HashSet<_> = generated
        .iter()
        .map(|file| file.filename.to_ascii_lowercase())
        .collect();
    for file in generated.iter() {
        if let Some(name) = file.filename.strip_prefix(":Thumbs:") {
            reserved.insert(name.to_ascii_lowercase());
        }
    }
    let mut groups: BTreeMap<PathBuf, Vec<(usize, usize)>> = BTreeMap::new();
    for (photo_index, photo) in photos.iter().enumerate() {
        if let Some(crate::artwork::Thumb::Ipod { items, .. }) = &photo.thumbnail {
            for (item_index, item) in items.iter().enumerate() {
                if generated_names.contains(&item.filename.to_ascii_lowercase()) {
                    continue;
                }
                let name = item
                    .filename
                    .strip_prefix(":Thumbs:")
                    .or_else(|| item.filename.split(':').nth(2))
                    .ok_or_else(|| photo_err("invalid photo thumbnail path"))?;
                let path = crate::paths::get_path(directory, name)
                    .ok_or_else(|| photo_err("photo thumbnail file not found"))?;
                groups
                    .entry(path)
                    .or_default()
                    .push((photo_index, item_index));
            }
        }
    }
    let mut old_files = Vec::new();
    for (path, refs) in groups {
        let item = &photos[refs[0].0].thumbnail.as_ref().unwrap().ipod_items()[refs[0].1];
        let image_size = item.size as usize;
        let size = photo_slot_size(item, formats)?;
        let format_id = item.format_id;
        let original_len = std::fs::metadata(&path)?.len();
        if size == 0 || original_len % size as u64 != 0 {
            return Err(photo_err("invalid thumbnail slot size"));
        }
        let mut offsets = BTreeSet::new();
        for &(photo_index, item_index) in &refs {
            let item = &photos[photo_index].thumbnail.as_ref().unwrap().ipod_items()[item_index];
            if item.size as usize != image_size
                || photo_slot_size(item, formats)? != size
                || item.offset as usize % size != 0
            {
                return Err(photo_err("inconsistent thumbnail slots"));
            }
            offsets.insert(item.offset as usize);
        }
        let compact_len = offsets
            .len()
            .checked_mul(size)
            .ok_or_else(|| photo_err("thumbnail size overflow"))?;
        if compact_len as u64 == original_len {
            continue;
        }
        let mut moved = BTreeMap::new();
        for slot in 0..offsets.len() {
            let target = slot * size;
            if !offsets.contains(&target) {
                let last = *offsets.iter().next_back().unwrap();
                offsets.remove(&last);
                offsets.insert(target);
                moved.insert(last, target);
            }
        }
        let sources: BTreeMap<usize, usize> = moved.iter().map(|(&from, &to)| (to, from)).collect();
        let slots = (0..offsets.len())
            .map(|slot| {
                let target = slot * size;
                *sources.get(&target).unwrap_or(&target) as u64
            })
            .collect();
        let mut index = 1u32;
        let name = loop {
            let name = format!("F{format_id}_{index}.ithmb");
            if reserved.insert(name.to_ascii_lowercase()) {
                break name;
            }
            index = index
                .checked_add(1)
                .ok_or_else(|| photo_err("photo thumbnail index overflow"))?;
        };
        let filename = format!(":Thumbs:{name}");
        for (photo_index, item_index) in refs {
            let photo = Arc::make_mut(&mut photos[photo_index]);
            if let Some(crate::artwork::Thumb::Ipod { items, .. }) = &mut photo.thumbnail {
                let item = &mut items[item_index];
                if let Some(&offset) = moved.get(&(item.offset as usize)) {
                    item.offset = u32::try_from(offset)
                        .map_err(|_| photo_err("thumbnail offset overflow"))?;
                }
                item.filename = filename.clone();
            }
        }
        old_files.push(PhotoCompaction {
            source: path,
            filename,
            size: size as u64,
            slots,
            tail: Vec::new(),
        });
    }
    Ok(old_files)
}

fn photo_slot_size(
    item: &crate::artwork::IpodThumbItem,
    formats: &[crate::sysinfo::ArtworkFormat],
) -> crate::Result<usize> {
    let image_size = item.size as usize;
    let mut slot = None;
    for format in formats
        .iter()
        .filter(|format| format.format_id == item.format_id)
    {
        let padded = usize::try_from(format.padding)
            .ok()
            .unwrap_or(0)
            .max(image_size);
        if slot.is_some_and(|previous| previous != padded) {
            return Err(photo_err("conflicting thumbnail slot sizes"));
        }
        slot = Some(padded);
    }
    Ok(slot.unwrap_or(image_size))
}

struct PhotoAppend {
    source: PathBuf,
    original_len: u64,
    bytes: Vec<u8>,
}

fn append_prefix_len(existing: u64, pending: usize, slot: usize, limit: u64) -> usize {
    if existing >= limit || slot == 0 || pending % slot != 0 {
        return 0;
    }
    let remaining = limit - existing;
    let count = remaining / slot as u64 + u64::from(remaining % slot as u64 != 0);
    let max = count.saturating_mul(slot as u64).min(pending as u64);
    if existing
        .checked_add(max)
        .is_none_or(|total| total > u32::MAX as u64)
    {
        return 0;
    }
    max as usize
}

fn plan_photo_appends(
    directory: &std::path::Path,
    photos: &mut [Arc<Artwork>],
    generated: &mut Vec<crate::artworkdb::GeneratedIthmb>,
    compacted: &mut [PhotoCompaction],
    formats: &[crate::sysinfo::ArtworkFormat],
    limit: u64,
) -> crate::Result<Vec<PhotoAppend>> {
    let relevant = relevant_photo_thumbnail_names(photos.iter(), &[]);
    validate_photo_thumbnail_names(directory, &relevant)?;
    let mut appends: Vec<PhotoAppend> = Vec::new();
    let mut remaining: Vec<crate::artworkdb::GeneratedIthmb> = Vec::new();
    for mut file in std::mem::take(generated) {
        let Some(pending) = photos
            .iter()
            .filter_map(|photo| photo.thumbnail.as_ref())
            .flat_map(|thumb| thumb.ipod_items())
            .find(|item| item.filename == file.filename)
        else {
            return Err(photo_err("generated thumbnail has no photo reference"));
        };
        let format_id = pending.format_id;
        let size = pending.size;
        let slot = photo_slot_size(pending, formats)?;
        let prefix = format!(":Thumbs:F{format_id}_");
        let index = file
            .filename
            .strip_prefix(&prefix)
            .and_then(|name| name.strip_suffix(".ithmb"))
            .and_then(|value| value.parse::<u32>().ok())
            .ok_or_else(|| photo_err("invalid generated photo filename"))?;
        let mut consumed = 0usize;
        loop {
            // A previous generated file may have become partially empty when its
            // first slots were appended to an existing (possibly compacted) file.
            // Fill it before creating another rollover file, in filename order.
            let generated_candidate = remaining
                .iter()
                .enumerate()
                .filter_map(|(position, previous)| {
                    let previous_index = previous
                        .filename
                        .strip_prefix(&prefix)?
                        .strip_suffix(".ithmb")?
                        .parse::<u32>()
                        .ok()?;
                    if previous_index >= index
                        || append_prefix_len(
                            previous.bytes.len() as u64,
                            file.bytes.len() - consumed,
                            slot,
                            limit,
                        ) == 0
                    {
                        return None;
                    }
                    let compatible = previous.bytes.is_empty()
                        || photos
                            .iter()
                            .filter_map(|photo| photo.thumbnail.as_ref())
                            .flat_map(|thumb| thumb.ipod_items())
                            .any(|item| {
                                item.filename == previous.filename
                                    && item.format_id == format_id
                                    && item.size == size
                            });
                    compatible.then_some((previous_index, position))
                })
                .min_by_key(|(previous_index, _)| *previous_index);
            let mut selected = None;
            for candidate in 1..index {
                if generated_candidate
                    .is_some_and(|(previous_index, _)| candidate >= previous_index)
                {
                    break;
                }
                let name = format!("F{format_id}_{candidate}.ithmb");
                let Some(path) = crate::paths::get_path(directory, &name) else {
                    continue;
                };
                let metadata = std::fs::symlink_metadata(&path)?;
                let compact_index = compacted.iter().position(|plan| plan.source == path);
                // Compaction has already rewritten the surviving references.
                // Removed photos must not disqualify an otherwise compatible
                // output file, and an orphan has no live references at all.
                let live_name = compact_index
                    .and_then(|index| photo_thumb_name(&compacted[index].filename))
                    .unwrap_or(&name);
                let refs: Vec<_> = photos
                    .iter()
                    .filter_map(|photo| photo.thumbnail.as_ref())
                    .flat_map(|thumb| thumb.ipod_items())
                    .filter(|item| {
                        photo_thumb_name(&item.filename)
                            .is_some_and(|existing| existing.eq_ignore_ascii_case(live_name))
                    })
                    .collect();
                if refs.is_empty()
                    || refs
                        .iter()
                        .any(|item| item.format_id != format_id || item.size != size)
                {
                    continue;
                }
                let append_index = appends.iter().position(|plan| plan.source == path);
                let length = if let Some(index) = compact_index {
                    let plan = &compacted[index];
                    if plan.size != slot as u64 {
                        continue;
                    }
                    (plan.slots.len() as u64)
                        .checked_mul(plan.size)
                        .and_then(|length| {
                            plan.tail.iter().try_fold(length, |length, bytes| {
                                length.checked_add(bytes.len() as u64)
                            })
                        })
                        .ok_or_else(|| photo_err("thumbnail size overflow"))?
                } else if let Some(index) = append_index {
                    appends[index]
                        .original_len
                        .checked_add(appends[index].bytes.len() as u64)
                        .ok_or_else(|| photo_err("thumbnail size overflow"))?
                } else {
                    metadata.len()
                };
                let prefix_len =
                    append_prefix_len(length, file.bytes.len() - consumed, slot, limit);
                if !metadata.file_type().is_file()
                    || slot == 0
                    || length % slot as u64 != 0
                    || prefix_len == 0
                {
                    continue;
                }
                let filename = compact_index
                    .map(|index| compacted[index].filename.clone())
                    .unwrap_or_else(|| refs[0].filename.clone());
                selected = Some((
                    path,
                    length,
                    filename,
                    prefix_len,
                    compact_index,
                    append_index,
                    metadata.len(),
                ));
                break;
            }
            if selected.is_none() {
                if let Some((_, position)) = generated_candidate {
                    let previous = &mut remaining[position];
                    let length = previous.bytes.len() as u64;
                    let prefix_len =
                        append_prefix_len(length, file.bytes.len() - consumed, slot, limit);
                    for photo in photos.iter_mut() {
                        let photo = Arc::make_mut(photo);
                        if let Some(crate::artwork::Thumb::Ipod { items, .. }) =
                            &mut photo.thumbnail
                        {
                            for item in items
                                .iter_mut()
                                .filter(|item| item.filename == file.filename)
                            {
                                if (item.offset as usize) < prefix_len {
                                    item.offset = u32::try_from(length + u64::from(item.offset))
                                        .map_err(|_| photo_err("thumbnail offset overflow"))?;
                                    item.filename = previous.filename.clone();
                                } else {
                                    item.offset -= u32::try_from(prefix_len)
                                        .map_err(|_| photo_err("thumbnail offset overflow"))?;
                                }
                            }
                        }
                    }
                    previous
                        .bytes
                        .extend_from_slice(&file.bytes[consumed..consumed + prefix_len]);
                    consumed += prefix_len;
                    if consumed == file.bytes.len() {
                        remaining.push(crate::artworkdb::GeneratedIthmb {
                            filename: file.filename.clone(),
                            bytes: Vec::new(),
                        });
                        break;
                    }
                    continue;
                }
            }
            if let Some((
                source,
                original_len,
                filename,
                prefix_len,
                compact_index,
                append_index,
                disk_len,
            )) = selected
            {
                for photo in photos.iter_mut() {
                    let photo = Arc::make_mut(photo);
                    if let Some(crate::artwork::Thumb::Ipod { items, .. }) = &mut photo.thumbnail {
                        for item in items
                            .iter_mut()
                            .filter(|item| item.filename == file.filename)
                        {
                            if (item.offset as usize) < prefix_len {
                                item.offset = u32::try_from(original_len + u64::from(item.offset))
                                    .map_err(|_| photo_err("thumbnail offset overflow"))?;
                                item.filename = filename.clone();
                            } else {
                                item.offset -= u32::try_from(prefix_len)
                                    .map_err(|_| photo_err("thumbnail offset overflow"))?;
                            }
                        }
                    }
                }
                let complete = consumed + prefix_len == file.bytes.len();
                if let Some(index) = append_index {
                    appends[index]
                        .bytes
                        .extend_from_slice(&file.bytes[consumed..consumed + prefix_len]);
                } else {
                    let prefix = if consumed == 0 && complete {
                        std::mem::take(&mut file.bytes)
                    } else {
                        file.bytes[consumed..consumed + prefix_len].to_vec()
                    };
                    if let Some(index) = compact_index {
                        compacted[index].tail.push(prefix);
                    } else {
                        appends.push(PhotoAppend {
                            source,
                            original_len: disk_len,
                            bytes: prefix,
                        });
                    }
                }
                if complete {
                    // The generated filename was never installed. Reuse it
                    // before later indices if another batch needs a new file.
                    remaining.push(crate::artworkdb::GeneratedIthmb {
                        filename: file.filename.clone(),
                        bytes: Vec::new(),
                    });
                    break;
                }
                consumed += prefix_len;
            } else {
                if consumed != 0 {
                    file.bytes.drain(..consumed);
                }
                remaining.push(file);
                break;
            }
        }
    }
    remaining.retain(|file| !file.bytes.is_empty());
    *generated = remaining;
    Ok(appends)
}

fn discover_photo_formats(
    mountpoint: &std::path::Path,
    override_info: Option<&crate::device::FlatSysInfo>,
) -> crate::Result<Vec<crate::sysinfo::ArtworkFormat>> {
    let disk_info = override_info
        .is_none()
        .then(|| crate::device::FlatSysInfo::read(mountpoint))
        .flatten();
    let flat = override_info.or(disk_info.as_ref());
    let info = crate::ipod_info::resolve_ipod_info(
        flat.and_then(|value| value.get("SerialNumber")),
        flat.and_then(|value| value.get("ModelNumStr")),
    );
    let extended = crate::paths::get_device_dir(mountpoint)
        .and_then(|dir| crate::paths::get_path(dir, "SysInfoExtended"))
        .map(crate::sysinfo::SysInfoProperties::from_file)
        .transpose()?;
    let capabilities = match extended.as_ref() {
        Some(properties) => {
            crate::device::DeviceCapabilities::with_sysinfo(info.generation, properties)
        }
        None => crate::device::DeviceCapabilities::new(info.generation),
    };
    Ok(capabilities.photo_formats())
}

type PhotoSysInfoInstaller =
    fn(&std::path::Path, &crate::device::FlatSysInfo) -> crate::Result<Option<crate::Error>>;

// An Ok result confirms installation and carries any subsequent cleanup error.
fn write_photo_sysinfo(
    mountpoint: &std::path::Path,
    info: &crate::device::FlatSysInfo,
) -> crate::Result<Option<crate::Error>> {
    write_photo_sysinfo_with_operations(
        mountpoint,
        info,
        |from, to| std::fs::rename(from, to),
        cleanup_photo_sysinfo_stage,
    )
}

type PhotoSysInfoCleanup =
    fn(&std::path::Path, &std::path::Path, &std::path::Path) -> Option<std::io::Error>;

fn write_photo_sysinfo_with_operations(
    mountpoint: &std::path::Path,
    info: &crate::device::FlatSysInfo,
    rename: PhotoRename,
    cleanup: PhotoSysInfoCleanup,
) -> crate::Result<Option<crate::Error>> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_SYSINFO: AtomicU64 = AtomicU64::new(0);
    let device = find_photo_recovery_device_dir(mountpoint)?
        .ok_or_else(|| photo_err("device directory not found for SysInfo"))?;
    if !std::fs::symlink_metadata(&device)?.file_type().is_dir() {
        return Err(photo_err("device directory must be a directory"));
    }
    reject_pending_photo_write_stages(&device, ".rpodlib-sysinfo-")?;
    let existing = select_photo_named_entry(
        std::fs::read_dir(&device)?.map(|entry| entry.map(|entry| entry.path())),
        "SysInfo",
    )?;
    let previous = match &existing {
        Some(path) => {
            if !std::fs::symlink_metadata(path)?.file_type().is_file() {
                return Err(photo_err("SysInfo must be a regular file"));
            }
            Some(std::fs::read(path)?)
        }
        None => None,
    };
    let target = existing.unwrap_or_else(|| device.join("SysInfo"));
    let stage = loop {
        let path = device.join(format!(
            ".rpodlib-sysinfo-{}-{}",
            std::process::id(),
            NEXT_SYSINFO.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => break path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let staged = stage.join("new");
    let backup = stage.join("previous");
    let mut uncertain = false;
    let result: crate::Result<()> = (|| {
        let bytes = info.to_bytes();
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        if let Some(expected) = &previous {
            if !std::fs::symlink_metadata(&target)?.file_type().is_file()
                || std::fs::read(&target)? != *expected
            {
                return Err(photo_err("SysInfo changed during staging"));
            }
            rename(&target, &backup)?;
            if let Err(error) = rename(&staged, &target) {
                return match rename(&backup, &target) {
                    Ok(()) => Err(error.into()),
                    Err(restore) => {
                        uncertain = true;
                        Err(photo_err(format!("SysInfo installation failed: {error}; rollback failed: {restore}; recovery files retained in {}", stage.display())))
                    }
                };
            }
        } else {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)?;
            if let Err(error) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
                drop(file);
                return match std::fs::remove_file(&target) {
                    Ok(()) => Err(error.into()),
                    Err(cleanup) => {
                        uncertain = true;
                        Err(photo_err(format!("SysInfo write failed: {error}; partial file could not be removed: {cleanup}; recovery files retained in {}", stage.display())))
                    }
                };
            }
        }
        Ok(())
    })();
    if uncertain {
        let note_path = stage.join("recovery.txt");
        let error = result.unwrap_err();
        let note = write_photo_sysinfo_recovery_note(&stage, &target, false, &error.to_string());
        return match note {
            Ok(()) => Err(photo_err(format!(
                "{error}; recovery note: {}",
                note_path.display()
            ))),
            Err(note_error) => Err(photo_err(format!(
                "{error}; could not write recovery note {}: {note_error}",
                note_path.display()
            ))),
        };
    }
    let cleanup_error = cleanup(&stage, &backup, &staged);
    let note = if cleanup_error.is_some() && photo_stage_is_directory(&stage) {
        let path = stage.join("recovery.txt");
        let cleanup_reason = cleanup_error.as_ref().unwrap().to_string();
        let failure = match result.as_ref() {
            Ok(()) => format!("SysInfo cleanup failed: {cleanup_reason}"),
            Err(error) => format!("{error}; SysInfo cleanup failed: {cleanup_reason}"),
        };
        Some(
            match write_photo_sysinfo_recovery_note(&stage, &target, result.is_ok(), &failure) {
                Ok(()) => format!("recovery note: {}", path.display()),
                Err(error) => format!("could not write recovery note {}: {error}", path.display()),
            },
        )
    } else {
        None
    };
    match (result, cleanup_error) {
        (Ok(()), None) => Ok(None),
        (Ok(()), Some(error)) => Ok(Some(photo_err(format!(
            "SysInfo committed but cleanup failed: {error}{}",
            note.map(|note| format!("; {note}")).unwrap_or_default()
        )))),
        (Err(error), None) => Err(error),
        (Err(error), Some(cleanup)) => Err(photo_err(format!(
            "{error}; SysInfo cleanup failed: {cleanup}{}",
            note.map(|note| format!("; {note}")).unwrap_or_default()
        ))),
    }
}

fn photo_stage_is_directory(stage: &std::path::Path) -> bool {
    std::fs::symlink_metadata(stage).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn write_photo_sysinfo_recovery_note(
    stage: &std::path::Path,
    target: &std::path::Path,
    committed: bool,
    failure: &str,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = PhotoRecoveryNoteWriter::create(stage)?;
    writeln!(
        file,
        "SysInfo recovery note; verify files before restoring them. A missing end marker means this note may be incomplete."
    )?;
    writeln!(
        file,
        "SysInfo commit: {}",
        if committed {
            "confirmed"
        } else {
            "not confirmed"
        }
    )?;
    writeln!(file, "Failure: {failure:?}")?;
    writeln!(file, "SysInfo target: {target:?}")?;
    write_photo_recovery_artifact(&mut file, "SysInfo target", target)?;
    write_photo_recovery_artifact(&mut file, "Staged SysInfo", &stage.join("new"))?;
    write_photo_recovery_artifact(&mut file, "Previous SysInfo", &stage.join("previous"))?;
    file.finish()
}

fn cleanup_photo_sysinfo_stage(
    stage: &std::path::Path,
    backup: &std::path::Path,
    staged: &std::path::Path,
) -> Option<std::io::Error> {
    let mut errors = PhotoCleanupErrors::default();
    for path in [backup, staged] {
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                errors.push(format!(
                    "could not remove staged SysInfo file {}: {error}",
                    path.display()
                ));
            }
        }
    }
    if let Err(error) = std::fs::remove_dir(stage) {
        if error.kind() != std::io::ErrorKind::NotFound {
            errors.push(format!(
                "could not remove SysInfo staging directory {}: {error}",
                stage.display()
            ));
        }
    }
    errors.finish()
}

// Preserve records from the existing database while adding known device formats.
// A pending image requires a usable, unambiguous layout; metadata-only writes
// can still preserve their records when device metadata is incomplete.
fn merge_photo_formats(
    formats: &[crate::sysinfo::ArtworkFormat],
    file_formats: &mut Vec<(i32, u32)>,
    strict: bool,
) -> crate::Result<()> {
    let mut ids = std::collections::HashSet::new();
    let mut extras = file_formats.clone();
    let mut device_records = Vec::new();
    for format in formats {
        if !ids.insert(format.format_id) && strict {
            return Err(photo_err("duplicate photo thumbnail format"));
        }
        let size = u32::try_from(format.width)
            .ok()
            .and_then(|w| {
                u32::try_from(format.height)
                    .ok()
                    .and_then(|h| w.checked_mul(h))
            })
            .and_then(|area| area.checked_mul(2))
            .filter(|size| !strict || *size > 0);
        let Some(size) = size else {
            if strict {
                return Err(photo_err("invalid photo thumbnail dimensions"));
            }
            continue;
        };
        if strict
            && file_formats
                .iter()
                .any(|(id, recorded_size)| *id == format.format_id && *recorded_size != size)
        {
            return Err(photo_err(
                "photo thumbnail format size conflicts with PhotoDB",
            ));
        }
        let record = (format.format_id, size);
        // Match one occurrence at a time. Remaining entries are preserved
        // after the device records, in their original relative order.
        if let Some(position) = extras.iter().position(|entry| *entry == record) {
            extras.remove(position);
        }
        device_records.push(record);
    }
    device_records.extend(extras);
    *file_formats = device_records;
    Ok(())
}

fn prepare_photo_thumbnails(
    formats: &[crate::sysinfo::ArtworkFormat],
    thumbs_dir: &std::path::Path,
    photos: &[Arc<Artwork>],
    thumbnail_limit: u64,
) -> crate::Result<(
    Vec<Option<crate::artwork::Thumb>>,
    Vec<crate::artworkdb::GeneratedIthmb>,
)> {
    if formats.is_empty() {
        return Err(photo_err("device has no photo thumbnail formats"));
    }
    let processor = crate::image::GdkThumbnailProcessor::from_environment()?;
    let mut reserved = std::collections::HashSet::new();
    for entry in std::fs::read_dir(thumbs_dir)? {
        if let Some(name) = entry?.file_name().to_str() {
            reserved.insert(name.to_ascii_lowercase());
        }
    }
    let mut items: Vec<Vec<crate::artwork::IpodThumbItem>> = vec![Vec::new(); photos.len()];
    let mut files = Vec::new();
    for format in formats {
        let mut index = 1u32;
        let mut make_builder = |index: &mut u32| -> crate::Result<crate::image::IthmbBuilder> {
            loop {
                let builder = crate::image::IthmbBuilder::new(
                    format.clone(),
                    *index,
                    crate::image::IthmbKind::Photo,
                )?;
                let name = builder
                    .filename()
                    .strip_prefix(":Thumbs:")
                    .ok_or_else(|| photo_err("invalid generated photo filename"))?;
                if reserved.insert(name.to_ascii_lowercase()) {
                    return Ok(builder);
                }
                *index = index
                    .checked_add(1)
                    .ok_or_else(|| photo_err("photo thumbnail index overflow"))?;
            }
        };
        let mut builder = make_builder(&mut index)?;
        for (photo_index, photo) in photos.iter().enumerate() {
            let Some(thumb) = photo.thumbnail.as_ref().filter(|thumb| thumb.is_pending()) else {
                continue;
            };
            if builder.as_bytes().len() as u64 >= thumbnail_limit {
                index = index
                    .checked_add(1)
                    .ok_or_else(|| photo_err("photo thumbnail index overflow"))?;
                let next = make_builder(&mut index)?;
                let finished = std::mem::replace(&mut builder, next);
                files.push(crate::artworkdb::GeneratedIthmb {
                    filename: finished.filename().to_owned(),
                    bytes: finished.into_bytes(),
                });
            }
            items[photo_index].push(builder.push_thumb(&processor, thumb)?);
        }
        if !builder.as_bytes().is_empty() {
            files.push(crate::artworkdb::GeneratedIthmb {
                filename: builder.filename().to_owned(),
                bytes: builder.into_bytes(),
            });
        }
    }
    let generated = photos
        .iter()
        .zip(items)
        .map(|(photo, items)| match photo.thumbnail.as_ref() {
            Some(thumb) if thumb.is_pending() => {
                Some(crate::artwork::Thumb::Ipod { items, rotation: 0 })
            }
            _ => None,
        })
        .collect();
    Ok((generated, files))
}

fn photo_thumb_name(filename: &str) -> Option<&str> {
    let mut parts = filename.split(':');
    if parts.next()? != "" || !parts.next()?.eq_ignore_ascii_case("Thumbs") {
        return None;
    }
    let name = parts.next()?;
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\'])
        || parts.next().is_some()
    {
        return None;
    }
    Some(name)
}

fn install_photo_database(
    directory: &std::path::Path,
    thumbs_dir: Option<&std::path::Path>,
    files: &[crate::artworkdb::GeneratedIthmb],
    compacted: &[PhotoCompaction],
    appended: &[PhotoAppend],
    formats: &[crate::sysinfo::ArtworkFormat],
    new_db: &PhotoDb,
    bytes: &[u8],
) -> crate::Result<Option<crate::Error>> {
    install_photo_database_with_stage_cleanup(
        directory,
        thumbs_dir,
        files,
        compacted,
        appended,
        formats,
        new_db,
        bytes,
        cleanup_photo_stage,
    )
}

type PhotoStageCleanup = fn(
    &std::path::Path,
    &std::path::Path,
    &std::path::Path,
    &[PathBuf],
    &[PathBuf],
) -> Option<std::io::Error>;

fn install_photo_database_with_stage_cleanup(
    directory: &std::path::Path,
    thumbs_dir: Option<&std::path::Path>,
    files: &[crate::artworkdb::GeneratedIthmb],
    compacted: &[PhotoCompaction],
    appended: &[PhotoAppend],
    formats: &[crate::sysinfo::ArtworkFormat],
    new_db: &PhotoDb,
    bytes: &[u8],
    stage_cleanup: PhotoStageCleanup,
) -> crate::Result<Option<crate::Error>> {
    install_photo_database_with_operations(
        directory,
        thumbs_dir,
        files,
        compacted,
        appended,
        formats,
        new_db,
        bytes,
        stage_cleanup,
        |from, to| std::fs::rename(from, to),
    )
}

type PhotoRename = fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>;

fn install_photo_database_with_operations(
    directory: &std::path::Path,
    thumbs_dir: Option<&std::path::Path>,
    files: &[crate::artworkdb::GeneratedIthmb],
    compacted: &[PhotoCompaction],
    appended: &[PhotoAppend],
    formats: &[crate::sysinfo::ArtworkFormat],
    new_db: &PhotoDb,
    bytes: &[u8],
    stage_cleanup: PhotoStageCleanup,
    rename: PhotoRename,
) -> crate::Result<Option<crate::Error>> {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    reject_pending_photo_write_stages(directory, ".rpodlib-photo-")?;
    let mut names = std::collections::HashSet::new();
    for filename in files
        .iter()
        .map(|file| &file.filename)
        .chain(compacted.iter().map(|file| &file.filename))
    {
        let name = filename
            .strip_prefix(":Thumbs:")
            .ok_or_else(|| photo_err("invalid generated photo filename"))?;
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains(['/', '\\', ':'])
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err(photo_err("invalid generated photo filename"));
        }
        let directory = thumbs_dir.ok_or_else(|| photo_err("photo thumbnail directory missing"))?;
        if crate::paths::get_path(directory, name).is_some() {
            return Err(photo_err("generated photo thumbnail already exists"));
        }
    }
    let existing = find_photo_database(directory)?;
    let mut previous_db = None;
    let previous = match existing.as_ref() {
        Some(path) => {
            if !std::fs::symlink_metadata(path)?.file_type().is_file() {
                return Err(photo_err("Photo Database must be a regular file"));
            }
            let bytes = std::fs::read(path)?;
            let parsed = crate::artworkdb::parse_photo_db(&bytes)?;
            if crate::artworkdb::serialize_photo_db(&parsed)? != bytes {
                return Err(photo_err(
                    "existing Photo Database cannot be preserved losslessly",
                ));
            }
            previous_db = Some(parsed);
            Some(bytes)
        }
        None => None,
    };
    if let Some(directory) = thumbs_dir {
        let photos = new_db
            .photos
            .iter()
            .chain(previous_db.iter().flat_map(|db| db.photos.iter()));
        let mut relevant = relevant_photo_thumbnail_names(photos, formats);
        relevant.extend(names.iter().cloned());
        for source in compacted
            .iter()
            .map(|plan| &plan.source)
            .chain(appended.iter().map(|plan| &plan.source))
        {
            if let Some(name) = source.file_name().and_then(|name| name.to_str()) {
                relevant.insert(name.to_ascii_lowercase());
            }
        }
        validate_photo_thumbnail_names(directory, &relevant)?;
    }
    let mut retired = std::collections::BTreeSet::new();
    if let Some(thumbs) = thumbs_dir {
        let live_names: std::collections::HashSet<_> = new_db
            .photos
            .iter()
            .filter_map(|photo| photo.thumbnail.as_ref())
            .flat_map(|thumb| thumb.ipod_items())
            .filter_map(|item| photo_thumb_name(&item.filename))
            .map(str::to_ascii_lowercase)
            .collect();
        let compact_sources: std::collections::HashSet<_> =
            compacted.iter().map(|plan| plan.source.clone()).collect();
        for item in previous_db
            .iter()
            .flat_map(|db| db.photos.iter())
            .filter_map(|photo| photo.thumbnail.as_ref())
            .flat_map(|thumb| thumb.ipod_items())
        {
            let Some(name) = photo_thumb_name(&item.filename) else {
                continue;
            };
            if live_names.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            if let Some(path) = crate::paths::get_path(thumbs, name) {
                if !compact_sources.contains(&path)
                    && std::fs::symlink_metadata(&path)?.file_type().is_file()
                {
                    retired.insert(path);
                }
            }
        }
        for format in formats {
            for index in 0..50 {
                let name = format!("F{}_{index}.ithmb", format.format_id);
                if live_names.contains(&name.to_ascii_lowercase()) {
                    continue;
                }
                if let Some(path) = crate::paths::get_path(thumbs, &name) {
                    if !compact_sources.contains(&path)
                        && std::fs::symlink_metadata(&path)?.file_type().is_file()
                    {
                        retired.insert(path);
                    }
                }
            }
        }
    }
    let target = existing.unwrap_or_else(|| directory.join("Photo Database"));
    let stage = loop {
        let path = directory.join(format!(
            ".rpodlib-photo-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => break path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
    let staged = stage.join("new");
    let backup = stage.join("previous");
    let mut created = Vec::new();
    let mut snapshots = Vec::new();
    let mut sources = Vec::new();
    let mut append_snapshots = Vec::new();
    let mut appended_count = 0usize;
    let mut retain_created = false;
    let result: crate::Result<()> = (|| {
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        output.write_all(bytes)?;
        output.sync_all()?;
        drop(output);
        for file in files {
            let name = file.filename.strip_prefix(":Thumbs:").unwrap();
            let path = thumbs_dir.unwrap().join(name);
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            created.push(path);
            output.write_all(&file.bytes)?;
            output.sync_all()?;
        }
        for (index, plan) in compacted.iter().enumerate() {
            if !std::fs::symlink_metadata(&plan.source)?
                .file_type()
                .is_file()
            {
                return Err(photo_err("photo thumbnail must be a regular file"));
            }
            let snapshot_path = stage.join(format!("thumb-{index}"));
            let mut input = std::fs::File::open(&plan.source)?;
            let mut snapshot = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&snapshot_path)?;
            snapshots.push(snapshot_path);
            sources.push(plan.source.clone());
            std::io::copy(&mut input, &mut snapshot)?;
            snapshot.sync_all()?;
            let path = thumbs_dir
                .unwrap()
                .join(plan.filename.strip_prefix(":Thumbs:").unwrap());
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            created.push(path);
            for &offset in &plan.slots {
                snapshot.seek(SeekFrom::Start(offset))?;
                if std::io::copy(&mut (&mut snapshot).take(plan.size), &mut output)? != plan.size {
                    return Err(photo_err("photo thumbnail changed during compaction"));
                }
            }
            for bytes in &plan.tail {
                output.write_all(bytes)?;
            }
            output.sync_all()?;
        }
        for (index, source) in retired.iter().enumerate() {
            if !std::fs::symlink_metadata(source)?.file_type().is_file() {
                return Err(photo_err("photo thumbnail must be a regular file"));
            }
            let path = stage.join(format!("retired-{index}"));
            let mut input = std::fs::File::open(source)?;
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            snapshots.push(path);
            sources.push(source.clone());
            std::io::copy(&mut input, &mut output)?;
            output.sync_all()?;
        }
        for (source, snapshot) in sources.iter().zip(&snapshots) {
            if !photo_files_equal(source, snapshot)? {
                return Err(photo_err("photo thumbnail changed during staging"));
            }
        }
        for (index, plan) in appended.iter().enumerate() {
            if !std::fs::symlink_metadata(&plan.source)?
                .file_type()
                .is_file()
            {
                return Err(photo_err("photo thumbnail must be a regular file"));
            }
            let path = stage.join(format!("append-{index}"));
            let mut input = std::fs::File::open(&plan.source)?;
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            append_snapshots.push(path.clone());
            if std::io::copy(&mut input, &mut output)? != plan.original_len {
                return Err(photo_err("photo thumbnail changed during staging"));
            }
            output.sync_all()?;
            drop(output);
            if !photo_files_equal(&plan.source, &path)? {
                return Err(photo_err("photo thumbnail changed during staging"));
            }
        }
        for (plan, snapshot) in appended.iter().zip(&append_snapshots) {
            if !photo_files_equal(&plan.source, snapshot)? {
                return Err(photo_err("photo thumbnail changed before append"));
            }
            let mut output = std::fs::OpenOptions::new()
                .append(true)
                .open(&plan.source)?;
            appended_count += 1;
            output.write_all(&plan.bytes)?;
            output.sync_all()?;
        }
        match previous.as_ref() {
            Some(expected) => {
                if !std::fs::symlink_metadata(&target)?.file_type().is_file()
                    || std::fs::read(&target)? != *expected
                {
                    return Err(photo_err("Photo Database changed during staging"));
                }
                rename(&target, &backup)?;
                if let Err(error) = rename(&staged, &target) {
                    return match rename(&backup, &target) {
                        Ok(()) => Err(error.into()),
                        Err(restore) => {
                            retain_created = true;
                            Err(photo_err(format!("installation failed: {error}; rollback failed: {restore}; recovery files retained in {}", stage.display())))
                        }
                    };
                }
            }
            None => {
                let mut target_file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)?;
                if let Err(error) = target_file
                    .write_all(bytes)
                    .and_then(|_| target_file.sync_all())
                {
                    drop(target_file);
                    return match std::fs::remove_file(&target) {
                        Ok(()) => Err(error.into()),
                        Err(cleanup) => {
                            retain_created = true;
                            Err(photo_err(format!("Photo Database write failed: {error}; partial database could not be removed: {cleanup}; generated thumbnails and recovery files retained in {}", stage.display())))
                        }
                    };
                }
            }
        }
        Ok(())
    })();
    let mut cleanup_errors = PhotoCleanupErrors::default();
    let mut generated_cleanup = vec![PhotoGeneratedCleanup::NotAttempted; created.len()];
    let mut rollback_outcomes = vec![PhotoAppendRollback::NotAttempted; appended.len()];
    let mut stage_cleanup_error = None;
    let mut retain_stage = false;
    if result.is_err() && !backup.exists() && !retain_created {
        retain_stage = rollback_photo_appends(
            appended,
            &append_snapshots,
            appended_count,
            &stage,
            &mut cleanup_errors,
            &mut rollback_outcomes,
        );
        for (index, path) in created.iter().enumerate() {
            let cleanup = (|| -> std::io::Result<()> {
                match std::fs::symlink_metadata(path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(error) => return Err(error),
                    Ok(metadata) if !metadata.file_type().is_file() => {
                        return Err(std::io::Error::other(
                            "generated path is no longer a regular file",
                        ));
                    }
                    Ok(_) => {}
                }
                if !photo_created_matches(path, index, files, compacted, &snapshots)? {
                    return Err(std::io::Error::other(
                        "generated thumbnail changed; file retained",
                    ));
                }
                match std::fs::remove_file(path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    result => result,
                }
            })();
            match cleanup {
                Ok(()) => generated_cleanup[index] = PhotoGeneratedCleanup::Removed,
                Err(error) => {
                    retain_stage = true;
                    generated_cleanup[index] = PhotoGeneratedCleanup::Failed(error.to_string());
                    cleanup_errors.push(format!(
                        "could not remove generated thumbnail {}: {error}",
                        path.display()
                    ));
                }
            }
        }
    }
    let mut source_cleanup = vec![PhotoSourceCleanup::NotAttempted; sources.len()];
    let recovery_note_attempted = result.is_err() && (retain_stage || retain_created);
    let mut recovery_manifest_error = if recovery_note_attempted {
        write_photo_recovery_manifest(
            &stage,
            &target,
            &created,
            &generated_cleanup,
            &sources,
            &snapshots,
            &source_cleanup,
            appended,
            &append_snapshots,
            appended_count,
            &rollback_outcomes,
            false,
            &result.as_ref().unwrap_err().to_string(),
        )
        .err()
        .map(|error| {
            std::io::Error::other(format!(
                "could not write recovery note {}: {error}",
                stage.join("recovery.txt").display()
            ))
        })
    } else {
        None
    };
    // Bound the diagnostic size when many thumbnail files fail, while keeping
    // room to report a separate staging cleanup failure below.
    let mut post_commit_errors = Vec::new();
    let mut omitted_cleanup_errors = 0usize;
    if result.is_ok() {
        for (index, (source, snapshot)) in sources.iter().zip(&snapshots).enumerate() {
            let cleanup = (|| -> crate::Result<()> {
                if !photo_files_equal(source, snapshot)? {
                    return Err(photo_err(format!(
                        "compacted thumbnail changed before cleanup: {}",
                        source.display()
                    )));
                }
                std::fs::remove_file(source)?;
                Ok(())
            })();
            match cleanup {
                Ok(()) => source_cleanup[index] = PhotoSourceCleanup::Removed,
                Err(error) => {
                    source_cleanup[index] = PhotoSourceCleanup::Failed(error.to_string());
                    if post_commit_errors.len() < 8 {
                        post_commit_errors.push(format!(
                            "thumbnail cleanup failed for {}: {error}",
                            source.display()
                        ));
                    } else {
                        omitted_cleanup_errors += 1;
                    }
                }
            }
        }
    }
    let mut stage_cleanup_reason = None;
    // Keep a backup and generated thumbnails for manual recovery if rollback failed.
    if (!backup.exists() || result.is_ok()) && !retain_stage && !retain_created {
        if let Some(error) = stage_cleanup(&stage, &backup, &staged, &snapshots, &append_snapshots)
        {
            stage_cleanup_reason = Some(error.to_string());
            if result.is_ok() {
                post_commit_errors.push(error.to_string());
            } else {
                stage_cleanup_error = Some(error);
            }
        }
    }
    let mut recovery_note = (recovery_note_attempted && recovery_manifest_error.is_none())
        .then(|| stage.join("recovery.txt"));
    if stage_cleanup_reason.is_some() && photo_stage_is_directory(&stage) {
        let path = stage.join("recovery.txt");
        let cleanup_reason = stage_cleanup_reason.as_ref().unwrap();
        let failure = match result.as_ref() {
            Ok(()) => format!("staging cleanup failed: {cleanup_reason}"),
            Err(error) => format!("{error}; staging cleanup failed: {cleanup_reason}"),
        };
        match write_photo_recovery_manifest(
            &stage,
            &target,
            &created,
            &generated_cleanup,
            &sources,
            &snapshots,
            &source_cleanup,
            appended,
            &append_snapshots,
            appended_count,
            &rollback_outcomes,
            result.is_ok(),
            &failure,
        ) {
            Ok(()) if result.is_ok() => {
                post_commit_errors.push(format!("recovery note: {}", path.display()))
            }
            Ok(()) => recovery_note = Some(path),
            Err(error) => {
                let message = format!("could not write recovery note {}: {error}", path.display());
                if result.is_ok() {
                    post_commit_errors.push(message);
                } else {
                    recovery_manifest_error = Some(std::io::Error::other(message));
                }
            }
        }
    }
    let cleanup_error = combine_photo_cleanup_errors(cleanup_errors.finish(), stage_cleanup_error);
    let cleanup_error = combine_photo_cleanup_errors(cleanup_error, recovery_manifest_error);
    match (result, cleanup_error, recovery_note) {
        (Err(error), None, None) => Err(error),
        (Err(error), cleanup, note) => {
            let mut message = error.to_string();
            if let Some(cleanup) = cleanup {
                message.push_str(&format!("; cleanup failed: {cleanup}"));
            }
            if let Some(note) = note {
                message.push_str(&format!("; recovery note: {}", note.display()));
            }
            Err(photo_err(message))
        }
        (Ok(()), _, _) => {
            if omitted_cleanup_errors != 0 {
                post_commit_errors.push(format!(
                    "{omitted_cleanup_errors} additional thumbnail cleanup failures"
                ));
            }
            Ok((!post_commit_errors.is_empty()).then(|| photo_err(post_commit_errors.join("; "))))
        }
    }
}

// Check the complete or partially written output against its planned bytes.
// Compacted files are compared by streaming the retained source snapshot.
fn photo_created_matches(
    path: &std::path::Path,
    index: usize,
    files: &[crate::artworkdb::GeneratedIthmb],
    compacted: &[PhotoCompaction],
    snapshots: &[PathBuf],
) -> std::io::Result<bool> {
    use std::io::{Read, Seek, SeekFrom};
    let mut actual = std::fs::File::open(path)?;
    let mut remaining = actual.metadata()?.len();
    let mut buffer = [0u8; 16384];
    if let Some(file) = files.get(index) {
        if remaining > file.bytes.len() as u64 {
            return Ok(false);
        }
        let mut offset = 0usize;
        while remaining != 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            actual.read_exact(&mut buffer[..count])?;
            if buffer[..count] != file.bytes[offset..offset + count] {
                return Ok(false);
            }
            offset += count;
            remaining -= count as u64;
        }
        return Ok(true);
    }
    let compact_index = index - files.len();
    let plan = compacted
        .get(compact_index)
        .ok_or_else(|| std::io::Error::other("missing compaction plan"))?;
    let snapshot = snapshots
        .get(compact_index)
        .ok_or_else(|| std::io::Error::other("missing compaction snapshot"))?;
    let mut source = std::fs::File::open(snapshot)?;
    let mut expected = [0u8; 16384];
    for &offset in &plan.slots {
        if remaining == 0 {
            return Ok(true);
        }
        source.seek(SeekFrom::Start(offset))?;
        let mut slot_remaining = remaining.min(plan.size);
        while slot_remaining != 0 {
            let count = slot_remaining.min(buffer.len() as u64) as usize;
            actual.read_exact(&mut buffer[..count])?;
            source.read_exact(&mut expected[..count])?;
            if buffer[..count] != expected[..count] {
                return Ok(false);
            }
            slot_remaining -= count as u64;
            remaining -= count as u64;
        }
    }
    for bytes in &plan.tail {
        let mut offset = 0usize;
        while remaining != 0 && offset < bytes.len() {
            let count = remaining
                .min(buffer.len() as u64)
                .min((bytes.len() - offset) as u64) as usize;
            actual.read_exact(&mut buffer[..count])?;
            if buffer[..count] != bytes[offset..offset + count] {
                return Ok(false);
            }
            offset += count;
            remaining -= count as u64;
        }
    }
    Ok(remaining == 0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PhotoGeneratedCleanup {
    NotAttempted,
    Removed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PhotoSourceCleanup {
    NotAttempted,
    Removed,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PhotoAppendRollback {
    NotAttempted,
    Restored,
    Failed(String),
}

// A retained stage is for manual recovery; record which files its numbered
// snapshots came from. Paths are debug-escaped so control characters cannot
// disguise individual entries. Snapshots can be incomplete after I/O errors.
fn write_photo_recovery_manifest(
    stage: &std::path::Path,
    target: &std::path::Path,
    created: &[PathBuf],
    generated_cleanup: &[PhotoGeneratedCleanup],
    sources: &[PathBuf],
    snapshots: &[PathBuf],
    source_cleanup: &[PhotoSourceCleanup],
    appended: &[PhotoAppend],
    append_snapshots: &[PathBuf],
    appended_count: usize,
    rollback_outcomes: &[PhotoAppendRollback],
    committed: bool,
    failure: &str,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = PhotoRecoveryNoteWriter::create(stage)?;
    writeln!(
        file,
        "PhotoDB recovery note; verify files before restoring them. A missing end marker means this note may be incomplete."
    )?;
    writeln!(
        file,
        "PhotoDB commit: {}",
        if committed {
            "confirmed"
        } else {
            "not confirmed"
        }
    )?;
    writeln!(file, "Failure: {failure:?}")?;
    writeln!(file, "Database target: {target:?}")?;
    writeln!(
        file,
        "Staged database: new; previous database, if present: previous"
    )?;
    write_photo_recovery_artifact(&mut file, "Database target", target)?;
    write_photo_recovery_artifact(&mut file, "Staged database", &stage.join("new"))?;
    write_photo_recovery_artifact(&mut file, "Previous database", &stage.join("previous"))?;
    for (index, (source, snapshot)) in sources.iter().zip(snapshots).enumerate() {
        if file.truncated {
            break;
        }
        writeln!(
            file,
            "Thumbnail snapshot {:?}: {source:?}",
            snapshot.file_name().unwrap_or_default()
        )?;
        if file.truncated {
            break;
        }
        let cleanup = match source_cleanup.get(index) {
            Some(PhotoSourceCleanup::Removed) => "removed".to_owned(),
            Some(PhotoSourceCleanup::Failed(reason)) => format!("failed; reason: {reason:?}"),
            _ => "not attempted".to_owned(),
        };
        writeln!(file, "Thumbnail source cleanup: {cleanup}")?;
        if file.truncated {
            break;
        }
        write_photo_recovery_artifact(&mut file, "Thumbnail snapshot", snapshot)?;
        if file.truncated {
            break;
        }
        write_photo_recovery_artifact(&mut file, "Thumbnail source", source)?;
    }
    for (index, (plan, snapshot)) in appended.iter().zip(append_snapshots).enumerate() {
        if file.truncated {
            break;
        }
        let rollback = match rollback_outcomes.get(index) {
            Some(PhotoAppendRollback::Restored) => "restored".to_owned(),
            Some(PhotoAppendRollback::Failed(reason)) => {
                format!("failed or uncertain; reason: {reason:?}")
            }
            _ => "not attempted".to_owned(),
        };
        writeln!(
            file,
            "Append snapshot {:?}: {:?}; original length: {}; planned append length: {}; append attempted: {}; rollback: {}",
            snapshot.file_name().unwrap_or_default(), plan.source, plan.original_len, plan.bytes.len(),
            if index < appended_count { "yes" } else { "no" }, rollback,
        )?;
        if file.truncated {
            break;
        }
        write_photo_recovery_artifact(&mut file, "Append snapshot", snapshot)?;
    }
    for (index, path) in created.iter().enumerate() {
        if file.truncated {
            break;
        }
        let cleanup = match generated_cleanup.get(index) {
            Some(PhotoGeneratedCleanup::Removed) => "removed or already absent".to_owned(),
            Some(PhotoGeneratedCleanup::Failed(reason)) => {
                format!("failed or uncertain; reason: {reason:?}")
            }
            _ => "not attempted".to_owned(),
        };
        writeln!(file, "Generated thumbnail {path:?}; cleanup: {cleanup}")?;
    }
    file.finish()
}

// These observations are advisory: files can change after the note is made.
// Do not follow symlinks, and record metadata errors instead of aborting the note.
fn write_photo_recovery_artifact(
    output: &mut impl std::io::Write,
    label: &str,
    path: &std::path::Path,
) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {
            writeln!(
                output,
                "{label} state: regular file, {} bytes",
                metadata.len()
            )
        }
        Ok(metadata) if metadata.file_type().is_symlink() => {
            writeln!(output, "{label} state: symlink")
        }
        Ok(metadata) if metadata.file_type().is_dir() => {
            writeln!(output, "{label} state: directory")
        }
        Ok(_) => writeln!(output, "{label} state: other file type"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            writeln!(output, "{label} state: missing")
        }
        Err(error) => writeln!(output, "{label} state: unavailable; reason: {error:?}"),
    }
}

// Preserve a separate staging failure even when the file error limit is reached.
fn combine_photo_cleanup_errors(
    files: Option<std::io::Error>,
    stage: Option<std::io::Error>,
) -> Option<std::io::Error> {
    match (files, stage) {
        (Some(files), Some(stage)) => Some(std::io::Error::other(format!("{files}; {stage}"))),
        (Some(error), None) | (None, Some(error)) => Some(error),
        (None, None) => None,
    }
}

// Keep diagnostics bounded even when many files cannot be cleaned up.
#[derive(Default)]
struct PhotoCleanupErrors {
    messages: Vec<String>,
    omitted: usize,
}

impl PhotoCleanupErrors {
    fn push(&mut self, message: String) {
        if self.messages.len() < 8 {
            self.messages.push(message);
        } else {
            self.omitted += 1;
        }
    }

    fn finish(mut self) -> Option<std::io::Error> {
        if self.omitted != 0 {
            self.messages
                .push(format!("{} additional cleanup failures", self.omitted));
        }
        (!self.messages.is_empty()).then(|| std::io::Error::other(self.messages.join("; ")))
    }
}

// Restore every append we can, keeping snapshots if any restoration fails.
fn rollback_photo_appends(
    appended: &[PhotoAppend],
    snapshots: &[PathBuf],
    count: usize,
    stage: &std::path::Path,
    errors: &mut PhotoCleanupErrors,
    outcomes: &mut [PhotoAppendRollback],
) -> bool {
    let mut retain_stage = false;
    for index in (0..count).rev() {
        let plan = &appended[index];
        let rollback = (|| -> crate::Result<()> {
            if !photo_append_matches(&plan.source, &snapshots[index], &plan.bytes)? {
                return Err(photo_err("appended thumbnail changed"));
            }
            let file = std::fs::OpenOptions::new().write(true).open(&plan.source)?;
            file.set_len(plan.original_len)?;
            file.sync_all()?;
            Ok(())
        })();
        outcomes[index] = match &rollback {
            Ok(()) => PhotoAppendRollback::Restored,
            Err(error) => PhotoAppendRollback::Failed(error.to_string()),
        };
        if let Err(error) = rollback {
            retain_stage = true;
            errors.push(format!(
                "could not roll back thumbnail {}: {error}; snapshot retained in {}",
                plan.source.display(),
                stage.display()
            ));
        }
    }
    retain_stage
}

// Attempt every stage cleanup; missing files are expected when installation
// did not reach every step.
fn cleanup_photo_stage(
    stage: &std::path::Path,
    backup: &std::path::Path,
    staged: &std::path::Path,
    snapshots: &[PathBuf],
    append_snapshots: &[PathBuf],
) -> Option<std::io::Error> {
    let mut errors = PhotoCleanupErrors::default();
    for path in std::iter::once(backup)
        .chain(std::iter::once(staged))
        .chain(snapshots.iter().map(PathBuf::as_path))
        .chain(append_snapshots.iter().map(PathBuf::as_path))
    {
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                errors.push(format!(
                    "could not remove staged photo file {}: {error}",
                    path.display()
                ));
            }
        }
    }
    let stage_error = match std::fs::remove_dir(stage) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Some(std::io::Error::other(format!(
                "could not remove photo staging directory {}: {error}",
                stage.display()
            )))
        }
        _ => None,
    };
    combine_photo_cleanup_errors(errors.finish(), stage_error)
}

fn photo_append_matches(
    path: &std::path::Path,
    snapshot: &std::path::Path,
    suffix: &[u8],
) -> crate::Result<bool> {
    use std::io::Read;
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Ok(false);
    }
    let mut current = std::fs::File::open(path)?;
    let mut original = std::fs::File::open(snapshot)?;
    let original_len = original.metadata()?.len();
    let current_len = current.metadata()?.len();
    if current_len < original_len || current_len - original_len > suffix.len() as u64 {
        return Ok(false);
    }
    let mut left = [0u8; 16384];
    let mut right = [0u8; 16384];
    let mut remaining = original_len;
    while remaining > 0 {
        let count = remaining.min(left.len() as u64) as usize;
        current.read_exact(&mut left[..count])?;
        original.read_exact(&mut right[..count])?;
        if left[..count] != right[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    let mut offset = 0usize;
    let tail_len = (current_len - original_len) as usize;
    while offset < tail_len {
        let count = (tail_len - offset).min(left.len());
        current.read_exact(&mut left[..count])?;
        if left[..count] != suffix[offset..offset + count] {
            return Ok(false);
        }
        offset += count;
    }
    Ok(true)
}

fn photo_files_equal(left: &std::path::Path, right: &std::path::Path) -> crate::Result<bool> {
    use std::io::Read;
    if !std::fs::symlink_metadata(left)?.file_type().is_file() {
        return Ok(false);
    }
    let mut left = std::fs::File::open(left)?;
    let mut right = std::fs::File::open(right)?;
    let len = left.metadata()?.len();
    if len != right.metadata()?.len() {
        return Ok(false);
    }
    let mut a = [0u8; 16384];
    let mut b = [0u8; 16384];
    let mut remaining = len;
    while remaining > 0 {
        let count = remaining.min(a.len() as u64) as usize;
        left.read_exact(&mut a[..count])?;
        right.read_exact(&mut b[..count])?;
        if a[..count] != b[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

impl PhotoAlbum {
    /// Creates an empty album with `album_type = 2` (normal album).
    ///
    /// Mirrors `itdb_photodb_photoalbum_new()`.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            big_endian_name_tag: BigEndianStringTag::LegacyUtf8,
            little_endian_name_tag: PhotoDbStringTag::Utf8,
            name_tail: PhotoDbStringTail::default(),
            mhba_header_padding: PhotoAlbumHeaderPadding::default(),
            mhba_tail: Vec::new(),
            members: Vec::new(),
            mhia_headers: PhotoAlbumMemberHeaders::default(),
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

    pub(crate) fn set_member_headers(&mut self, headers: Vec<Option<MhiaHeader>>) {
        self.mhia_headers.entries = if headers.iter().any(Option::is_some) {
            self.members
                .iter()
                .map(Arc::downgrade)
                .zip(headers)
                .collect()
        } else {
            Vec::new()
        };
    }

    pub(crate) fn members_with_headers(
        &self,
    ) -> impl Iterator<Item = (&Arc<Artwork>, Option<&MhiaHeader>)> {
        // Public member lists can also be edited directly. Restore association
        // by identity and consume duplicate entries in their original order.
        let mut saved: HashMap<_, VecDeque<_>> = HashMap::new();
        for (photo, header) in &self.mhia_headers.entries {
            saved
                .entry(photo.as_ptr())
                .or_default()
                .push_back(header.as_ref());
        }
        self.members.iter().map(move |member| {
            let header = saved
                .get_mut(&Arc::as_ptr(member))
                .and_then(VecDeque::pop_front)
                .flatten();
            (member, header)
        })
    }

    fn synchronize_member_headers(&mut self) {
        let saved = &self.mhia_headers.entries;
        if saved.is_empty()
            || (saved.len() == self.members.len()
                && saved
                    .iter()
                    .zip(&self.members)
                    .all(|((photo, _), member)| photo.as_ptr() == Arc::as_ptr(member)))
        {
            return;
        }
        let headers = self
            .members_with_headers()
            .map(|(_, header)| header.cloned())
            .collect();
        self.set_member_headers(headers);
    }

    pub(crate) fn refresh_member_refs(
        &mut self,
        mut replace: impl FnMut(&Arc<Artwork>) -> Option<Arc<Artwork>>,
    ) {
        self.synchronize_member_headers();
        for (index, member) in self.members.iter_mut().enumerate() {
            if let Some(current) = replace(member) {
                if let Some((saved, _)) = self.mhia_headers.entries.get_mut(index) {
                    *saved = Arc::downgrade(&current);
                }
                *member = current;
            }
        }
    }

    fn insert_member(&mut self, index: usize, photo: Arc<Artwork>) {
        self.synchronize_member_headers();
        if !self.mhia_headers.entries.is_empty() {
            self.mhia_headers
                .entries
                .insert(index, (Arc::downgrade(&photo), None));
        }
        self.members.insert(index, photo);
    }

    pub(crate) fn remove_member(&mut self, index: usize) {
        self.synchronize_member_headers();
        if !self.mhia_headers.entries.is_empty() {
            self.mhia_headers.entries.remove(index);
        }
        self.members.remove(index);
    }

    pub(crate) fn retain_members(&mut self, mut keep: impl FnMut(&Arc<Artwork>) -> bool) {
        self.synchronize_member_headers();
        let mut saved = std::mem::take(&mut self.mhia_headers.entries).into_iter();
        self.members.retain(|member| {
            let header = saved.next();
            if !keep(member) {
                return false;
            }
            if let Some(header) = header {
                self.mhia_headers.entries.push(header);
            }
            true
        });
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

    /// True when the filesystem under `root` treats names that differ only in
    /// case as identical (e.g. APFS default on macOS). Case-collision fixtures
    /// cannot be created there, so tests relying on them must not run.
    fn filesystem_is_case_insensitive(root: &std::path::Path) -> bool {
        use std::sync::atomic::{AtomicU64, Ordering};
        static PROBE: AtomicU64 = AtomicU64::new(0);
        // Unique per call: tests run in threads sharing one process id.
        let probe = root.join(format!(
            "rpodlib-case-probe-{}-{}",
            std::process::id(),
            PROBE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&probe).unwrap();
        std::fs::write(probe.join("RpOdLiB"), b"").unwrap();
        let insensitive = probe.join("rpodlib").exists();
        let _ = std::fs::remove_dir_all(&probe);
        insensitive
    }

    #[test]
    fn append_prefix_obeys_file_limit_at_slot_boundaries() {
        assert_eq!(append_prefix_len(0, 12, 4, 10), 12);
        assert_eq!(append_prefix_len(8, 12, 4, 10), 4);
        assert_eq!(append_prefix_len(10, 12, 4, 10), 0);
        assert_eq!(append_prefix_len(4, 4, 4, 10), 4);
        assert_eq!(append_prefix_len(4, 6, 4, 10), 0);
    }

    #[test]
    fn append_planner_splits_pending_slots_and_rebases_offsets() {
        use crate::artwork::{IpodThumbItem, Thumb};
        let root =
            std::env::temp_dir().join(format!("rpod-photo-append-limit-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("F10_1.ithmb"), b"AAAABBBB").unwrap();
        let photo = |filename: &str, offset| {
            Arc::new(Artwork {
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: filename.into(),
                        format_id: 10,
                        offset,
                        size: 4,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            })
        };
        let originals = vec![
            photo(":Thumbs:F10_1.ithmb", 0),
            photo(":Thumbs:F10_1.ithmb", 4),
        ];
        let mut photos = originals.clone();
        photos.extend([
            photo(":Thumbs:F10_2.ithmb", 0),
            photo(":Thumbs:F10_2.ithmb", 4),
            photo(":Thumbs:F10_2.ithmb", 8),
        ]);
        let mut files = vec![crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_2.ithmb".into(),
            bytes: b"CCCCDDDDEEEE".to_vec(),
        }];
        let appended =
            plan_photo_appends(&root, &mut photos, &mut files, &mut [], &[], 10).unwrap();
        assert_eq!(appended.len(), 1);
        assert_eq!(appended[0].original_len, 8);
        assert_eq!(appended[0].bytes, b"CCCC");
        assert_eq!(files[0].bytes, b"DDDDEEEE");
        let items: Vec<_> = photos[2..]
            .iter()
            .map(|photo| &photo.thumbnail.as_ref().unwrap().ipod_items()[0])
            .collect();
        assert_eq!(
            (items[0].filename.as_str(), items[0].offset),
            (":Thumbs:F10_1.ithmb", 8)
        );
        assert_eq!(
            (items[1].filename.as_str(), items[1].offset),
            (":Thumbs:F10_2.ithmb", 0)
        );
        assert_eq!(
            (items[2].filename.as_str(), items[2].offset),
            (":Thumbs:F10_2.ithmb", 4)
        );
        std::fs::remove_file(root.join("F10_1.ithmb")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn compacted_append_splits_and_rebases_pending_slots() {
        use crate::artwork::{IpodThumbItem, Thumb};
        let root =
            std::env::temp_dir().join(format!("rpod-photo-compact-limit-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("F10_1.ithmb");
        std::fs::write(&source, b"AAAABBBBCCCC").unwrap();
        let photo = |filename: &str, offset| {
            Arc::new(Artwork {
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: filename.into(),
                        format_id: 10,
                        offset,
                        size: 4,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            })
        };
        let mut photos = vec![
            photo(":Thumbs:F10_3.ithmb", 0),
            photo(":Thumbs:F10_3.ithmb", 4),
            photo(":Thumbs:F10_2.ithmb", 0),
            photo(":Thumbs:F10_2.ithmb", 4),
            photo(":Thumbs:F10_2.ithmb", 8),
        ];
        let mut files = vec![crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_2.ithmb".into(),
            bytes: b"DDDDEEEEFFFF".to_vec(),
        }];
        let mut compacted = [PhotoCompaction {
            source: source.clone(),
            filename: ":Thumbs:F10_3.ithmb".into(),
            size: 4,
            slots: vec![0, 8],
            tail: Vec::new(),
        }];
        let appended =
            plan_photo_appends(&root, &mut photos, &mut files, &mut compacted, &[], 10).unwrap();
        assert!(appended.is_empty());
        assert_eq!(compacted[0].tail, vec![b"DDDD".to_vec()]);
        assert_eq!(files[0].bytes, b"EEEEFFFF");
        let items: Vec<_> = photos[2..]
            .iter()
            .map(|photo| &photo.thumbnail.as_ref().unwrap().ipod_items()[0])
            .collect();
        assert_eq!(
            (items[0].filename.as_str(), items[0].offset),
            (":Thumbs:F10_3.ithmb", 8)
        );
        assert_eq!(
            (items[1].filename.as_str(), items[1].offset),
            (":Thumbs:F10_2.ithmb", 0)
        );
        assert_eq!(
            (items[2].filename.as_str(), items[2].offset),
            (":Thumbs:F10_2.ithmb", 4)
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"AAAABBBBCCCC");
        std::fs::remove_file(source).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn compacted_rollover_fills_the_previous_generated_file() {
        use crate::artwork::{IpodThumbItem, Thumb};
        let root = std::env::temp_dir().join(format!("rpod-photo-rollover-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("F10_1.ithmb");
        std::fs::write(&source, b"AAAABBBBCCCC").unwrap();
        let photo = |filename: &str, offset| {
            Arc::new(Artwork {
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: filename.into(),
                        format_id: 10,
                        offset,
                        size: 4,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            })
        };
        let mut photos = vec![
            photo(":Thumbs:F10_4.ithmb", 0),
            photo(":Thumbs:F10_4.ithmb", 4),
        ];
        photos.extend((0..3).map(|i| photo(":Thumbs:F10_2.ithmb", i * 4)));
        photos.extend((0..3).map(|i| photo(":Thumbs:F10_3.ithmb", i * 4)));
        let mut files = vec![
            crate::artworkdb::GeneratedIthmb {
                filename: ":Thumbs:F10_2.ithmb".into(),
                bytes: b"DDDDEEEEFFFF".to_vec(),
            },
            crate::artworkdb::GeneratedIthmb {
                filename: ":Thumbs:F10_3.ithmb".into(),
                bytes: b"GGGGHHHHIIII".to_vec(),
            },
        ];
        let mut compacted = [PhotoCompaction {
            source: source.clone(),
            filename: ":Thumbs:F10_4.ithmb".into(),
            size: 4,
            slots: vec![0, 8],
            tail: Vec::new(),
        }];
        assert!(
            plan_photo_appends(&root, &mut photos, &mut files, &mut compacted, &[], 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(compacted[0].tail, vec![b"DDDD".to_vec()]);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].bytes, b"EEEEFFFFGGGG");
        assert_eq!(files[1].bytes, b"HHHHIIII");
        let refs: Vec<_> = photos[2..]
            .iter()
            .map(|p| {
                let item = &p.thumbnail.as_ref().unwrap().ipod_items()[0];
                (item.filename.as_str(), item.offset)
            })
            .collect();
        assert_eq!(
            refs,
            vec![
                (":Thumbs:F10_4.ithmb", 8),
                (":Thumbs:F10_2.ithmb", 0),
                (":Thumbs:F10_2.ithmb", 4),
                (":Thumbs:F10_2.ithmb", 8),
                (":Thumbs:F10_3.ithmb", 0),
                (":Thumbs:F10_3.ithmb", 4),
            ]
        );
        std::fs::remove_file(source).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn rollover_skips_files_referenced_only_by_removed_photos() {
        use crate::artwork::{IpodThumbItem, Thumb};
        let root =
            std::env::temp_dir().join(format!("rpod-photo-orphan-rollover-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("F10_1.ithmb"), b"AAAABBBB").unwrap();
        std::fs::write(root.join("F10_2.ithmb"), b"CCCCDDDD").unwrap();
        let photo = |filename: &str, offset| {
            Arc::new(Artwork {
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: filename.into(),
                        format_id: 10,
                        offset,
                        size: 4,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            })
        };
        let originals = vec![
            photo(":Thumbs:F10_1.ithmb", 0),
            photo(":Thumbs:F10_1.ithmb", 4),
            photo(":Thumbs:F10_2.ithmb", 0),
            photo(":Thumbs:F10_2.ithmb", 4),
        ];
        let mut photos = vec![Arc::clone(&originals[2]), Arc::clone(&originals[3])];
        photos.extend((0..3).map(|i| photo(":Thumbs:F10_3.ithmb", i * 4)));
        let mut files = vec![crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_3.ithmb".into(),
            bytes: b"EEEEFFFFGGGG".to_vec(),
        }];
        let appends = plan_photo_appends(&root, &mut photos, &mut files, &mut [], &[], 10).unwrap();
        assert_eq!(appends.len(), 1);
        assert_eq!(appends[0].source, root.join("F10_2.ithmb"));
        assert_eq!(appends[0].bytes, b"EEEE");
        assert_eq!(files[0].bytes, b"FFFFGGGG");
        let items: Vec<_> = photos[2..]
            .iter()
            .map(|p| {
                let item = &p.thumbnail.as_ref().unwrap().ipod_items()[0];
                (item.filename.as_str(), item.offset)
            })
            .collect();
        assert_eq!(
            items,
            [
                (":Thumbs:F10_2.ithmb", 8),
                (":Thumbs:F10_3.ithmb", 0),
                (":Thumbs:F10_3.ithmb", 4)
            ]
        );
        for name in ["F10_1.ithmb", "F10_2.ithmb"] {
            std::fs::remove_file(root.join(name)).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn multiple_generated_batches_share_one_existing_append() {
        use crate::artwork::{IpodThumbItem, Thumb};
        let root =
            std::env::temp_dir().join(format!("rpod-photo-coalesced-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("F10_1.ithmb"), b"AAAABBBB").unwrap();
        let photo = |filename: &str, offset| {
            Arc::new(Artwork {
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: filename.into(),
                        format_id: 10,
                        offset,
                        size: 4,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            })
        };
        let originals = vec![
            photo(":Thumbs:F10_1.ithmb", 0),
            photo(":Thumbs:F10_1.ithmb", 4),
        ];
        let mut photos = originals.clone();
        photos.extend([
            photo(":Thumbs:F10_2.ithmb", 0),
            photo(":Thumbs:F10_3.ithmb", 0),
            photo(":Thumbs:F10_3.ithmb", 4),
        ]);
        let mut files = vec![
            crate::artworkdb::GeneratedIthmb {
                filename: ":Thumbs:F10_2.ithmb".into(),
                bytes: b"CCCC".to_vec(),
            },
            crate::artworkdb::GeneratedIthmb {
                filename: ":Thumbs:F10_3.ithmb".into(),
                bytes: b"DDDDEEEE".to_vec(),
            },
        ];
        let appends = plan_photo_appends(&root, &mut photos, &mut files, &mut [], &[], 20).unwrap();
        assert_eq!(appends.len(), 1);
        assert_eq!(appends[0].original_len, 8);
        assert_eq!(appends[0].bytes, b"CCCCDDDDEEEE");
        assert!(files.is_empty());
        assert_eq!(
            photos[2..]
                .iter()
                .map(|p| p.thumbnail.as_ref().unwrap().ipod_items()[0].offset)
                .collect::<Vec<_>>(),
            vec![8, 12, 16]
        );
        std::fs::remove_file(root.join("F10_1.ithmb")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn mountpoint_rollover_matches_c_with_compaction() {
        use crate::artwork::{IpodThumbItem, Thumb};
        use std::io::Write;
        use std::process::{Command, Stdio};
        let gdk = std::env::var_os("RPODLIB_GDK_PIXBUF_PATH")
            .map(PathBuf::from)
            .or_else(|| {
                [
                    r"C:\Program Files\GIMP 2\bin\libgdk_pixbuf-2.0-0.dll",
                    "/lib/x86_64-linux-gnu/libgdk_pixbuf-2.0.so.0",
                    "/usr/lib/x86_64-linux-gnu/libgdk_pixbuf-2.0.so.0",
                ]
                .into_iter()
                .map(PathBuf::from)
                .find(|path| path.is_file())
            });
        let Some(gdk) = gdk else {
            eprintln!("GdkPixbuf not found; rollover integration skipped");
            return;
        };
        if std::env::var_os("RPODLIB_PHOTO_ROLLOVER_CHILD").is_none() {
            let gobject = std::env::var_os("RPODLIB_GOBJECT_PATH")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    gdk.parent().unwrap().join(if cfg!(windows) {
                        "libgobject-2.0-0.dll"
                    } else {
                        "libgobject-2.0.so.0"
                    })
                });
            let mut paths: Vec<_> =
                std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
            paths.push(gdk.parent().unwrap().to_path_buf());
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "photodb::tests::mountpoint_rollover_matches_c_with_compaction",
                    "--nocapture",
                ])
                .env("RPODLIB_PHOTO_ROLLOVER_CHILD", "1")
                .env("RPODLIB_GDK_PIXBUF_PATH", &gdk)
                .env("RPODLIB_GOBJECT_PATH", gobject)
                .env("PATH", std::env::join_paths(paths).unwrap());
            if std::env::var_os("GDK_PIXBUF_MODULE_FILE").is_none() {
                if let Some(cache) = gdk
                    .parent()
                    .and_then(|p| p.parent())
                    .map(|p| p.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"))
                    .filter(|p| p.is_file())
                {
                    command.env("GDK_PIXBUF_MODULE_FILE", cache);
                }
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "rollover child failed: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-full-rollover-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let target = if cfg!(target_os = "windows") {
            format!(
                "{}-pc-windows-{}",
                std::env::consts::ARCH,
                if cfg!(target_env = "gnu") {
                    "gnu"
                } else {
                    "msvc"
                }
            )
        } else if cfg!(target_os = "macos") {
            format!("{}-apple-darwin", std::env::consts::ARCH)
        } else {
            format!(
                "{}-unknown-linux-{}",
                std::env::consts::ARCH,
                if cfg!(target_env = "musl") {
                    "musl"
                } else {
                    "gnu"
                }
            )
        };
        let compiler = cc::Build::new()
            .host(&target)
            .target(&target)
            .opt_level(0)
            .get_compiler();
        let oracle = root.join(if cfg!(windows) {
            "oracle.exe"
        } else {
            "oracle"
        });
        let mut compile = compiler.to_command();
        compile.arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/c_reference/oracle.c"));
        if compiler.is_like_msvc() {
            compile
                .arg("/nologo")
                .arg(format!("/Fe{}", oracle.display()));
        } else {
            compile.arg("-o").arg(&oracle);
            if cfg!(target_os = "linux") {
                compile.args(["-ldl", "-lm"]);
            }
        }
        let output = compile.current_dir(&root).output().unwrap();
        assert!(
            output.status.success(),
            "C oracle failed to compile: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The defensive append rollback check has a separate C model; upstream
        // libgpod does not perform this snapshot-based safety check.
        let original = root.join("rollback-original");
        let current = root.join("rollback-current");
        std::fs::write(&original, b"base").unwrap();
        for contents in ["base", "basexy", "basexyz", "baseq", "bAsex", "basexyzz"] {
            std::fs::write(&current, contents.as_bytes()).unwrap();
            let mut child = Command::new(&oracle)
                .arg("photo_append_rollback_safe")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            write!(child.stdin.take().unwrap(), "base {contents} xyz").unwrap();
            let expected = child.wait_with_output().unwrap();
            assert!(expected.status.success());
            assert!(matches!(expected.stdout.as_slice(), b"0" | b"1"));
            assert_eq!(
                photo_append_matches(&current, &original, b"xyz").unwrap(),
                expected.stdout == b"1"
            );
        }
        let generated = [crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_1.ithmb".into(),
            bytes: b"abcdefgh".to_vec(),
        }];
        for contents in ["abc", "abcdefgh", "abcx", "abcdefghi"] {
            std::fs::write(&current, contents.as_bytes()).unwrap();
            let mut child = Command::new(&oracle)
                .arg("photo_generated_cleanup_safe")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            write!(child.stdin.take().unwrap(), "abcdefgh {contents}").unwrap();
            let expected = child.wait_with_output().unwrap();
            assert!(expected.status.success());
            assert!(matches!(expected.stdout.as_slice(), b"0" | b"1"));
            assert_eq!(
                photo_created_matches(&current, 0, &generated, &[], &[]).unwrap(),
                expected.stdout == b"1"
            );
        }
        std::fs::write(&original, b"AAAABBBBCCCC").unwrap();
        let compacted = [PhotoCompaction {
            source: original.clone(),
            filename: ":Thumbs:F10_2.ithmb".into(),
            size: 4,
            slots: vec![8, 0],
            tail: vec![b"DEFG".to_vec()],
        }];
        for contents in [
            "CCC",
            "CCCCAAAA",
            "CCCCAAAADEFG",
            "CCCCAAAX",
            "CCCCAAAADEFGX",
        ] {
            std::fs::write(&current, contents.as_bytes()).unwrap();
            let mut child = Command::new(&oracle)
                .arg("photo_compacted_cleanup_safe")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            write!(
                child.stdin.take().unwrap(),
                "AAAABBBBCCCC 8 0 4 DEFG {contents}"
            )
            .unwrap();
            let expected = child.wait_with_output().unwrap();
            assert!(expected.status.success());
            assert!(matches!(expected.stdout.as_slice(), b"0" | b"1"));
            assert_eq!(
                photo_created_matches(
                    &current,
                    0,
                    &[],
                    &compacted,
                    std::slice::from_ref(&original)
                )
                .unwrap(),
                expected.stdout == b"1"
            );
        }
        std::fs::remove_file(original).unwrap();
        std::fs::remove_file(current).unwrap();
        let png = include_bytes!("../tests/fixtures/thumbnail-tiny.png");
        for (suffix, order) in [
            ("le", crate::ByteOrder::Little),
            ("be", crate::ByteOrder::Big),
        ] {
            let mount = root.join(suffix);
            let device = mount.join("iPod_Control/Device");
            let thumbs = mount.join("Photos/Thumbs");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(&thumbs).unwrap();
            std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
            let mut db = PhotoDb::create(Some(mount.clone()));
            db.byte_order = order;
            db.write_to_mountpoint_with_limit(10).unwrap();
            let empty = PhotoDb::parse_from_mountpoint(&mount).unwrap();
            let format_list = Command::new(&oracle)
                .arg("photo_format_list")
                .output()
                .unwrap();
            assert!(format_list.status.success());
            let expected = String::from_utf8(format_list.stdout)
                .unwrap()
                .replace('\r', "");
            assert!(expected
                .lines()
                .any(|line| line
                    == format!("{}:{}", empty.file_formats[0].0, empty.file_formats[0].1)));
            assert_eq!(empty.file_formats, vec![(10, 4)]);
            std::fs::write(thumbs.join("F10_1.ithmb"), b"AAAABBBBCCCC").unwrap();
            std::fs::write(thumbs.join("F10_2.ithmb"), b"DDDDEEEE").unwrap();
            std::fs::write(thumbs.join("F10_3.ithmb"), b"FFFFGGGG").unwrap();
            // One discoverable orphan and two files outside the C scan.
            for name in ["F10_49.ithmb", "F10_50.ithmb", "F99_1.ithmb"] {
                std::fs::write(thumbs.join(name), b"orphan").unwrap();
            }
            for (filename, offset) in [
                (":Thumbs:F10_1.ithmb", 0),
                (":Thumbs:F10_1.ithmb", 8),
                (":Thumbs:F10_2.ithmb", 0),
                (":Thumbs:F10_2.ithmb", 4),
                (":Thumbs:F10_3.ithmb", 0),
                (":Thumbs:F10_3.ithmb", 4),
            ] {
                let photo = Arc::new(Artwork {
                    thumbnail: Some(Thumb::Ipod {
                        items: vec![IpodThumbItem {
                            filename: filename.into(),
                            format_id: 10,
                            offset,
                            size: 4,
                            width: 2,
                            height: 1,
                            ..Default::default()
                        }],
                        rotation: 0,
                    }),
                    ..Default::default()
                });
                db.photos.push(Arc::clone(&photo));
                db.photo_albums[0].members.push(photo);
            }
            for _ in 0..6 {
                db.add_pending_photo(Thumb::new_from_data(png), -1).unwrap();
            }
            db.write_to_mountpoint_with_limit(10).unwrap();
            let parsed = PhotoDb::parse_from_mountpoint(&mount).unwrap();
            assert_eq!(parsed.byte_order, order);
            assert_eq!(parsed.photos.len(), 12);
            let expected = [
                ("F10_6.ithmb", 0),
                ("F10_6.ithmb", 4),
                ("F10_2.ithmb", 0),
                ("F10_2.ithmb", 4),
                ("F10_3.ithmb", 0),
                ("F10_3.ithmb", 4),
                ("F10_6.ithmb", 8),
                ("F10_2.ithmb", 8),
                ("F10_3.ithmb", 8),
                ("F10_4.ithmb", 0),
                ("F10_4.ithmb", 4),
                ("F10_4.ithmb", 8),
            ];
            for (photo, (name, offset)) in parsed.photos.iter().zip(expected) {
                let item = &photo.thumbnail.as_ref().unwrap().ipod_items()[0];
                assert_eq!(
                    (item.filename.as_str(), item.offset),
                    (format!(":Thumbs:{name}").as_str(), offset)
                );
            }
            let thumbnail = &std::fs::read(thumbs.join("F10_6.ithmb")).unwrap()[8..12];
            let mut input = b"AAAACCCCDDDDEEEEFFFFGGGG".to_vec();
            for _ in 0..6 {
                input.extend_from_slice(thumbnail);
            }
            let mut child = Command::new(&oracle)
                .arg("photo_rollover_three_files")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let names = ["F10_6.ithmb", "F10_2.ithmb", "F10_3.ithmb", "F10_4.ithmb"];
            let actual: Vec<u8> = names
                .iter()
                .flat_map(|name| std::fs::read(thumbs.join(name)).unwrap())
                .collect();
            assert_eq!(actual, output.stdout);
            assert!(!thumbs.join("F10_1.ithmb").exists());
            let scanned = Command::new(&oracle)
                .arg("photo_orphan_scan")
                .output()
                .unwrap();
            assert!(scanned.status.success());
            let removed: Vec<_> = ["F10_49.ithmb", "F10_50.ithmb", "F99_1.ithmb"]
                .iter()
                .map(|name| {
                    if thumbs.join(name).exists() {
                        b'0'
                    } else {
                        b'1'
                    }
                })
                .collect();
            assert_eq!(removed, scanned.stdout[2..5]);
            for name in ["F10_50.ithmb", "F99_1.ithmb"] {
                std::fs::remove_file(thumbs.join(name)).unwrap();
            }
            for name in names {
                std::fs::remove_file(thumbs.join(name)).unwrap();
            }
            std::fs::remove_file(mount.join("Photos/Photo Database")).unwrap();
            std::fs::remove_dir(thumbs).unwrap();
            std::fs::remove_dir(mount.join("Photos")).unwrap();
            std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
            std::fs::remove_dir(mount).unwrap();
        }
        // A changed model must choose its formats before the new SysInfo file
        // is installed. Exercise a pending image using the Touch fallback.
        for (suffix, order) in [
            ("sysinfo-le", crate::ByteOrder::Little),
            ("sysinfo-be", crate::ByteOrder::Big),
        ] {
            let mount = root.join(suffix);
            let device = mount.join("iPod_Control/Device");
            let thumbs = mount.join("Photos/Thumbs");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(&thumbs).unwrap();
            std::fs::write(device.join("SysInfo"), b"ModelNumStr: MA146\n").unwrap();
            let mut info = crate::device::FlatSysInfo::read(&mount).unwrap();
            info.set("ModelNumStr", Some("MA623"));
            let mut db = PhotoDb::create(Some(mount.clone()));
            db.byte_order = order;
            db.add_pending_photo(Thumb::new_from_data(png), -1).unwrap();
            let mut queue = PhotoDbSysInfoQueue::default();
            queue.set(Some(&info));
            let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
            assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
            assert!(status.sysinfo_error.is_none());
            assert!(!queue.is_pending());
            assert_eq!(
                crate::device::FlatSysInfo::read(&mount)
                    .unwrap()
                    .get("ModelNumStr"),
                Some("MA623")
            );
            let expected = Command::new(&oracle)
                .arg("photo_changed_sysinfo_formats")
                .output()
                .unwrap();
            assert!(expected.status.success());
            let actual = db
                .file_formats
                .iter()
                .map(|(id, size)| format!("{id}:{size}\n"))
                .collect::<String>();
            assert_eq!(actual.as_bytes(), expected.stdout);
            let loaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
            assert_eq!(loaded.byte_order, order);
            let item = loaded.photos[0]
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items()
                .iter()
                .find(|item| item.format_id == 3004)
                .unwrap();
            let path = thumbs.join(item.filename.strip_prefix(":Thumbs:").unwrap());
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(bytes.len(), 8192);
            let mut child = Command::new(&oracle)
                .arg("photo_padded_slot")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&bytes[..6160])
                .unwrap();
            let padded = child.wait_with_output().unwrap();
            assert!(padded.status.success());
            assert_eq!(bytes, padded.stdout);
            for entry in std::fs::read_dir(&thumbs).unwrap() {
                std::fs::remove_file(entry.unwrap().path()).unwrap();
            }
            std::fs::remove_dir(thumbs).unwrap();
            std::fs::remove_file(mount.join("Photos/Photo Database")).unwrap();
            std::fs::remove_dir(mount.join("Photos")).unwrap();
            std::fs::remove_file(device.join("SysInfo")).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
            std::fs::remove_dir(mount).unwrap();
        }
        // Touch fallback format 3004 stores 6160 image bytes in an 8192-byte
        // physical slot. Exercise compaction and rollover at that stride.
        for (suffix, order) in [
            ("padded-le", crate::ByteOrder::Little),
            ("padded-be", crate::ByteOrder::Big),
        ] {
            let mount = root.join(suffix);
            let device = mount.join("iPod_Control/Device");
            let thumbs = mount.join("Photos/Thumbs");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(&thumbs).unwrap();
            std::fs::write(device.join("SysInfo"), b"ModelNumStr: MA623\n").unwrap();
            let mut db = PhotoDb::parse_from_mountpoint(&mount).unwrap();
            db.byte_order = order;
            db.write_to_mountpoint_with_limit(16385).unwrap();
            let slot = 8192usize;
            let make_slots = |values: &[u8]| {
                values
                    .iter()
                    .flat_map(|value| vec![*value; slot])
                    .collect::<Vec<_>>()
            };
            std::fs::write(thumbs.join("F3004_1.ithmb"), make_slots(&[1, 2, 3])).unwrap();
            std::fs::write(thumbs.join("F3004_2.ithmb"), make_slots(&[4, 5])).unwrap();
            std::fs::write(thumbs.join("F3004_3.ithmb"), make_slots(&[6, 7])).unwrap();
            std::fs::write(thumbs.join("F3004_49.ithmb"), b"orphan").unwrap();
            for (file, offset) in [
                (1, 0),
                (1, 2),
                (1, 2),
                (2, 0),
                (2, 1),
                (3, 0),
                (3, 1),
                (3, 1),
            ] {
                let photo = Arc::new(Artwork {
                    thumbnail: Some(Thumb::Ipod {
                        items: vec![IpodThumbItem {
                            filename: format!(":Thumbs:F3004_{file}.ithmb"),
                            format_id: 3004,
                            offset: (offset * slot) as u32,
                            size: 6160,
                            width: 56,
                            height: 55,
                            ..Default::default()
                        }],
                        rotation: 0,
                    }),
                    ..Default::default()
                });
                db.photos.push(Arc::clone(&photo));
                db.photo_albums[0].members.push(photo);
            }
            for _ in 0..6 {
                db.add_pending_photo(Thumb::new_from_data(png), -1).unwrap();
            }
            db.write_to_mountpoint_with_limit(16385).unwrap();
            let parsed = PhotoDb::parse_from_mountpoint(&mount).unwrap();
            assert_eq!(parsed.byte_order, order);
            assert_eq!(parsed.photos.len(), 14);
            let expected = [
                (6, 0),
                (6, 1),
                (6, 1),
                (2, 0),
                (2, 1),
                (3, 0),
                (3, 1),
                (3, 1),
                (6, 2),
                (2, 2),
                (3, 2),
                (4, 0),
                (4, 1),
                (4, 2),
            ];
            for (photo, (file, offset)) in parsed.photos.iter().zip(expected) {
                let item = photo
                    .thumbnail
                    .as_ref()
                    .unwrap()
                    .ipod_items()
                    .iter()
                    .find(|item| item.format_id == 3004)
                    .unwrap();
                assert_eq!(
                    (item.filename.as_str(), item.offset, item.size),
                    (
                        format!(":Thumbs:F3004_{file}.ithmb").as_str(),
                        (offset * slot) as u32,
                        6160
                    )
                );
            }
            let compacted = std::fs::read(thumbs.join("F3004_6.ithmb")).unwrap();
            let pending = &compacted[2 * slot..3 * slot];
            assert!(pending[6160..].iter().all(|byte| *byte == 0));
            // Compare changed-output cleanup against a separate C model using
            // full 8192-byte slots, including mutations inside their padding.
            let cleanup_snapshot = root.join("padded-cleanup-snapshot");
            let cleanup_output = root.join("padded-cleanup-output");
            let source_slots = make_slots(&[1, 2, 3]);
            std::fs::write(&cleanup_snapshot, &source_slots).unwrap();
            let cleanup_plan = [PhotoCompaction {
                source: cleanup_snapshot.clone(),
                filename: ":Thumbs:F3004_99.ithmb".into(),
                size: slot as u64,
                slots: vec![0, (2 * slot) as u64],
                tail: vec![pending.to_vec()],
            }];
            let mut complete = make_slots(&[1, 3]);
            complete.extend_from_slice(pending);
            let mut changed_padding = complete.clone();
            changed_padding[6160] ^= 0xff;
            let mut too_long = complete.clone();
            too_long.push(0x55);
            for contents in [
                Vec::new(),
                complete[..6165].to_vec(),
                complete[..slot + 501].to_vec(),
                complete.clone(),
                changed_padding,
                too_long,
            ] {
                std::fs::write(&cleanup_output, &contents).unwrap();
                let mut child = Command::new(&oracle)
                    .arg("photo_padded_compacted_cleanup_safe")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                let mut stdin = child.stdin.take().unwrap();
                stdin.write_all(&source_slots).unwrap();
                stdin.write_all(pending).unwrap();
                stdin
                    .write_all(&(contents.len() as u32).to_le_bytes())
                    .unwrap();
                stdin.write_all(&contents).unwrap();
                drop(stdin);
                let expected = child.wait_with_output().unwrap();
                assert!(expected.status.success());
                assert!(matches!(expected.stdout.as_slice(), b"0" | b"1"));
                assert_eq!(
                    photo_created_matches(
                        &cleanup_output,
                        0,
                        &[],
                        &cleanup_plan,
                        std::slice::from_ref(&cleanup_snapshot)
                    )
                    .unwrap(),
                    expected.stdout == b"1"
                );
            }
            std::fs::remove_file(cleanup_snapshot).unwrap();
            std::fs::remove_file(cleanup_output).unwrap();
            let mut input = make_slots(&[1, 3, 4, 5, 6, 7]);
            for _ in 0..6 {
                input.extend_from_slice(pending);
            }
            let mut child = Command::new(&oracle)
                .arg("photo_padded_rollover_three_files")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let names = [
                "F3004_6.ithmb",
                "F3004_2.ithmb",
                "F3004_3.ithmb",
                "F3004_4.ithmb",
            ];
            let actual: Vec<u8> = names
                .iter()
                .flat_map(|name| std::fs::read(thumbs.join(name)).unwrap())
                .collect();
            assert_eq!(actual, output.stdout);
            let mut child = Command::new(&oracle)
                .arg("photo_padded_rollover_shared_refs")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let references = child.wait_with_output().unwrap();
            assert!(references.status.success());
            let observed: Vec<_> = parsed
                .photos
                .iter()
                .map(|photo| {
                    let item = photo
                        .thumbnail
                        .as_ref()
                        .unwrap()
                        .ipod_items()
                        .iter()
                        .find(|item| item.format_id == 3004)
                        .unwrap();
                    let path = thumbs.join(item.filename.strip_prefix(":Thumbs:").unwrap());
                    std::fs::read(path).unwrap()[item.offset as usize]
                })
                .collect();
            assert_eq!(observed, references.stdout);
            for (photo, member) in parsed.photos.iter().zip(&parsed.photo_albums[0].members) {
                assert!(Arc::ptr_eq(photo, member));
            }
            assert!(!thumbs.join("F3004_1.ithmb").exists());
            assert!(!thumbs.join("F3004_49.ithmb").exists());

            // Delete an album that repeats one photo. Another photo shares
            // its physical slot and must survive in the remaining album.
            let mut revised = parsed;
            let removed_photo = Arc::clone(&revised.photos[1]);
            let shared_photo = Arc::clone(&revised.photos[2]);
            let delete_album = revised.create_album("Delete", -1);
            for _ in 0..3 {
                revised.album_add_photo(delete_album, Arc::clone(&removed_photo), -1);
            }
            let keep_album = revised.create_album("Keep", -1);
            for photo in [&removed_photo, &shared_photo, &removed_photo, &shared_photo] {
                revised.album_add_photo(keep_album, Arc::clone(photo), -1);
            }
            revised.write_to_mountpoint_with_limit(16385).unwrap();
            std::fs::write(thumbs.join("F3004_49.ithmb"), b"orphan again").unwrap();
            let mount_string = std::ffi::CString::new(mount.to_str().unwrap()).unwrap();
            // SAFETY: the string stays live and the parsed handle is unique.
            unsafe {
                let handle =
                    crate::ffi::rpodlib_photodb_parse_from_mountpoint(mount_string.as_ptr());
                assert!(!handle.is_null());
                let detached = crate::ffi::rpodlib_photodb_album_unlink(handle, 2);
                assert!(!detached.is_null());
                assert_eq!(crate::ffi::rpodlib_photodb_remove_album(handle, 1, 1), 1);
                assert_eq!(
                    crate::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                    1
                );
                assert_eq!(
                    crate::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                    usize::MAX
                );
                assert_eq!(
                    crate::ffi::rpodlib_photodb_owned_album_prune_stale(handle, detached),
                    2
                );
                assert_eq!(
                    crate::ffi::rpodlib_photodb_owned_album_member_count(detached),
                    2
                );
                assert_eq!(
                    crate::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                    1
                );
                assert_eq!(
                    crate::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                    1
                );
                crate::ffi::rpodlib_photodb_free(handle);
            }
            let after_delete = PhotoDb::parse_from_mountpoint(&mount).unwrap();
            let member_bytes: Vec<_> = after_delete.photo_albums[1]
                .members
                .iter()
                .map(|photo| {
                    let item = photo
                        .thumbnail
                        .as_ref()
                        .unwrap()
                        .ipod_items()
                        .iter()
                        .find(|item| item.format_id == 3004)
                        .unwrap();
                    let path = thumbs.join(item.filename.strip_prefix(":Thumbs:").unwrap());
                    std::fs::read(path).unwrap()[item.offset as usize]
                })
                .collect();
            let summary = format!(
                "{},{},{},{}",
                after_delete.photos.len(),
                after_delete.photo_albums[1].members.len(),
                member_bytes[0],
                member_bytes[1]
            );
            let c = Command::new(&oracle)
                .arg("photo_padded_detached_recovery")
                .output()
                .unwrap();
            assert!(c.status.success());
            assert_eq!(summary.as_bytes(), c.stdout);
            assert_eq!(after_delete.photo_albums.len(), 2);
            assert!(after_delete.photo_albums[1]
                .members
                .iter()
                .all(|member| Arc::ptr_eq(&after_delete.photos[1], member)));
            let survivor = after_delete.photos[1]
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items()
                .iter()
                .find(|item| item.format_id == 3004)
                .unwrap();
            assert_eq!(
                (survivor.filename.as_str(), survivor.offset),
                (":Thumbs:F3004_6.ithmb", 8192)
            );
            let mut child = Command::new(&oracle)
                .arg("photo_padded_survivor_after_album_delete")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let expected_slot = child.wait_with_output().unwrap();
            assert!(expected_slot.status.success());
            let survivor_path = thumbs.join(survivor.filename.strip_prefix(":Thumbs:").unwrap());
            let survivor_file = std::fs::read(survivor_path).unwrap();
            let start = survivor.offset as usize;
            assert_eq!(&survivor_file[start..start + slot], expected_slot.stdout);
            let mut child = Command::new(&oracle)
                .arg("photo_padded_rollover_after_album_delete")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(&input).unwrap();
            let expected = child.wait_with_output().unwrap();
            assert!(expected.status.success());
            let observed: Vec<_> = after_delete
                .photos
                .iter()
                .map(|photo| {
                    let item = photo
                        .thumbnail
                        .as_ref()
                        .unwrap()
                        .ipod_items()
                        .iter()
                        .find(|item| item.format_id == 3004)
                        .unwrap();
                    let path = thumbs.join(item.filename.strip_prefix(":Thumbs:").unwrap());
                    std::fs::read(path).unwrap()[item.offset as usize]
                })
                .collect();
            assert_eq!(observed, expected.stdout);
            assert!(!thumbs.join("F3004_49.ithmb").exists());
            {
                let mut retry = after_delete;
                let mut detached = retry.photo_albums.remove(1);
                retry
                    .add_pending_photo(Thumb::new_from_data(png), -1)
                    .unwrap();
                // Reserve the first free filename so the pending thumbnail can
                // append to the referenced F3004_2 file.
                let orphan = thumbs.join("F3004_1.ithmb");
                std::fs::write(&orphan, b"orphan").unwrap();
                let append_target = thumbs.join("F3004_2.ithmb");
                let before_thumbnail = std::fs::read(&append_target).unwrap();
                let database = mount.join("Photos/Photo Database");
                let before_database = std::fs::read(&database).unwrap();
                let mut queue = PhotoDbSysInfoQueue::default();
                queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
                    b"ModelNumStr: MA623\nTestKey: padded-retry\n",
                )));
                let recovery_stage = device.join(".rpodlib-sysinfo-padded-retry");
                std::fs::create_dir(&recovery_stage).unwrap();
                let uppercase_note = recovery_stage.join("RECOVERY.TXT");
                let note_file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&uppercase_note)
                    .unwrap();
                let mut note_writer = PhotoRecoveryNoteWriter {
                    file: note_file,
                    written: 0,
                    truncated: false,
                };
                note_writer.write_all(b"inspect padded retry\n").unwrap();
                note_writer
                    .write_all(&vec![b'x'; PHOTO_DB_RECOVERY_NOTE_MAX_BYTES])
                    .unwrap();
                note_writer.finish().unwrap();
                let entries = retry.pending_recovery_entries().unwrap();
                assert_eq!(entries.len(), 1);
                let note = entries[0].read_note().unwrap().unwrap();
                assert!(note.starts_with(b"inspect padded retry\n"));
                assert!(note.len() <= PHOTO_DB_RECOVERY_NOTE_MAX_BYTES);
                assert_eq!(
                    PhotoDbRecoveryNoteEnding::classify(&note),
                    PhotoDbRecoveryNoteEnding::Truncated
                );
                let mount_c = std::ffi::CString::new(mount.to_str().unwrap()).unwrap();
                // SAFETY: handles and returned buffer are live and released once.
                unsafe {
                    let handle =
                        crate::ffi::rpodlib_photodb_parse_from_mountpoint(mount_c.as_ptr());
                    assert!(!handle.is_null());
                    let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
                    assert!(!snapshot.is_null());
                    let mut data = std::ptr::null_mut();
                    let mut len = 0;
                    assert_eq!(
                        crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                            snapshot, 0, &mut data, &mut len
                        ),
                        2
                    );
                    assert_eq!(std::slice::from_raw_parts(data, len), note);
                    assert_eq!(
                        crate::ffi::rpodlib_photodb_recovery_note_ending(data, len),
                        3
                    );
                    crate::ffi::rpodlib_photodb_bytes_free(data, len);
                    crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
                    crate::ffi::rpodlib_photodb_free(handle);
                }
                // The independent C model only needs the suffix to classify it.
                let suffix_len = PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER.len()
                    + PHOTO_DB_RECOVERY_NOTE_END_MARKER.len();
                let mut child = Command::new(&oracle)
                    .arg("photo_recovery_note_ending")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(&note[note.len() - suffix_len..])
                    .unwrap();
                let expected_ending = child.wait_with_output().unwrap();
                assert!(expected_ending.status.success());
                assert_eq!(expected_ending.stdout, b"3");
                let mut child = Command::new(&oracle)
                    .arg("photo_recovery_note_names")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(b"1\nRECOVERY.TXT\n")
                    .unwrap();
                let expected_name = child.wait_with_output().unwrap();
                assert!(expected_name.status.success());
                assert_eq!(expected_name.stdout, b"1");
                let lowercase_note = recovery_stage.join("recovery.txt");
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&lowercase_note)
                {
                    Ok(mut file) => {
                        file.write_all(b"conflict").unwrap();
                        drop(file);
                        assert!(entries[0]
                            .read_note()
                            .unwrap_err()
                            .to_string()
                            .contains("ambiguous recovery.txt names"));
                        let mut child = Command::new(&oracle)
                            .arg("photo_recovery_note_names")
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .spawn()
                            .unwrap();
                        child
                            .stdin
                            .take()
                            .unwrap()
                            .write_all(b"2\nRECOVERY.TXT\nrecovery.txt\n")
                            .unwrap();
                        let expected_names = child.wait_with_output().unwrap();
                        assert!(expected_names.status.success());
                        assert_eq!(expected_names.stdout, b"2");
                        assert!(queue
                            .write_to_mountpoint(&mut retry, std::slice::from_mut(&mut detached))
                            .is_err());
                        assert!(queue.is_pending());
                        assert_eq!(std::fs::read(&database).unwrap(), before_database);
                        assert_eq!(std::fs::read(&append_target).unwrap(), before_thumbnail);
                        std::fs::remove_file(lowercase_note).unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("could not create note collision fixture: {error}"),
                }
                assert!(queue
                    .write_to_mountpoint(&mut retry, std::slice::from_mut(&mut detached))
                    .is_err());
                assert!(queue.is_pending());
                assert_eq!(std::fs::read(&database).unwrap(), before_database);
                assert_eq!(std::fs::read(&append_target).unwrap(), before_thumbnail);
                assert!(detached
                    .members
                    .iter()
                    .all(|member| Arc::ptr_eq(member, &retry.photos[1])));
                std::fs::remove_file(uppercase_note).unwrap();
                std::fs::remove_dir(recovery_stage).unwrap();
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    let lock = std::fs::OpenOptions::new()
                        .read(true)
                        .share_mode(1)
                        .open(&database)
                        .unwrap();
                    assert!(queue
                        .write_to_mountpoint(&mut retry, std::slice::from_mut(&mut detached))
                        .is_err());
                    assert!(queue.is_pending());
                    assert_eq!(std::fs::read(&database).unwrap(), before_database);
                    assert_eq!(std::fs::read(&append_target).unwrap(), before_thumbnail);
                    assert!(orphan.exists());
                    assert!(detached
                        .members
                        .iter()
                        .all(|member| Arc::ptr_eq(member, &retry.photos[1])));
                    assert!(std::fs::read_dir(mount.join("Photos"))
                        .unwrap()
                        .all(|entry| !entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".rpodlib-photo-")));
                    drop(lock);
                }
                let status = queue
                    .write_with_sysinfo_installer(
                        &mut retry,
                        std::slice::from_mut(&mut detached),
                        install_sysinfo_with_cleanup_failure,
                    )
                    .unwrap();
                assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
                assert!(status.sysinfo_committed && !queue.is_pending());
                assert!(status
                    .sysinfo_error
                    .unwrap()
                    .to_string()
                    .contains("SysInfo committed but cleanup failed"));
                assert_eq!(
                    crate::device::FlatSysInfo::read(&mount)
                        .unwrap()
                        .get("TestKey"),
                    Some("padded-retry")
                );
                assert!(!orphan.exists());
                assert!(detached
                    .members
                    .iter()
                    .all(|member| Arc::ptr_eq(member, &retry.photos[1])));
                let last = retry
                    .photos
                    .last()
                    .unwrap()
                    .thumbnail
                    .as_ref()
                    .unwrap()
                    .ipod_items()
                    .iter()
                    .find(|item| item.format_id == 3004)
                    .unwrap();
                assert_eq!(last.filename, ":Thumbs:F3004_2.ithmb");
                assert_eq!(last.offset as usize, before_thumbnail.len());
                let updated = std::fs::read(&append_target).unwrap();
                assert_eq!(&updated[..before_thumbnail.len()], &before_thumbnail);
                let mut child = Command::new(&oracle)
                    .arg("photo_padded_slot")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(&pending[..6160])
                    .unwrap();
                let expected = child.wait_with_output().unwrap();
                assert!(expected.status.success());
                assert_eq!(&updated[before_thumbnail.len()..], expected.stdout);
                assert!(queue
                    .write_to_mountpoint(&mut retry, std::slice::from_mut(&mut detached))
                    .unwrap_err()
                    .to_string()
                    .contains("pending recovery entry"));
                let entries = retry.pending_recovery_entries().unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].kind, PhotoDbRecoveryKind::SysInfo);
                std::fs::remove_dir_all(&entries[0].path).unwrap();
                assert_eq!(retry.try_add_album(detached, -1).unwrap(), 1);
                let status = queue.write_to_mountpoint(&mut retry, &mut []).unwrap();
                assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
                assert!(!status.sysinfo_committed && status.sysinfo_error.is_none());
                assert_eq!(std::fs::read(&append_target).unwrap(), updated);
                let loaded = PhotoDb::parse_from_mountpoint(&mount).unwrap();
                assert!(loaded.photo_albums[1]
                    .members
                    .iter()
                    .all(|member| Arc::ptr_eq(member, &loaded.photos[1])));
            }
            for entry in std::fs::read_dir(&thumbs).unwrap() {
                std::fs::remove_file(entry.unwrap().path()).unwrap();
            }
            std::fs::remove_file(mount.join("Photos/Photo Database")).unwrap();
            std::fs::remove_dir(thumbs).unwrap();
            std::fs::remove_dir(mount.join("Photos")).unwrap();
            std::fs::remove_file(device.join("SysInfo")).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
            std::fs::remove_dir(mount).unwrap();
        }
        // A pending photo must use the destination's timezone at commit,
        // even after a blocked retry and a change to the source file's mtime.
        for (suffix, order) in [
            ("le", crate::ByteOrder::Little),
            ("be", crate::ByteOrder::Big),
        ] {
            for (via_c, starts_unmounted, near_boundary, lower_boundary) in [
                (false, false, false, false),
                (true, false, false, false),
                (false, true, false, false),
                (true, true, false, false),
                (false, false, true, false),
                (true, false, true, false),
                (false, false, false, true),
                (true, false, false, true),
            ] {
                use std::time::{Duration, UNIX_EPOCH};
                let case = root.join(format!(
                    "timestamp-remount-{suffix}-{via_c}-{starts_unmounted}-{near_boundary}-{lower_boundary}"
                ));
                let expected_delta = if near_boundary {
                    -3600
                } else if starts_unmounted {
                    7200
                } else {
                    3600
                };
                let source_seconds = if near_boundary {
                    i64::from(u32::MAX) - 2_082_844_800 - 5_400
                } else if lower_boundary {
                    -2_082_844_800i64 - 7_200
                } else {
                    1_700_000_000
                };
                let source_time = |seconds: i64| {
                    if seconds < 0 {
                        UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
                    } else {
                        UNIX_EPOCH + Duration::from_secs(seconds as u64)
                    }
                };
                let origin = case.join("origin");
                let destination = case.join("destination");
                let origin_raw = if near_boundary { 600i16 } else { 540i16 };
                let destination_raw = if near_boundary { 540i16 } else { 600i16 };
                let destination_shift = if near_boundary { 3600 } else { 7200 };
                for (mount, raw) in [(&origin, origin_raw), (&destination, destination_raw)] {
                    let device = mount.join("iPod_Control/Device");
                    std::fs::create_dir_all(&device).unwrap();
                    let mut prefs = vec![0u8; 2924];
                    prefs[0xb22..0xb24].copy_from_slice(&raw.to_le_bytes());
                    std::fs::write(device.join("Preferences"), prefs).unwrap();
                }
                let photos = destination.join("Photos");
                let mut existing = PhotoDb::create(Some(destination.clone()));
                existing.byte_order = order;
                existing.write_to_mountpoint().unwrap();
                let stage = photos.join(".rpodlib-photo-time-retry");
                std::fs::create_dir_all(&stage).unwrap();
                std::fs::write(stage.join("RECOVERY.TXT"), b"inspect").unwrap();
                let source = case.join("source.png");
                std::fs::write(&source, png).unwrap();
                let source_file = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&source)
                    .unwrap();
                source_file
                    .set_times(std::fs::FileTimes::new().set_modified(source_time(source_seconds)))
                    .unwrap();
                drop(source_file);
                let mut child = Command::new(&oracle)
                    .arg("photo_timestamp_custom")
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                write!(
                    child.stdin.take().unwrap(),
                    "{source_seconds} {destination_shift}"
                )
                .unwrap();
                let c_timestamp = child.wait_with_output().unwrap();
                assert!(c_timestamp.status.success());
                let expected: i64 = std::str::from_utf8(&c_timestamp.stdout)
                    .unwrap()
                    .parse()
                    .unwrap();
                if via_c {
                    let origin_c = std::ffi::CString::new(origin.to_str().unwrap()).unwrap();
                    let destination_c =
                        std::ffi::CString::new(destination.to_str().unwrap()).unwrap();
                    let source_c = std::ffi::CString::new(source.to_str().unwrap()).unwrap();
                    let album_name = std::ffi::CString::new("detached").unwrap();
                    let model_key = std::ffi::CString::new("ModelNumStr").unwrap();
                    let model_value = std::ffi::CString::new("MA623").unwrap();
                    // SAFETY: all handles, input buffers and C strings are live and freed once.
                    unsafe {
                        let initial_mount = if starts_unmounted {
                            std::ptr::null()
                        } else {
                            origin_c.as_ptr()
                        };
                        let db = crate::ffi::rpodlib_photodb_create(initial_mount);
                        let info = crate::ffi::rpodlib_flat_sysinfo_new();
                        assert!(!db.is_null() && !info.is_null());
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_set_byte_order(
                                db,
                                i32::from(order == crate::ByteOrder::Big)
                            ),
                            1
                        );
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_add_photo_from_file(
                                db,
                                source_c.as_ptr(),
                                -1,
                                0
                            ),
                            0
                        );
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_add_photo_from_data(
                                db,
                                png.as_ptr(),
                                png.len(),
                                -1,
                                0
                            ),
                            1
                        );
                        let file_before = crate::ffi::rpodlib_artwork_creation_date(
                            crate::ffi::rpodlib_photodb_photo_at(db, 0),
                        );
                        let memory_before = crate::ffi::rpodlib_artwork_creation_date(
                            crate::ffi::rpodlib_photodb_photo_at(db, 1),
                        );
                        assert_eq!(file_before + expected_delta, expected);
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_create_album(db, album_name.as_ptr(), -1),
                            1
                        );
                        for index in [0, 1, 0] {
                            assert_eq!(
                                crate::ffi::rpodlib_photodb_album_add_photo(db, 1, index, -1),
                                1
                            );
                        }
                        let album = crate::ffi::rpodlib_photodb_album_unlink(db, 1);
                        assert!(!album.is_null());
                        crate::ffi::rpodlib_flat_sysinfo_set(
                            info,
                            model_key.as_ptr(),
                            model_value.as_ptr(),
                        );
                        assert_eq!(crate::ffi::rpodlib_photodb_set_pending_sysinfo(db, info), 1);
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_set_mountpoint(db, destination_c.as_ptr()),
                            1
                        );
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
                            0
                        );
                        assert_eq!(crate::ffi::rpodlib_photodb_has_pending_sysinfo(db), 1);
                        assert_eq!(
                            crate::ffi::rpodlib_artwork_creation_date(
                                crate::ffi::rpodlib_photodb_photo_at(db, 0)
                            ),
                            file_before
                        );
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_owned_album_member_is_live(db, album, 0),
                            1
                        );
                        std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
                        std::fs::remove_dir(&stage).unwrap();
                        let collision = destination.join("iPod_Control/Device/preferences");
                        match std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&collision)
                        {
                            Ok(mut file) => {
                                file.write_all(&vec![0u8; 2924]).unwrap();
                                drop(file);
                                assert_eq!(
                                    crate::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
                                    0
                                );
                                assert_eq!(crate::ffi::rpodlib_photodb_has_pending_sysinfo(db), 1);
                                assert_eq!(
                                    crate::ffi::rpodlib_artwork_creation_date(
                                        crate::ffi::rpodlib_photodb_photo_at(db, 0)
                                    ),
                                    file_before
                                );
                                std::fs::remove_file(collision).unwrap();
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                            Err(error) => panic!("could not create preferences collision: {error}"),
                        }
                        let source_file = std::fs::OpenOptions::new()
                            .write(true)
                            .open(&source)
                            .unwrap();
                        source_file
                            .set_times(
                                std::fs::FileTimes::new()
                                    .set_modified(source_time(source_seconds + 1234)),
                            )
                            .unwrap();
                        drop(source_file);
                        #[cfg(windows)]
                        {
                            use std::os::windows::fs::OpenOptionsExt;
                            let lock = std::fs::OpenOptions::new()
                                .read(true)
                                .share_mode(1)
                                .open(photos.join("Photo Database"))
                                .unwrap();
                            assert_eq!(
                                crate::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
                                0
                            );
                            assert_eq!(crate::ffi::rpodlib_photodb_has_pending_sysinfo(db), 1);
                            assert_eq!(
                                crate::ffi::rpodlib_artwork_creation_date(
                                    crate::ffi::rpodlib_photodb_photo_at(db, 0)
                                ),
                                file_before
                            );
                            assert_eq!(
                                crate::ffi::rpodlib_photodb_owned_album_member_is_live(
                                    db, album, 0
                                ),
                                1
                            );
                            drop(lock);
                        }

                        #[cfg(windows)]
                        {
                            use std::os::windows::fs::OpenOptionsExt;
                            let path = destination.join("iPod_Control/Device/SysInfo");
                            std::fs::write(&path, b"ModelNumStr: MA146\n").unwrap();
                            let orphan = photos.join("Thumbs/F3004_49.ithmb");
                            std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
                            std::fs::write(&orphan, b"orphan").unwrap();
                            let orphan_lock = std::fs::OpenOptions::new()
                                .read(true)
                                .share_mode(3)
                                .open(&orphan)
                                .unwrap();
                            let lock = std::fs::OpenOptions::new()
                                .read(true)
                                .share_mode(3)
                                .open(path)
                                .unwrap();
                            assert_eq!(
                                crate::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
                                4
                            );
                            let error = crate::ffi::rpodlib_photodb_last_write_error(db);
                            assert!(!error.is_null());
                            let text = std::ffi::CStr::from_ptr(error).to_str().unwrap();
                            assert!(text.contains("F3004_49.ithmb") && text.contains("SysInfo"));
                            crate::ffi::rpodlib_string_free(error);
                            assert_eq!(crate::ffi::rpodlib_photodb_has_pending_sysinfo(db), 1);
                            assert_eq!(
                                crate::ffi::rpodlib_artwork_creation_date(
                                    crate::ffi::rpodlib_photodb_photo_at(db, 0)
                                ),
                                expected
                            );
                            assert_eq!(
                                crate::ffi::rpodlib_photodb_owned_album_member_is_live(
                                    db, album, 0
                                ),
                                1
                            );
                            drop(lock);
                            drop(orphan_lock);
                        }
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
                            1
                        );
                        assert_eq!(crate::ffi::rpodlib_photodb_has_pending_sysinfo(db), 0);
                        assert_eq!(
                            crate::ffi::rpodlib_artwork_creation_date(
                                crate::ffi::rpodlib_photodb_photo_at(db, 0)
                            ),
                            expected
                        );
                        assert_eq!(
                            crate::ffi::rpodlib_artwork_creation_date(
                                crate::ffi::rpodlib_photodb_photo_at(db, 1)
                            ),
                            memory_before + expected_delta
                        );
                        assert_eq!(crate::ffi::rpodlib_photodb_album_add(db, album, -1), 1);
                        assert_eq!(
                            crate::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
                            1
                        );
                        crate::ffi::rpodlib_flat_sysinfo_free(info);
                        crate::ffi::rpodlib_photodb_free(db);
                    }
                } else {
                    let initial_mount = if starts_unmounted {
                        None
                    } else {
                        Some(origin.clone())
                    };
                    let mut db = PhotoDb::create(initial_mount);
                    db.byte_order = order;
                    db.add_pending_photo(Thumb::new_from_file(&source), -1)
                        .unwrap();
                    db.add_pending_photo(Thumb::new_from_data(png), -1).unwrap();
                    // Cloning a pending photo to edit another field keeps its source time.
                    Arc::make_mut(&mut db.photos[0]).rating = 60;
                    db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
                    let mut independent = db.clone();
                    let file_before = db.photos[0].creation_date;
                    let memory_before = db.photos[1].creation_date;
                    assert_eq!(file_before + expected_delta, expected);
                    let mut detached = PhotoAlbum::new("detached");
                    detached.members.extend([
                        Arc::clone(&db.photos[0]),
                        Arc::clone(&db.photos[1]),
                        Arc::clone(&db.photos[0]),
                    ]);
                    let mut queue = PhotoDbSysInfoQueue::default();
                    queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
                        b"ModelNumStr: MA623\n",
                    )));
                    db.mountpoint = Some(destination.clone());
                    assert!(queue
                        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                        .is_err());
                    assert!(queue.is_pending());
                    assert!(db
                        .photos
                        .iter()
                        .all(|photo| photo.pending_photo_timestamp.is_some()));
                    assert_eq!(db.photos[0].creation_date, file_before);
                    assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
                    std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
                    std::fs::remove_dir(&stage).unwrap();
                    let collision = destination.join("iPod_Control/Device/preferences");
                    match std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&collision)
                    {
                        Ok(mut file) => {
                            file.write_all(&vec![0u8; 2924]).unwrap();
                            drop(file);
                            let error = queue
                                .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                                .unwrap_err();
                            assert!(error.to_string().contains("ambiguous Preferences names"));
                            assert!(queue.is_pending());
                            assert!(db
                                .photos
                                .iter()
                                .all(|photo| photo.pending_photo_timestamp.is_some()));
                            assert_eq!(db.photos[0].creation_date, file_before);
                            std::fs::remove_file(collision).unwrap();
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => panic!("could not create preferences collision: {error}"),
                    }
                    let source_file = std::fs::OpenOptions::new()
                        .write(true)
                        .open(&source)
                        .unwrap();
                    source_file
                        .set_times(
                            std::fs::FileTimes::new()
                                .set_modified(source_time(source_seconds + 1234)),
                        )
                        .unwrap();
                    drop(source_file);
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::OpenOptionsExt;
                        let lock = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(1)
                            .open(photos.join("Photo Database"))
                            .unwrap();
                        assert!(queue
                            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                            .is_err());
                        assert!(queue.is_pending());
                        assert!(db
                            .photos
                            .iter()
                            .all(|photo| photo.pending_photo_timestamp.is_some()));
                        assert_eq!(db.photos[0].creation_date, file_before);
                        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
                        drop(lock);
                    }

                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::OpenOptionsExt;
                        let path = destination.join("iPod_Control/Device/SysInfo");
                        std::fs::write(&path, b"ModelNumStr: MA146\n").unwrap();
                        let orphan = photos.join("Thumbs/F3004_49.ithmb");
                        std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
                        std::fs::write(&orphan, b"orphan").unwrap();
                        let orphan_lock = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(3)
                            .open(&orphan)
                            .unwrap();
                        let lock = std::fs::OpenOptions::new()
                            .read(true)
                            .share_mode(3)
                            .open(path)
                            .unwrap();
                        let status = queue
                            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                            .unwrap();
                        match status.database {
                            PhotoDbWriteStatus::CommittedWithCleanupError(error) => {
                                assert!(error.to_string().contains("F3004_49.ithmb"))
                            }
                            PhotoDbWriteStatus::Complete => {
                                panic!("expected thumbnail cleanup failure")
                            }
                        }
                        assert!(status.sysinfo_error.is_some() && queue.is_pending());
                        assert_eq!(db.photos[0].creation_date, expected);
                        assert!(db
                            .photos
                            .iter()
                            .all(|photo| photo.pending_photo_timestamp.is_none()));
                        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
                        drop(lock);
                        drop(orphan_lock);
                    }
                    let status = queue
                        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                        .unwrap();
                    assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
                    assert!(status.sysinfo_error.is_none() && !queue.is_pending());
                    assert_eq!(db.photos[0].creation_date, expected);
                    assert_eq!(db.photos[1].creation_date, memory_before + expected_delta);
                    assert!(db
                        .photos
                        .iter()
                        .all(|photo| photo.pending_photo_timestamp.is_none()));
                    assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
                    assert_eq!(db.try_add_album(detached, -1).unwrap(), 1);
                    db.write_to_mountpoint().unwrap();
                    // The cloned database still has pending source times even
                    // though the first copy committed on a different device.
                    assert_eq!(independent.photos[0].creation_date, file_before);
                    assert!(independent
                        .photos
                        .iter()
                        .all(|photo| photo.pending_photo_timestamp.is_some()));
                    independent.mountpoint = Some(origin.clone());
                    let mut other_queue = PhotoDbSysInfoQueue::default();
                    other_queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
                        b"ModelNumStr: MA623\n",
                    )));
                    if near_boundary || lower_boundary {
                        let error = other_queue
                            .write_to_mountpoint(&mut independent, &mut [])
                            .unwrap_err();
                        assert!(error
                            .to_string()
                            .contains("photo timestamp is out of range"));
                        assert!(other_queue.is_pending());
                        assert!(independent
                            .photos
                            .iter()
                            .all(|photo| photo.pending_photo_timestamp.is_some()));
                        let mut prefs = vec![0u8; 2924];
                        prefs[0xb22..0xb24].copy_from_slice(
                            &(if lower_boundary { 600i16 } else { 540i16 }).to_le_bytes(),
                        );
                        std::fs::write(origin.join("iPod_Control/Device/Preferences"), prefs)
                            .unwrap();
                    }
                    let other = other_queue
                        .write_to_mountpoint(&mut independent, &mut [])
                        .unwrap();
                    assert!(matches!(other.database, PhotoDbWriteStatus::Complete));
                    assert!(other.sysinfo_error.is_none() && !other_queue.is_pending());
                    let mut child = Command::new(&oracle)
                        .arg("photo_timestamp_custom")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    write!(
                        child.stdin.take().unwrap(),
                        "{source_seconds} {}",
                        if lower_boundary { 7200 } else { 3600 }
                    )
                    .unwrap();
                    let expected_origin = child.wait_with_output().unwrap();
                    assert!(expected_origin.status.success());
                    assert_eq!(
                        independent.photos[0].creation_date.to_string().as_bytes(),
                        expected_origin.stdout
                    );
                    let expected_memory_origin = memory_before
                        + if near_boundary {
                            -3600
                        } else if starts_unmounted || lower_boundary {
                            3600
                        } else {
                            0
                        };
                    assert_eq!(independent.photos[1].creation_date, expected_memory_origin);
                    assert!(independent
                        .photos
                        .iter()
                        .all(|photo| photo.pending_photo_timestamp.is_none()));
                    let original_loaded = PhotoDb::parse_from_mountpoint(&origin).unwrap();
                    assert_eq!(
                        original_loaded.photos[0].creation_date,
                        independent.photos[0].creation_date
                    );
                }
                let parsed = PhotoDb::parse_from_mountpoint(&destination).unwrap();
                assert_eq!(parsed.byte_order, order);
                assert_eq!(parsed.photos[0].creation_date, expected);
                assert_eq!(parsed.photo_albums[1].members.len(), 3);
                assert!(Arc::ptr_eq(
                    &parsed.photo_albums[1].members[0],
                    &parsed.photos[0]
                ));
                assert!(Arc::ptr_eq(
                    &parsed.photo_albums[1].members[1],
                    &parsed.photos[1]
                ));
                assert!(Arc::ptr_eq(
                    &parsed.photo_albums[1].members[2],
                    &parsed.photos[0]
                ));
                let thumbs = photos.join("Thumbs");
                assert!(!thumbs.join("F3004_49.ithmb").exists());
                for photo in &parsed.photos {
                    let item = photo
                        .thumbnail
                        .as_ref()
                        .unwrap()
                        .ipod_items()
                        .iter()
                        .find(|item| item.format_id == 3004)
                        .unwrap();
                    assert_eq!(item.size, 6160);
                    let bytes =
                        std::fs::read(thumbs.join(item.filename.strip_prefix(":Thumbs:").unwrap()))
                            .unwrap();
                    let slot = &bytes[item.offset as usize..item.offset as usize + 8192];
                    let mut child = Command::new(&oracle)
                        .arg("photo_padded_slot")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    child
                        .stdin
                        .take()
                        .unwrap()
                        .write_all(&slot[..6160])
                        .unwrap();
                    let expected_slot = child.wait_with_output().unwrap();
                    assert!(expected_slot.status.success());
                    assert_eq!(slot, expected_slot.stdout);
                }
                for entry in std::fs::read_dir(&thumbs).unwrap() {
                    std::fs::remove_file(entry.unwrap().path()).unwrap();
                }
                std::fs::remove_dir(thumbs).unwrap();
                std::fs::remove_file(photos.join("Photo Database")).unwrap();
                std::fs::remove_dir(photos).unwrap();
                if origin.join("Photos").exists() {
                    let origin_photos = origin.join("Photos");
                    let origin_thumbs = origin_photos.join("Thumbs");
                    for entry in std::fs::read_dir(&origin_thumbs).unwrap() {
                        std::fs::remove_file(entry.unwrap().path()).unwrap();
                    }
                    std::fs::remove_dir(origin_thumbs).unwrap();
                    std::fs::remove_file(origin_photos.join("Photo Database")).unwrap();
                    std::fs::remove_dir(origin_photos).unwrap();
                }
                for mount in [origin, destination] {
                    let device = mount.join("iPod_Control/Device");
                    if device.join("SysInfo").exists() {
                        std::fs::remove_file(device.join("SysInfo")).unwrap();
                    }
                    std::fs::remove_file(device.join("Preferences")).unwrap();
                    std::fs::remove_dir(device).unwrap();
                    std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
                    std::fs::remove_dir(mount).unwrap();
                }
                std::fs::remove_file(source).unwrap();
                std::fs::remove_dir(case).unwrap();
            }
        }
        std::fs::remove_file(oracle).unwrap();
        let object = root.join("oracle.obj");
        if object.exists() {
            std::fs::remove_file(object).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn rollover_installs_across_compacted_and_existing_files() {
        use crate::artwork::{IpodThumbItem, Thumb};
        for (suffix, order) in [
            ("le", crate::ByteOrder::Little),
            ("be", crate::ByteOrder::Big),
        ] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-multi-rollover-{}-{suffix}",
                std::process::id()
            ));
            let directory = root.join("Photos");
            let thumbs = directory.join("Thumbs");
            std::fs::create_dir_all(&thumbs).unwrap();
            let first = thumbs.join("F10_1.ithmb");
            let second = thumbs.join("F10_2.ithmb");
            std::fs::write(&first, b"AAAABBBBCCCC").unwrap();
            std::fs::write(&second, b"EEEEFFFF").unwrap();
            let photo = |filename: &str, offset| {
                Arc::new(Artwork {
                    thumbnail: Some(Thumb::Ipod {
                        items: vec![IpodThumbItem {
                            filename: filename.into(),
                            format_id: 10,
                            offset,
                            size: 4,
                            width: 2,
                            height: 1,
                            ..Default::default()
                        }],
                        rotation: 0,
                    }),
                    ..Default::default()
                })
            };
            let mut photos = vec![
                photo(":Thumbs:F10_5.ithmb", 0),
                photo(":Thumbs:F10_5.ithmb", 4),
                photo(":Thumbs:F10_2.ithmb", 0),
                photo(":Thumbs:F10_2.ithmb", 4),
            ];
            photos.extend((0..3).map(|i| photo(":Thumbs:F10_3.ithmb", i * 4)));
            photos.extend((0..3).map(|i| photo(":Thumbs:F10_4.ithmb", i * 4)));
            let mut files = vec![
                crate::artworkdb::GeneratedIthmb {
                    filename: ":Thumbs:F10_3.ithmb".into(),
                    bytes: b"DDDDGGGGHHHH".to_vec(),
                },
                crate::artworkdb::GeneratedIthmb {
                    filename: ":Thumbs:F10_4.ithmb".into(),
                    bytes: b"IIIIJJJJKKKK".to_vec(),
                },
            ];
            let mut compacted = [PhotoCompaction {
                source: first.clone(),
                filename: ":Thumbs:F10_5.ithmb".into(),
                size: 4,
                slots: vec![0, 8],
                tail: Vec::new(),
            }];
            let appends =
                plan_photo_appends(&thumbs, &mut photos, &mut files, &mut compacted, &[], 10)
                    .unwrap();
            assert_eq!(compacted[0].tail, vec![b"DDDD".to_vec()]);
            assert_eq!(appends.len(), 1);
            assert_eq!(appends[0].bytes, b"GGGG");
            assert_eq!(
                files
                    .iter()
                    .map(|file| file.bytes.as_slice())
                    .collect::<Vec<_>>(),
                vec![b"HHHHIIIIJJJJ".as_slice(), b"KKKK".as_slice()]
            );
            let mut db = PhotoDb::create(None::<&str>);
            db.byte_order = order;
            db.file_formats.push((10, 4));
            for (index, photo) in photos.iter_mut().enumerate() {
                Arc::make_mut(photo).id = 64 + index as u32;
                db.photo_albums[0].members.push(Arc::clone(photo));
            }
            db.photos = photos;
            let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
            assert!(install_photo_database(
                &directory,
                Some(&thumbs),
                &files,
                &compacted,
                &appends,
                &[],
                &db,
                &bytes
            )
            .unwrap()
            .is_none());
            assert!(!first.exists());
            let names = ["F10_5.ithmb", "F10_2.ithmb", "F10_3.ithmb", "F10_4.ithmb"];
            let contents: Vec<_> = names
                .iter()
                .flat_map(|name| std::fs::read(thumbs.join(name)).unwrap())
                .collect();
            assert_eq!(contents, b"AAAACCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKKKK");
            let parsed = crate::artworkdb::parse_photo_db(
                &std::fs::read(directory.join("Photo Database")).unwrap(),
            )
            .unwrap();
            assert_eq!(parsed.byte_order, order);
            for (photo, value) in parsed.photos.iter().zip([
                b"AAAA", b"CCCC", b"EEEE", b"FFFF", b"DDDD", b"GGGG", b"HHHH", b"IIII", b"JJJJ",
                b"KKKK",
            ]) {
                let item = &photo.thumbnail.as_ref().unwrap().ipod_items()[0];
                let content =
                    std::fs::read(thumbs.join(item.filename.strip_prefix(":Thumbs:").unwrap()))
                        .unwrap();
                assert_eq!(
                    &content[item.offset as usize..item.offset as usize + 4],
                    value
                );
            }
            for name in names {
                std::fs::remove_file(thumbs.join(name)).unwrap();
            }
            std::fs::remove_file(directory.join("Photo Database")).unwrap();
            std::fs::remove_dir(thumbs).unwrap();
            std::fs::remove_dir(directory).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
    }

    #[test]
    fn compacted_install_writes_live_slots_then_pending_slots() {
        use crate::artwork::{IpodThumbItem, Thumb};
        let root =
            std::env::temp_dir().join(format!("rpod-photo-compact-install-{}", std::process::id()));
        let directory = root.join("Photos");
        let thumbs = directory.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let source = thumbs.join("F10_1.ithmb");
        std::fs::write(&source, b"AAAABBBBCCCC").unwrap();
        let mut db = PhotoDb::create(None::<&str>);
        db.file_formats.push((10, 4));
        for (index, offset) in [0, 4, 8, 12].into_iter().enumerate() {
            let photo = Arc::new(Artwork {
                id: 64 + index as u32,
                thumbnail: Some(Thumb::Ipod {
                    items: vec![IpodThumbItem {
                        filename: ":Thumbs:F10_2.ithmb".into(),
                        format_id: 10,
                        offset,
                        size: 4,
                        width: 2,
                        height: 1,
                        ..Default::default()
                    }],
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let plans = [PhotoCompaction {
            source: source.clone(),
            filename: ":Thumbs:F10_2.ithmb".into(),
            size: 4,
            slots: vec![0, 8],
            tail: vec![b"DDDD".to_vec(), b"EEEE".to_vec()],
        }];
        assert!(install_photo_database(
            &directory,
            Some(&thumbs),
            &[],
            &plans,
            &[],
            &[],
            &db,
            &bytes
        )
        .unwrap()
        .is_none());
        let output = thumbs.join("F10_2.ithmb");
        assert_eq!(std::fs::read(&output).unwrap(), b"AAAACCCCDDDDEEEE");
        assert!(!source.exists());
        assert_eq!(
            crate::artworkdb::parse_photo_db(
                &std::fs::read(directory.join("Photo Database")).unwrap()
            )
            .unwrap()
            .photos
            .len(),
            4
        );
        std::fs::remove_file(output).unwrap();
        std::fs::remove_file(directory.join("Photo Database")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(directory).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn committed_install_reports_stage_cleanup_failure() {
        fn leave_unexpected_file(
            stage: &std::path::Path,
            backup: &std::path::Path,
            staged: &std::path::Path,
            snapshots: &[PathBuf],
            append_snapshots: &[PathBuf],
        ) -> Option<std::io::Error> {
            std::fs::write(stage.join("unexpected"), b"held").unwrap();
            cleanup_photo_stage(stage, backup, staged, snapshots, append_snapshots)
        }
        for existing in [false, true] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-stage-status-{}-{existing}",
                std::process::id()
            ));
            let photos = root.join("Photos");
            std::fs::create_dir_all(&photos).unwrap();
            let mut db = PhotoDb::create(None::<&str>);
            let target = photos.join("Photo Database");
            if existing {
                std::fs::write(&target, crate::artworkdb::serialize_photo_db(&db).unwrap())
                    .unwrap();
            }
            db.photo_albums[0].name = "Committed".into();
            let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
            let error = install_photo_database_with_stage_cleanup(
                &photos,
                None,
                &[],
                &[],
                &[],
                &[],
                &db,
                &bytes,
                leave_unexpected_file,
            )
            .unwrap()
            .expect("stage cleanup must be reported");
            assert!(error.to_string().contains("photo staging directory"));
            assert_eq!(std::fs::read(&target).unwrap(), bytes);
            let parsed = crate::artworkdb::parse_photo_db(&bytes).unwrap();
            assert_eq!(parsed.photo_albums[0].name, "Committed");
            let stage = std::fs::read_dir(&photos)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.is_dir())
                .unwrap();
            assert!(stage
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".rpodlib-photo-"));
            assert_eq!(std::fs::read(stage.join("unexpected")).unwrap(), b"held");
            let inspect = PhotoDb::create(Some(root.clone()));
            let entries = inspect.pending_recovery_entries().unwrap();
            assert_eq!(entries.len(), 1);
            let note = String::from_utf8(entries[0].read_note().unwrap().unwrap()).unwrap();
            assert!(note.as_bytes().ends_with(PHOTO_DB_RECOVERY_NOTE_END_MARKER));
            assert!(note.contains("PhotoDB commit: confirmed"));
            assert!(note.contains("Failure: \"staging cleanup failed:"));
            assert!(note.contains("photo staging directory"));
            assert!(note.contains("Database target state: regular file"));
            let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
            // SAFETY: the live handles own the snapshot and returned note buffer;
            // each allocation is released exactly once after checking its bytes.
            unsafe {
                let handle = crate::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
                assert!(!handle.is_null());
                let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
                assert!(!snapshot.is_null());
                let mut data = std::ptr::null_mut();
                let mut length = 0;
                assert_eq!(
                    crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                        snapshot,
                        0,
                        &mut data,
                        &mut length
                    ),
                    2
                );
                assert_eq!(std::slice::from_raw_parts(data, length), note.as_bytes());
                crate::ffi::rpodlib_photodb_bytes_free(data, length);
                crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
                crate::ffi::rpodlib_photodb_free(handle);
            }
            assert!(error.to_string().contains("recovery note:"));
            let mut retry = PhotoDb::parse_from_mountpoint(&root).unwrap();
            assert!(retry
                .write_to_mountpoint()
                .unwrap_err()
                .to_string()
                .contains("pending recovery entry"));
            std::fs::remove_file(stage.join("recovery.txt")).unwrap();
            std::fs::remove_file(stage.join("unexpected")).unwrap();
            std::fs::remove_dir(stage).unwrap();
            std::fs::remove_file(target).unwrap();
            std::fs::remove_dir(photos).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    #[allow(unsafe_code)]
    fn committed_install_reports_thumbnail_and_stage_cleanup_failures() {
        use std::os::windows::fs::OpenOptionsExt;
        fn leave_unexpected_file(
            stage: &std::path::Path,
            backup: &std::path::Path,
            staged: &std::path::Path,
            snapshots: &[PathBuf],
            append_snapshots: &[PathBuf],
        ) -> Option<std::io::Error> {
            std::fs::write(stage.join("unexpected"), b"held").unwrap();
            cleanup_photo_stage(stage, backup, staged, snapshots, append_snapshots)
        }
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-multiple-cleanup-{}",
            std::process::id()
        ));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let mut locked_paths = Vec::new();
        let mut locks = Vec::new();
        for index in 40..50 {
            let path = thumbs.join(format!("F10_{index}.ithmb"));
            std::fs::write(&path, b"orphan").unwrap();
            locks.push(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(3)
                    .open(&path)
                    .unwrap(),
            );
            locked_paths.push(path);
        }
        let mut format =
            crate::device::fallback_photo_formats(crate::IpodGeneration::Video1)[0].clone();
        format.format_id = 10;
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let error = install_photo_database_with_stage_cleanup(
            &photos,
            Some(&thumbs),
            &[],
            &[],
            &[],
            &[format],
            &db,
            &bytes,
            leave_unexpected_file,
        )
        .unwrap()
        .expect("cleanup failures must be reported");
        let text = error.to_string();
        assert!(text.contains("F10_40.ithmb"));
        assert!(text.contains("F10_47.ithmb"));
        assert!(text.contains("2 additional thumbnail cleanup failures"));
        assert!(text.contains("photo staging directory"));
        assert_eq!(std::fs::read(photos.join("Photo Database")).unwrap(), bytes);
        drop(locks);
        for path in locked_paths {
            std::fs::remove_file(path).unwrap();
        }
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        assert!(!text.contains("F10_48.ithmb"));
        let db_for_inspection = PhotoDb::create(Some(root.clone()));
        let entries = db_for_inspection.pending_recovery_entries().unwrap();
        let note = entries[0].read_note().unwrap().unwrap();
        let note_text = std::str::from_utf8(&note).unwrap();
        assert_eq!(
            note_text
                .matches("Thumbnail source cleanup: failed; reason:")
                .count(),
            10
        );
        assert!(note_text.contains("F10_48.ithmb") && note_text.contains("F10_49.ithmb"));
        assert_eq!(
            PhotoDbRecoveryNoteEnding::classify(&note),
            PhotoDbRecoveryNoteEnding::EndMarker
        );
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: handles and returned note buffer are valid and released once.
        unsafe {
            let handle = crate::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
            assert!(!snapshot.is_null());
            let mut data = std::ptr::null_mut();
            let mut length = 0;
            assert_eq!(
                crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                    snapshot,
                    0,
                    &mut data,
                    &mut length
                ),
                2
            );
            assert_eq!(std::slice::from_raw_parts(data, length), note);
            crate::ffi::rpodlib_photodb_bytes_free(data, length);
            crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
            crate::ffi::rpodlib_photodb_free(handle);
        }
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        let mut retry = PhotoDb::parse_from_mountpoint(&root).unwrap();
        let photo = Arc::new(Artwork {
            thumbnail: Some(crate::artwork::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        retry.photos.push(Arc::clone(&photo));
        retry.photo_albums[0].members.push(Arc::clone(&photo));
        let mut detached = PhotoAlbum::new("detached");
        detached.members.extend([Arc::clone(&photo), photo]);
        let mut queue = PhotoDbSysInfoQueue::default();
        queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        assert!(queue
            .write_to_mountpoint(&mut retry, std::slice::from_mut(&mut detached))
            .is_err());
        assert!(queue.is_pending());
        assert!(detached
            .members
            .iter()
            .all(|member| Arc::ptr_eq(member, &retry.photos[0])));
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_file(stage.join("unexpected")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        let status = queue
            .write_to_mountpoint(&mut retry, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        assert!(detached
            .members
            .iter()
            .all(|member| Arc::ptr_eq(member, &retry.photos[0])));
        assert_eq!(retry.try_add_album(detached, -1).unwrap(), 1);
        retry.write_to_mountpoint().unwrap();
        let parsed = PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(parsed.photo_albums[1].members.len(), 2);
        assert!(parsed.photo_albums[1]
            .members
            .iter()
            .all(|member| Arc::ptr_eq(member, &parsed.photos[0])));
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_file(photos.join("Photo Database")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn sysinfo_install_restores_or_retains_backup_on_rename_failure() {
        fn fail_install(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
            if from.file_name().and_then(|name| name.to_str()) == Some("new") {
                Err(std::io::Error::other("injected SysInfo install failure"))
            } else {
                std::fs::rename(from, to)
            }
        }
        fn fail_restore(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
            match from.file_name().and_then(|name| name.to_str()) {
                Some("new") => Err(std::io::Error::other("injected SysInfo install failure")),
                Some("previous") => Err(std::io::Error::other("injected SysInfo restore failure")),
                _ => std::fs::rename(from, to),
            }
        }
        for (suffix, rename) in [
            ("restored", fail_install as PhotoRename),
            ("uncertain", fail_restore as PhotoRename),
        ] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-sysinfo-rollback-{}-{suffix}",
                std::process::id()
            ));
            let device = root.join("iPod_Control/Device");
            std::fs::create_dir_all(&device).unwrap();
            let target = device.join("SysInfo");
            std::fs::write(&target, b"ModelNumStr: MA146\n").unwrap();
            let info = crate::device::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
            let error = write_photo_sysinfo_with_operations(
                &root,
                &info,
                rename,
                cleanup_photo_sysinfo_stage,
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("injected SysInfo install failure"));
            if suffix == "restored" {
                assert_eq!(std::fs::read(&target).unwrap(), b"ModelNumStr: MA146\n");
                assert_eq!(std::fs::read_dir(&device).unwrap().count(), 1);
                std::fs::remove_file(target).unwrap();
            } else {
                assert!(error.contains("rollback failed"));
                assert!(error.contains("recovery.txt"));
                assert!(!target.exists());
                let stage = std::fs::read_dir(&device)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                assert_eq!(
                    std::fs::read(stage.join("previous")).unwrap(),
                    b"ModelNumStr: MA146\n"
                );
                assert_eq!(
                    crate::device::FlatSysInfo::from_bytes(
                        &std::fs::read(stage.join("new")).unwrap()
                    )
                    .get("ModelNumStr"),
                    Some("MA623")
                );
                let note = std::fs::read_to_string(stage.join("recovery.txt")).unwrap();
                assert!(note.contains("Failure:"));
                assert!(note.contains("injected SysInfo install failure"));
                assert!(note.contains("injected SysInfo restore failure"));
                assert!(note.contains("SysInfo target state: missing"));
                assert!(note.contains("Previous SysInfo state: regular file"));
                let mut db = PhotoDb::create(Some(root.clone()));
                let entries = db.pending_recovery_entries().unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0].kind, PhotoDbRecoveryKind::SysInfo);
                assert_eq!(entries[0].path.file_name(), stage.file_name());
                let mut queue = PhotoDbSysInfoQueue::default();
                queue.set(Some(&info));
                let blocked = queue
                    .write_to_mountpoint(&mut db, &mut [])
                    .unwrap_err()
                    .to_string();
                assert!(blocked.contains("pending recovery entry"));
                assert!(blocked.contains(stage.file_name().unwrap().to_str().unwrap()));
                assert!(queue.is_pending());
                assert!(!root.join("Photos").exists());
                assert!(write_photo_sysinfo(&root, &info)
                    .unwrap_err()
                    .to_string()
                    .contains("pending recovery entry"));
                // Simulate inspection and restoring the retained previous file.
                std::fs::copy(stage.join("previous"), &target).unwrap();
                for name in ["previous", "new", "recovery.txt"] {
                    std::fs::remove_file(stage.join(name)).unwrap();
                }
                std::fs::remove_dir(stage).unwrap();
                let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
                assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
                assert!(status.sysinfo_error.is_none() && !queue.is_pending());
                assert_eq!(
                    crate::device::FlatSysInfo::read(&root)
                        .unwrap()
                        .get("ModelNumStr"),
                    Some("MA623")
                );
                std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
                std::fs::remove_dir(root.join("Photos")).unwrap();
                std::fs::remove_file(target).unwrap();
            }
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(root.join("iPod_Control")).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
    }

    fn install_sysinfo_with_cleanup_failure(
        mountpoint: &std::path::Path,
        info: &crate::device::FlatSysInfo,
    ) -> crate::Result<Option<crate::Error>> {
        write_photo_sysinfo_with_operations(
            mountpoint,
            info,
            |from, to| std::fs::rename(from, to),
            |stage, backup, staged| {
                std::fs::write(stage.join("unexpected"), b"held").unwrap();
                cleanup_photo_sysinfo_stage(stage, backup, staged)
            },
        )
    }

    #[test]
    #[allow(unsafe_code)]
    fn sysinfo_cleanup_failure_reports_that_sysinfo_committed() {
        for existing in [false, true] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-sysinfo-cleanup-{}-{existing}",
                std::process::id()
            ));
            let device = root.join("iPod_Control/Device");
            std::fs::create_dir_all(&device).unwrap();
            let target = device.join("SysInfo");
            if existing {
                std::fs::write(&target, b"ModelNumStr: MA146\n").unwrap();
            }
            let info = crate::device::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
            let mut db = PhotoDb::create(Some(root.clone()));
            let photo = Arc::new(Artwork {
                thumbnail: Some(crate::artwork::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(Arc::clone(&photo));
            let mut detached = PhotoAlbum::new("detached");
            detached.members.extend([Arc::clone(&photo), photo]);
            let mut queue = PhotoDbSysInfoQueue::default();
            queue.set(Some(&info));
            let status = queue
                .write_with_sysinfo_installer(
                    &mut db,
                    std::slice::from_mut(&mut detached),
                    install_sysinfo_with_cleanup_failure,
                )
                .unwrap();
            assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
            assert!(status.sysinfo_committed && !queue.is_pending());
            let error = status.sysinfo_error.unwrap().to_string();
            assert!(error.contains("SysInfo committed but cleanup failed"));
            assert!(error.contains("SysInfo staging directory"));
            assert_eq!(std::fs::read(&target).unwrap(), info.to_bytes());
            assert!(root.join("Photos/Photo Database").is_file());
            assert!(detached
                .members
                .iter()
                .all(|member| Arc::ptr_eq(member, &db.photos[0])));
            let entries = db.pending_recovery_entries().unwrap();
            assert_eq!(entries.len(), 1);
            let stage = &entries[0].path;
            assert_eq!(std::fs::read(stage.join("unexpected")).unwrap(), b"held");
            let note = String::from_utf8(entries[0].read_note().unwrap().unwrap()).unwrap();
            assert!(note.contains("SysInfo commit: confirmed"));
            assert!(note.contains("Failure: \"SysInfo cleanup failed:"));
            assert!(note.contains("SysInfo staging directory"));
            assert!(note.contains("SysInfo target state: regular file"));
            assert_eq!(
                PhotoDbRecoveryNoteEnding::classify(note.as_bytes()),
                PhotoDbRecoveryNoteEnding::EndMarker
            );
            let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
            // SAFETY: handles and returned note buffer are valid and each is freed once.
            unsafe {
                let handle = crate::ffi::rpodlib_photodb_create(mount.as_ptr());
                assert!(!handle.is_null());
                let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
                assert!(!snapshot.is_null());
                let mut data = std::ptr::null_mut();
                let mut length = 0;
                assert_eq!(
                    crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                        snapshot,
                        0,
                        &mut data,
                        &mut length
                    ),
                    2
                );
                assert_eq!(std::slice::from_raw_parts(data, length), note.as_bytes());
                assert_eq!(
                    crate::ffi::rpodlib_photodb_recovery_note_ending(data, length),
                    2
                );
                crate::ffi::rpodlib_photodb_bytes_free(data, length);
                crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
                crate::ffi::rpodlib_photodb_free(handle);
            }
            assert!(error.contains("recovery note:"));
            assert!(queue
                .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                .unwrap_err()
                .to_string()
                .contains("pending recovery entry"));
            assert!(!queue.is_pending());
            assert!(detached
                .members
                .iter()
                .all(|member| Arc::ptr_eq(member, &db.photos[0])));
            std::fs::remove_file(stage.join("recovery.txt")).unwrap();
            std::fs::remove_file(stage.join("unexpected")).unwrap();
            std::fs::remove_dir(stage).unwrap();
            let updated = b"ModelNumStr: MA623\nTestKey: after-cleanup\n";
            std::fs::write(&target, updated).unwrap();
            let status = queue
                .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                .unwrap();
            assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
            assert!(!status.sysinfo_committed && status.sysinfo_error.is_none());
            assert_eq!(std::fs::read(&target).unwrap(), updated);
            assert!(detached
                .members
                .iter()
                .all(|member| Arc::ptr_eq(member, &db.photos[0])));
            assert_eq!(db.try_add_album(detached, -1).unwrap(), 1);
            db.write_to_mountpoint().unwrap();
            let parsed = PhotoDb::parse_from_mountpoint(&root).unwrap();
            assert_eq!(parsed.photo_albums[1].members.len(), 2);
            assert!(parsed.photo_albums[1]
                .members
                .iter()
                .all(|member| Arc::ptr_eq(member, &parsed.photos[0])));
            std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
            std::fs::remove_dir(root.join("Photos")).unwrap();
            std::fs::remove_file(target).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(root.join("iPod_Control")).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
    }

    #[test]
    fn uncertain_database_rollback_retains_generated_files_and_append_snapshots() {
        fn fail_install_and_lose_backup(
            from: &std::path::Path,
            to: &std::path::Path,
        ) -> std::io::Result<()> {
            match from.file_name().and_then(|name| name.to_str()) {
                Some("new") => Err(std::io::Error::other("injected install failure")),
                Some("previous") => {
                    std::fs::remove_file(from)?;
                    Err(std::io::Error::other("injected restore failure"))
                }
                _ => std::fs::rename(from, to),
            }
        }
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-uncertain-rollback-{}",
            std::process::id()
        ));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        std::fs::write(photos.join("Photo Database"), &bytes).unwrap();
        let source = thumbs.join("F10_1.ithmb");
        std::fs::write(&source, b"base").unwrap();
        let second_source = thumbs.join("F10_3.ithmb");
        std::fs::write(&second_source, b"next").unwrap();
        let generated = [crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_2.ithmb".into(),
            bytes: b"generated".to_vec(),
        }];
        let appended = [
            PhotoAppend {
                source: source.clone(),
                original_len: 4,
                bytes: b"xyz".to_vec(),
            },
            PhotoAppend {
                source: second_source.clone(),
                original_len: 4,
                bytes: b"abc".to_vec(),
            },
        ];
        let error = install_photo_database_with_operations(
            &photos,
            Some(&thumbs),
            &generated,
            &[],
            &appended,
            &[],
            &db,
            &bytes,
            cleanup_photo_stage,
            fail_install_and_lose_backup,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("rollback failed"));
        assert!(error.contains("recovery files retained"));
        assert!(error.contains("recovery note:"));
        assert!(error.contains("recovery.txt"));
        assert!(!photos.join("Photo Database").exists());
        assert_eq!(std::fs::read(&source).unwrap(), b"basexyz");
        assert_eq!(std::fs::read(&second_source).unwrap(), b"nextabc");
        assert_eq!(
            std::fs::read(thumbs.join("F10_2.ithmb")).unwrap(),
            b"generated"
        );
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        assert!(error.contains(&stage.join("recovery.txt").display().to_string()));
        let parse_error = PhotoDb::parse_from_mountpoint(&root)
            .unwrap_err()
            .to_string();
        assert!(parse_error.contains("pending recovery entry"));
        let mut retry = PhotoDb::create(Some(root.clone()));
        let entries = retry.pending_recovery_entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].kind, PhotoDbRecoveryKind::PhotoDatabase);
        assert_eq!(entries[0].path.file_name(), stage.file_name());
        let retry_error = retry
            .write_to_mountpoint_with_status()
            .unwrap_err()
            .to_string();
        assert!(retry_error.contains(stage.file_name().unwrap().to_str().unwrap()));
        assert_eq!(std::fs::read(&source).unwrap(), b"basexyz");
        assert_eq!(std::fs::read(&second_source).unwrap(), b"nextabc");
        assert_eq!(std::fs::read(stage.join("append-0")).unwrap(), b"base");
        assert_eq!(std::fs::read(stage.join("append-1")).unwrap(), b"next");
        assert_eq!(std::fs::read(stage.join("new")).unwrap(), bytes);
        let note = std::fs::read_to_string(stage.join("recovery.txt")).unwrap();
        assert!(note.contains("Failure:"));
        assert!(note.contains("injected install failure"));
        assert!(note.contains("injected restore failure"));
        assert!(note.contains("Database target state: missing"));
        assert!(note.contains("Previous database state: missing"));
        assert!(note.contains(&format!(
            "Staged database state: regular file, {} bytes",
            bytes.len()
        )));
        assert!(note.contains(&format!("Append snapshot \"append-0\": {source:?}")));
        assert!(note.contains(&format!("Append snapshot \"append-1\": {second_source:?}")));
        assert!(note.contains(&format!(
            "Generated thumbnail {:?}; cleanup: not attempted",
            thumbs.join("F10_2.ithmb")
        )));
        assert_eq!(
            note.matches("append attempted: yes; rollback: not attempted")
                .count(),
            2
        );
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_file(stage.join("append-0")).unwrap();
        std::fs::remove_file(stage.join("append-1")).unwrap();
        std::fs::remove_file(stage.join("new")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(second_source).unwrap();
        std::fs::remove_file(thumbs.join("F10_2.ithmb")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn recovery_note_ending_checks_only_exact_suffixes() {
        use PhotoDbRecoveryNoteEnding::{EndMarker, NoEndMarker, Truncated};
        assert_eq!(PhotoDbRecoveryNoteEnding::classify(b""), NoEndMarker);
        assert_eq!(
            PhotoDbRecoveryNoteEnding::classify(b"legacy\0note"),
            NoEndMarker
        );
        assert_eq!(
            PhotoDbRecoveryNoteEnding::classify(PHOTO_DB_RECOVERY_NOTE_END_MARKER),
            EndMarker
        );
        let mut bytes = PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER.to_vec();
        assert_eq!(PhotoDbRecoveryNoteEnding::classify(&bytes), NoEndMarker);
        bytes.extend_from_slice(PHOTO_DB_RECOVERY_NOTE_END_MARKER);
        assert_eq!(PhotoDbRecoveryNoteEnding::classify(&bytes), Truncated);
        bytes.push(0);
        assert_eq!(PhotoDbRecoveryNoteEnding::classify(&bytes), NoEndMarker);
    }

    #[test]
    fn interrupted_note_is_identifiable_and_blocks_queued_retry() {
        use std::io::Write;
        let root =
            std::env::temp_dir().join(format!("rpod-photo-incomplete-note-{}", std::process::id()));
        let device = root.join("iPod_Control/Device");
        let stage = root.join("Photos/.rpodlib-photo-incomplete");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        let mut writer = PhotoRecoveryNoteWriter::create(&stage).unwrap();
        writeln!(
            writer,
            "PhotoDB recovery note; a missing end marker means this note may be incomplete."
        )
        .unwrap();
        writeln!(writer, "PhotoDB commit: not confirmed").unwrap();
        // Simulate interruption before finish; the partial note stays readable.
        drop(writer);
        let mut db = PhotoDb::create(Some(root.clone()));
        let entries = db.pending_recovery_entries().unwrap();
        let note = entries[0].read_note().unwrap().unwrap();
        assert!(!note.ends_with(PHOTO_DB_RECOVERY_NOTE_END_MARKER));
        assert_eq!(
            PhotoDbRecoveryNoteEnding::classify(&note),
            PhotoDbRecoveryNoteEnding::NoEndMarker
        );
        assert!(std::str::from_utf8(&note)
            .unwrap()
            .contains("may be incomplete"));
        let mut queue = PhotoDbSysInfoQueue::default();
        queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        assert!(queue.write_to_mountpoint(&mut db, &mut []).is_err());
        assert!(queue.is_pending());
        assert!(!root.join("Photos/Photo Database").exists());
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
        assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn large_recovery_note_is_bounded_and_readable_from_c() {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-large-note-{}", std::process::id()));
        let photos = root.join("Photos");
        let stage = photos.join(".rpodlib-photo-large");
        std::fs::create_dir_all(&stage).unwrap();
        let paths: Vec<PathBuf> = (0..20_000)
            .map(|index| PathBuf::from(format!("thumbnail-{index:05}-{}", "\u{e9}".repeat(40))))
            .collect();
        write_photo_recovery_manifest(
            &stage,
            &photos.join("Photo Database"),
            &paths,
            &[],
            &[],
            &[],
            &[],
            &[],
            &[],
            0,
            &[],
            true,
            "injected cleanup failure",
        )
        .unwrap();
        let entries = PhotoDb::create(Some(root.clone()))
            .pending_recovery_entries()
            .unwrap();
        assert_eq!(entries.len(), 1);
        let note = entries[0].read_note().unwrap().unwrap();
        assert!(note.len() <= PHOTO_DB_RECOVERY_NOTE_MAX_BYTES);
        assert!(note.ends_with(PHOTO_DB_RECOVERY_NOTE_END_MARKER));
        assert_eq!(
            PhotoDbRecoveryNoteEnding::classify(&note),
            PhotoDbRecoveryNoteEnding::Truncated
        );
        assert!(note
            .windows(PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER.len())
            .any(|window| window == PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER));
        assert!(std::str::from_utf8(&note)
            .unwrap()
            .contains("PhotoDB commit: confirmed"));
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: handles and output buffer are valid and each is released once.
        unsafe {
            let handle = crate::ffi::rpodlib_photodb_create(mount.as_ptr());
            assert!(!handle.is_null());
            let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
            assert!(!snapshot.is_null());
            let mut data = std::ptr::null_mut();
            let mut length = 0;
            assert_eq!(
                crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                    snapshot,
                    0,
                    &mut data,
                    &mut length
                ),
                2
            );
            assert_eq!(std::slice::from_raw_parts(data, length), note);
            crate::ffi::rpodlib_photodb_bytes_free(data, length);
            crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
            crate::ffi::rpodlib_photodb_free(handle);
        }
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn large_source_recovery_note_remains_bounded_and_readable() {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-source-note-limit-{}",
            std::process::id()
        ));
        let stage = root.join("Photos/.rpodlib-photo-many-sources");
        std::fs::create_dir_all(&stage).unwrap();
        let sources: Vec<_> = (0..10_000)
            .map(|index| root.join(format!("source-{index:05}-{}", "x".repeat(150))))
            .collect();
        let snapshots: Vec<_> = (0..sources.len())
            .map(|index| stage.join(format!("thumb-{index:05}")))
            .collect();
        write_photo_recovery_manifest(
            &stage,
            &root.join("Photos/Photo Database"),
            &[],
            &[],
            &sources,
            &snapshots,
            &[],
            &[],
            &[],
            0,
            &[],
            false,
            "injected failure",
        )
        .unwrap();
        let db = PhotoDb::create(Some(root.clone()));
        let entries = db.pending_recovery_entries().unwrap();
        assert_eq!(entries.len(), 1);
        let note = entries[0].read_note().unwrap().unwrap();
        assert!(note.len() <= PHOTO_DB_RECOVERY_NOTE_MAX_BYTES);
        assert_eq!(
            PhotoDbRecoveryNoteEnding::classify(&note),
            PhotoDbRecoveryNoteEnding::Truncated
        );
        let text = std::str::from_utf8(&note).unwrap();
        assert!(text.contains("source-00000"));
        assert!(!text.contains("source-09999"));
        assert!(text.contains("injected failure"));
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: all handles are live and returned allocations are released once.
        unsafe {
            let handle = crate::ffi::rpodlib_photodb_create(mount.as_ptr());
            assert!(!handle.is_null());
            let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
            assert!(!snapshot.is_null());
            let mut data = std::ptr::null_mut();
            let mut length = 0;
            assert_eq!(
                crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                    snapshot,
                    0,
                    &mut data,
                    &mut length
                ),
                2
            );
            assert_eq!(
                crate::ffi::rpodlib_photodb_recovery_note_ending(data, length),
                3
            );
            assert_eq!(std::slice::from_raw_parts(data, length), note);
            crate::ffi::rpodlib_photodb_bytes_free(data, length);
            crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
            crate::ffi::rpodlib_photodb_free(handle);
        }
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn recovery_note_records_source_cleanup_outcomes_and_escapes_reasons() {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-note-source-cleanup-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let sources = [
            root.join("one.ithmb"),
            root.join("two.ithmb"),
            root.join("three.ithmb"),
        ];
        let snapshots = [
            root.join("thumb-0"),
            root.join("thumb-1"),
            root.join("thumb-2"),
        ];
        let outcomes = [
            PhotoSourceCleanup::Removed,
            PhotoSourceCleanup::Failed("locked\ninjected".into()),
            PhotoSourceCleanup::NotAttempted,
        ];
        write_photo_recovery_manifest(
            &root,
            &root.join("Photo Database"),
            &[],
            &[],
            &sources,
            &snapshots,
            &outcomes,
            &[],
            &[],
            0,
            &[],
            true,
            "cleanup failure",
        )
        .unwrap();
        let note = std::fs::read_to_string(root.join("recovery.txt")).unwrap();
        assert!(note.contains("Thumbnail source cleanup: removed"));
        assert!(note.contains("Thumbnail source cleanup: failed; reason: \"locked\\ninjected\""));
        assert!(!note.contains("locked\ninjected"));
        assert!(note.contains("Thumbnail source cleanup: not attempted"));
        assert_eq!(note.matches("Thumbnail source state: missing").count(), 3);
        std::fs::remove_file(root.join("recovery.txt")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn recovery_note_distinguishes_attempted_appends() {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-note-attempts-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let appends = [
            PhotoAppend {
                source: PathBuf::from("first"),
                original_len: 4,
                bytes: vec![0; 3],
            },
            PhotoAppend {
                source: PathBuf::from("second"),
                original_len: 7,
                bytes: vec![0; 2],
            },
        ];
        let snapshots = [root.join("append-0"), root.join("append-1")];
        write_photo_recovery_manifest(
            &root,
            &root.join("Photo Database"),
            &[],
            &[],
            &[],
            &[],
            &[],
            &appends,
            &snapshots,
            1,
            &[
                PhotoAppendRollback::Failed("failure\ninjected line".into()),
                PhotoAppendRollback::NotAttempted,
            ],
            false,
            "primary\ninjected failure",
        )
        .unwrap();
        let note = std::fs::read_to_string(root.join("recovery.txt")).unwrap();
        assert!(note.contains("Append snapshot \"append-0\": \"first\"; original length: 4; planned append length: 3; append attempted: yes; rollback: failed or uncertain"));
        assert!(note.contains("Append snapshot \"append-1\": \"second\"; original length: 7; planned append length: 2; append attempted: no; rollback: not attempted"));
        assert!(note.contains("Failure: \"primary\\ninjected failure\""));
        assert!(!note.contains("primary\ninjected failure"));
        assert!(note.contains("reason: \"failure\\ninjected line\""));
        assert!(!note.contains("failure\ninjected line"));
        std::fs::remove_file(root.join("recovery.txt")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn mixed_append_rollback_is_recorded_and_can_be_retried() {
        fn corrupt_first_append_on_rename(
            from: &std::path::Path,
            _: &std::path::Path,
        ) -> std::io::Result<()> {
            let thumbs = from.parent().unwrap().join("Thumbs");
            std::fs::write(thumbs.join("F10_1.ithmb"), b"basebad")?;
            // Simulate a generated path becoming unremovable before cleanup.
            let blocked = thumbs.join("F10_3.ithmb");
            std::fs::remove_file(&blocked)?;
            std::fs::create_dir(&blocked)?;
            Err(std::io::Error::other("injected installation failure"))
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-mixed-rollback-{}", std::process::id()));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let database = photos.join("Photo Database");
        std::fs::write(&database, &bytes).unwrap();
        let first = thumbs.join("F10_1.ithmb");
        let second = thumbs.join("F10_2.ithmb");
        std::fs::write(&first, b"base").unwrap();
        std::fs::write(&second, b"next").unwrap();
        let appends = [
            PhotoAppend {
                source: first.clone(),
                original_len: 4,
                bytes: b"xyz".to_vec(),
            },
            PhotoAppend {
                source: second.clone(),
                original_len: 4,
                bytes: b"abc".to_vec(),
            },
        ];
        let generated = [
            crate::artworkdb::GeneratedIthmb {
                filename: ":Thumbs:F10_3.ithmb".into(),
                bytes: b"generated-3".to_vec(),
            },
            crate::artworkdb::GeneratedIthmb {
                filename: ":Thumbs:F10_4.ithmb".into(),
                bytes: b"generated-4".to_vec(),
            },
        ];
        let error = install_photo_database_with_operations(
            &photos,
            Some(&thumbs),
            &generated,
            &[],
            &appends,
            &[],
            &db,
            &bytes,
            cleanup_photo_stage,
            corrupt_first_append_on_rename,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("could not roll back thumbnail"));
        assert!(error.contains("could not remove generated thumbnail"));
        assert!(error.contains("recovery note:"));
        assert_eq!(std::fs::read(&database).unwrap(), bytes);
        assert_eq!(std::fs::read(&first).unwrap(), b"basebad");
        assert_eq!(std::fs::read(&second).unwrap(), b"next");
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        let note = std::fs::read_to_string(stage.join("recovery.txt")).unwrap();
        let inspected = PhotoDb::parse_from_mountpoint(&root).unwrap();
        let recovery = inspected.pending_recovery_entries().unwrap();
        assert_eq!(recovery.len(), 1);
        assert_eq!(recovery[0].kind, PhotoDbRecoveryKind::PhotoDatabase);
        assert_eq!(recovery[0].read_note().unwrap().unwrap(), note.as_bytes());
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: all handles are live, outputs are distinct, and returned
        // buffers and snapshots are released exactly once.
        unsafe {
            let handle = crate::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
            assert!(!snapshot.is_null());
            assert_eq!(
                crate::ffi::rpodlib_photodb_recovery_entries_count(snapshot),
                1
            );
            let mut data = std::ptr::null_mut();
            let mut length = 0usize;
            assert_eq!(
                crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                    snapshot,
                    0,
                    &mut data,
                    &mut length
                ),
                2
            );
            crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
            crate::ffi::rpodlib_photodb_free(handle);
            assert_eq!(std::slice::from_raw_parts(data, length), note.as_bytes());
            crate::ffi::rpodlib_photodb_bytes_free(data, length);
        }
        assert!(note.contains(&format!(
            "Database target state: regular file, {} bytes",
            bytes.len()
        )));
        assert!(note.contains("Previous database state: missing"));
        assert!(note.contains(&format!("Append snapshot \"append-0\": {first:?}; original length: 4; planned append length: 3; append attempted: yes; rollback: failed or uncertain")));
        assert!(note.contains(&format!("Append snapshot \"append-1\": {second:?}; original length: 4; planned append length: 3; append attempted: yes; rollback: restored")));
        let blocked = thumbs.join("F10_3.ithmb");
        let removed = thumbs.join("F10_4.ithmb");
        assert!(blocked.is_dir());
        assert!(!removed.exists());
        assert!(note.contains(&format!(
            "Generated thumbnail {blocked:?}; cleanup: failed or uncertain"
        )));
        assert!(note.contains("generated path is no longer a regular file"));
        assert!(note.contains("appended thumbnail changed"));
        assert!(note.contains(&format!(
            "Generated thumbnail {removed:?}; cleanup: removed or already absent"
        )));
        std::fs::remove_dir(&blocked).unwrap();
        // Simulate manual inspection and restoration of the changed file.
        assert_eq!(std::fs::read(stage.join("append-0")).unwrap(), b"base");
        std::fs::copy(stage.join("append-0"), &first).unwrap();
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_file(stage.join("append-0")).unwrap();
        std::fs::remove_file(stage.join("append-1")).unwrap();
        std::fs::remove_file(stage.join("new")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        assert!(inspected.pending_recovery_entries().unwrap().is_empty());
        assert!(install_photo_database(
            &photos,
            Some(&thumbs),
            &generated,
            &[],
            &appends,
            &[],
            &db,
            &bytes
        )
        .unwrap()
        .is_none());
        assert_eq!(std::fs::read(first.clone()).unwrap(), b"basexyz");
        assert_eq!(std::fs::read(second.clone()).unwrap(), b"nextabc");
        assert_eq!(std::fs::read(&blocked).unwrap(), b"generated-3");
        assert_eq!(std::fs::read(&removed).unwrap(), b"generated-4");
        std::fs::remove_file(blocked).unwrap();
        std::fs::remove_file(removed).unwrap();
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second).unwrap();
        std::fs::remove_file(database).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn generated_cleanup_checks_complete_and_partial_output() {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-generated-prefix-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let output = root.join("output");
        let snapshot = root.join("snapshot");
        std::fs::write(&snapshot, b"AAAABBBBCCCC").unwrap();
        let files = [crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_1.ithmb".into(),
            bytes: b"abcdefgh".to_vec(),
        }];
        let plans = [PhotoCompaction {
            source: root.join("original"),
            filename: ":Thumbs:F10_2.ithmb".into(),
            size: 4,
            slots: vec![8, 0],
            tail: vec![b"DEFG".to_vec()],
        }];
        for (contents, expected) in [
            (b"".as_slice(), true),
            (b"abc", true),
            (b"abcdefgh", true),
            (b"abcx", false),
            (b"abcdefghi", false),
        ] {
            std::fs::write(&output, contents).unwrap();
            assert_eq!(
                photo_created_matches(&output, 0, &files, &plans, std::slice::from_ref(&snapshot))
                    .unwrap(),
                expected
            );
        }
        for (contents, expected) in [
            (b"".as_slice(), true),
            (b"CCC", true),
            (b"CCCCAAAA", true),
            (b"CCCCAAAADEFG", true),
            (b"CCCCAAAX", false),
            (b"CCCCAAAADEFGX", false),
        ] {
            std::fs::write(&output, contents).unwrap();
            assert_eq!(
                photo_created_matches(&output, 1, &files, &plans, std::slice::from_ref(&snapshot))
                    .unwrap(),
                expected
            );
        }
        std::fs::remove_file(output).unwrap();
        std::fs::remove_file(snapshot).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn failed_install_retains_changed_generated_and_compacted_files() {
        fn replace_outputs(from: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
            let thumbs = from.parent().unwrap().join("Thumbs");
            std::fs::write(thumbs.join("F10_2.ithmb"), b"changed-compacted")?;
            std::fs::write(thumbs.join("F10_3.ithmb"), b"changed-generated")?;
            Err(std::io::Error::other("injected installation failure"))
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-changed-outputs-{}", std::process::id()));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let target = photos.join("Photo Database");
        std::fs::write(&target, &bytes).unwrap();
        let original = thumbs.join("F10_1.ithmb");
        std::fs::write(&original, b"AAAABBBBCCCC").unwrap();
        let generated = [crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_3.ithmb".into(),
            bytes: b"generated".to_vec(),
        }];
        let compacted = [PhotoCompaction {
            source: original.clone(),
            filename: ":Thumbs:F10_2.ithmb".into(),
            size: 4,
            slots: vec![8, 0],
            tail: Vec::new(),
        }];
        let error = install_photo_database_with_operations(
            &photos,
            Some(&thumbs),
            &generated,
            &compacted,
            &[],
            &[],
            &db,
            &bytes,
            cleanup_photo_stage,
            replace_outputs,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("F10_2.ithmb"));
        assert!(error.contains("F10_3.ithmb"));
        assert!(error.contains("generated thumbnail changed; file retained"));
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert_eq!(std::fs::read(&original).unwrap(), b"AAAABBBBCCCC");
        assert_eq!(
            std::fs::read(thumbs.join("F10_2.ithmb")).unwrap(),
            b"changed-compacted"
        );
        assert_eq!(
            std::fs::read(thumbs.join("F10_3.ithmb")).unwrap(),
            b"changed-generated"
        );
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        let note = std::fs::read_to_string(stage.join("recovery.txt")).unwrap();
        assert_eq!(note.matches("cleanup: failed or uncertain").count(), 2);
        assert_eq!(
            std::fs::read(stage.join("thumb-0")).unwrap(),
            b"AAAABBBBCCCC"
        );
        for name in ["recovery.txt", "thumb-0", "new"] {
            std::fs::remove_file(stage.join(name)).unwrap();
        }
        std::fs::remove_dir(stage).unwrap();
        for name in ["F10_1.ithmb", "F10_2.ithmb", "F10_3.ithmb"] {
            std::fs::remove_file(thumbs.join(name)).unwrap();
        }
        std::fs::remove_file(target).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn recovery_note_keeps_all_generated_cleanup_reasons_beyond_error_limit() {
        fn replace_outputs(from: &std::path::Path, _: &std::path::Path) -> std::io::Result<()> {
            let thumbs = from.parent().unwrap().join("Thumbs");
            for index in 1..=10 {
                std::fs::write(thumbs.join(format!("F10_{index}.ithmb")), b"foreign")?;
            }
            Err(std::io::Error::other("injected installation failure"))
        }
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-many-output-errors-{}",
            std::process::id()
        ));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let target = photos.join("Photo Database");
        std::fs::write(&target, &bytes).unwrap();
        let generated: Vec<_> = (1..=10)
            .map(|index| crate::artworkdb::GeneratedIthmb {
                filename: format!(":Thumbs:F10_{index}.ithmb"),
                bytes: b"generated".to_vec(),
            })
            .collect();
        let error = install_photo_database_with_operations(
            &photos,
            Some(&thumbs),
            &generated,
            &[],
            &[],
            &[],
            &db,
            &bytes,
            cleanup_photo_stage,
            replace_outputs,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("2 additional cleanup failures"));
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        let note = std::fs::read_to_string(stage.join("recovery.txt")).unwrap();
        assert_eq!(
            note.matches("reason: \"generated thumbnail changed; file retained\"")
                .count(),
            10
        );
        for index in 1..=10 {
            let path = thumbs.join(format!("F10_{index}.ithmb"));
            assert!(note.contains(&format!(
                "Generated thumbnail {path:?}; cleanup: failed or uncertain"
            )));
            assert_eq!(std::fs::read(&path).unwrap(), b"foreign");
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_file(stage.join("new")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_file(target).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn absent_generated_file_does_not_turn_rollback_into_cleanup_failure() {
        fn remove_generated_then_fail(
            from: &std::path::Path,
            _: &std::path::Path,
        ) -> std::io::Result<()> {
            std::fs::remove_file(from.parent().unwrap().join("Thumbs/F10_3.ithmb"))?;
            Err(std::io::Error::other("injected installation failure"))
        }
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-absent-generated-{}",
            std::process::id()
        ));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let target = photos.join("Photo Database");
        std::fs::write(&target, &bytes).unwrap();
        let generated = [crate::artworkdb::GeneratedIthmb {
            filename: ":Thumbs:F10_3.ithmb".into(),
            bytes: b"generated".to_vec(),
        }];
        let error = install_photo_database_with_operations(
            &photos,
            Some(&thumbs),
            &generated,
            &[],
            &[],
            &[],
            &db,
            &bytes,
            cleanup_photo_stage,
            remove_generated_then_fail,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("injected installation failure"));
        assert!(!error.contains("cleanup failed"));
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert!(!thumbs.join("F10_3.ithmb").exists());
        assert_eq!(std::fs::read_dir(&photos).unwrap().count(), 2);
        std::fs::remove_file(target).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn uncertain_rollback_reports_recovery_note_failure() {
        fn fail_and_block_note(
            from: &std::path::Path,
            to: &std::path::Path,
        ) -> std::io::Result<()> {
            match from.file_name().and_then(|name| name.to_str()) {
                Some("new") => {
                    std::fs::create_dir(from.parent().unwrap().join("recovery.txt"))?;
                    Err(std::io::Error::other("injected install failure"))
                }
                Some("previous") => Err(std::io::Error::other("injected restore failure")),
                _ => std::fs::rename(from, to),
            }
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-note-error-{}", std::process::id()));
        let photos = root.join("Photos");
        std::fs::create_dir_all(&photos).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        std::fs::write(photos.join("Photo Database"), &bytes).unwrap();
        let error = install_photo_database_with_operations(
            &photos,
            None,
            &[],
            &[],
            &[],
            &[],
            &db,
            &bytes,
            cleanup_photo_stage,
            fail_and_block_note,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("rollback failed"));
        assert!(error.contains("could not write recovery note"));
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        assert_eq!(std::fs::read(stage.join("previous")).unwrap(), bytes);
        std::fs::remove_dir(stage.join("recovery.txt")).unwrap();
        std::fs::remove_file(stage.join("previous")).unwrap();
        std::fs::remove_file(stage.join("new")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    #[allow(unsafe_code)]
    fn cleanup_preserves_case_repaired_recovery_note_and_allows_retry() {
        fn photo_cleanup(
            stage: &std::path::Path,
            backup: &std::path::Path,
            staged: &std::path::Path,
            snapshots: &[PathBuf],
            appended: &[PathBuf],
        ) -> Option<std::io::Error> {
            std::fs::write(stage.join("RECOVERY.TXT"), b"prior evidence").unwrap();
            cleanup_photo_stage(stage, backup, staged, snapshots, appended)
        }
        fn sysinfo_cleanup(
            stage: &std::path::Path,
            backup: &std::path::Path,
            staged: &std::path::Path,
        ) -> Option<std::io::Error> {
            std::fs::write(stage.join("RECOVERY.TXT"), b"prior evidence").unwrap();
            cleanup_photo_sysinfo_stage(stage, backup, staged)
        }
        for sysinfo in [false, true] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-note-case-{}-{sysinfo}",
                std::process::id()
            ));
            let photos = root.join("Photos");
            let device = root.join("iPod_Control/Device");
            std::fs::create_dir_all(&photos).unwrap();
            std::fs::create_dir_all(&device).unwrap();
            let mut db = PhotoDb::create(Some(root.clone()));
            let info = crate::device::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
            let error = if sysinfo {
                write_photo_sysinfo_with_operations(
                    &root,
                    &info,
                    |a, b| std::fs::rename(a, b),
                    sysinfo_cleanup,
                )
                .unwrap()
                .unwrap()
                .to_string()
            } else {
                let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
                install_photo_database_with_stage_cleanup(
                    &photos,
                    None,
                    &[],
                    &[],
                    &[],
                    &[],
                    &db,
                    &bytes,
                    photo_cleanup,
                )
                .unwrap()
                .unwrap()
                .to_string()
            };
            assert!(error.contains("could not write recovery note"));
            assert!(error.contains("case-equivalent recovery note"));
            let entries = db.pending_recovery_entries().unwrap();
            assert_eq!(entries.len(), 1);
            let stage = &entries[0].path;
            assert_eq!(entries[0].read_note().unwrap().unwrap(), b"prior evidence");
            let names: Vec<_> = std::fs::read_dir(stage)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(names, [std::ffi::OsString::from("RECOVERY.TXT")]);
            let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
            // SAFETY: handles and returned note buffer are valid and freed exactly once.
            unsafe {
                let handle = crate::ffi::rpodlib_photodb_create(mount.as_ptr());
                assert!(!handle.is_null());
                let snapshot = crate::ffi::rpodlib_photodb_recovery_entries(handle);
                assert!(!snapshot.is_null());
                let mut data = std::ptr::null_mut();
                let mut len = 0;
                assert_eq!(
                    crate::ffi::rpodlib_photodb_recovery_entry_read_note(
                        snapshot, 0, &mut data, &mut len
                    ),
                    2
                );
                assert_eq!(std::slice::from_raw_parts(data, len), b"prior evidence");
                crate::ffi::rpodlib_photodb_bytes_free(data, len);
                crate::ffi::rpodlib_photodb_recovery_entries_free(snapshot);
                crate::ffi::rpodlib_photodb_free(handle);
            }
            let mut queue = PhotoDbSysInfoQueue::default();
            queue.set(Some(&info));
            assert!(queue.write_to_mountpoint(&mut db, &mut []).is_err());
            assert!(queue.is_pending());
            std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
            std::fs::remove_dir(stage).unwrap();
            let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
            assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
            assert!(status.sysinfo_error.is_none() && !queue.is_pending());
            std::fs::remove_file(photos.join("Photo Database")).unwrap();
            std::fs::remove_dir(photos).unwrap();
            std::fs::remove_file(device.join("SysInfo")).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(root.join("iPod_Control")).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
    }

    #[test]
    fn cleanup_failure_preserves_existing_recovery_note() {
        fn leave_note(
            stage: &std::path::Path,
            backup: &std::path::Path,
            staged: &std::path::Path,
            snapshots: &[PathBuf],
            append_snapshots: &[PathBuf],
        ) -> Option<std::io::Error> {
            std::fs::write(stage.join("recovery.txt"), b"existing evidence").unwrap();
            cleanup_photo_stage(stage, backup, staged, snapshots, append_snapshots)
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-note-exists-{}", std::process::id()));
        let photos = root.join("Photos");
        std::fs::create_dir_all(&photos).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let error = install_photo_database_with_stage_cleanup(
            &photos,
            None,
            &[],
            &[],
            &[],
            &[],
            &db,
            &bytes,
            leave_note,
        )
        .unwrap()
        .unwrap()
        .to_string();
        assert!(error.contains("could not write recovery note"));
        let entries = PhotoDb::create(Some(root.clone()))
            .pending_recovery_entries()
            .unwrap();
        assert_eq!(
            entries[0].read_note().unwrap().unwrap(),
            b"existing evidence"
        );
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|path| path.is_dir())
            .unwrap();
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_file(photos.join("Photo Database")).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn failed_install_reports_stage_cleanup_failure() {
        fn leave_unexpected_file(
            stage: &std::path::Path,
            backup: &std::path::Path,
            staged: &std::path::Path,
            snapshots: &[PathBuf],
            append_snapshots: &[PathBuf],
        ) -> Option<std::io::Error> {
            std::fs::write(stage.join("unexpected"), b"held").unwrap();
            cleanup_photo_stage(stage, backup, staged, snapshots, append_snapshots)
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-stage-error-{}", std::process::id()));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let plan = PhotoCompaction {
            source: thumbs.join("missing.ithmb"),
            filename: ":Thumbs:F10_1.ithmb".into(),
            size: 4,
            slots: vec![0],
            tail: Vec::new(),
        };
        let error = install_photo_database_with_stage_cleanup(
            &photos,
            Some(&thumbs),
            &[],
            &[plan],
            &[],
            &[],
            &db,
            &bytes,
            leave_unexpected_file,
        )
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("cleanup failed"));
        assert!(text.contains("photo staging directory"));
        assert!(!photos.join("Photo Database").exists());
        let stage = std::fs::read_dir(&photos)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".rpodlib-photo-")
            })
            .unwrap();
        let entries = PhotoDb::create(Some(root.clone()))
            .pending_recovery_entries()
            .unwrap();
        let note = String::from_utf8(entries[0].read_note().unwrap().unwrap()).unwrap();
        assert!(note.contains("PhotoDB commit: not confirmed"));
        assert!(text.contains("recovery note:"));
        std::fs::remove_file(stage.join("recovery.txt")).unwrap();
        std::fs::remove_file(stage.join("unexpected")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn stage_cleanup_reports_multiple_failures_and_continues() {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-stage-cleanup-{}", std::process::id()));
        let stage = root.join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let backup = stage.join("previous");
        let staged = stage.join("new");
        let blocked = stage.join("snapshot");
        let append = stage.join("append");
        std::fs::write(&backup, b"backup").unwrap();
        std::fs::write(&staged, b"database").unwrap();
        // A directory cannot be removed with remove_file on supported hosts.
        std::fs::create_dir(&blocked).unwrap();
        std::fs::create_dir(&append).unwrap();
        let error = cleanup_photo_stage(
            &stage,
            &backup,
            &staged,
            &[blocked.clone()],
            &[append.clone()],
        )
        .unwrap();
        assert!(error.to_string().contains("snapshot"));
        assert!(error.to_string().contains("append"));
        assert!(error.to_string().contains("photo staging directory"));
        assert!(!backup.exists());
        assert!(!staged.exists());
        assert!(append.is_dir());
        assert!(blocked.is_dir());
        assert!(stage.is_dir());
        std::fs::remove_dir(&blocked).unwrap();
        std::fs::remove_dir(&append).unwrap();
        assert!(cleanup_photo_stage(&stage, &backup, &staged, &[blocked], &[append]).is_none());
        assert!(!stage.exists());
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn stage_cleanup_keeps_directory_failure_after_many_file_failures() {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-stage-many-{}", std::process::id()));
        let stage = root.join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        let backup = stage.join("backup");
        let staged = stage.join("new");
        let blocked: Vec<_> = (0..10)
            .map(|index| stage.join(format!("blocked-{index}")))
            .collect();
        for path in &blocked {
            std::fs::create_dir(path).unwrap();
        }
        let error = cleanup_photo_stage(&stage, &backup, &staged, &blocked, &[])
            .unwrap()
            .to_string();
        assert!(error.contains("blocked-0"));
        assert!(error.contains("blocked-7"));
        assert!(error.contains("2 additional cleanup failures"));
        assert!(error.contains("photo staging directory"));
        for path in &blocked {
            std::fs::remove_dir(path).unwrap();
        }
        assert!(cleanup_photo_stage(&stage, &backup, &staged, &blocked, &[]).is_none());
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn bounded_rollback_diagnostics_preserve_separate_stage_failure() {
        let mut errors = PhotoCleanupErrors::default();
        for index in 0..10 {
            errors.push(format!("thumbnail-{index}"));
        }
        let error = combine_photo_cleanup_errors(
            errors.finish(),
            Some(std::io::Error::other("staging directory retained")),
        )
        .unwrap()
        .to_string();
        assert!(error.contains("thumbnail-0"));
        assert!(error.contains("thumbnail-7"));
        assert!(!error.contains("thumbnail-8"));
        assert!(error.contains("2 additional cleanup failures"));
        assert!(error.contains("staging directory retained"));
    }

    #[test]
    fn rollback_reports_all_changed_appends_and_restores_unchanged_files() {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-rollback-multiple-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut plans = Vec::new();
        let mut snapshots = Vec::new();
        for (index, current) in [b"basebad".as_slice(), b"basexy", b"baseother"]
            .iter()
            .enumerate()
        {
            let source = root.join(format!("source-{index}"));
            let snapshot = root.join(format!("snapshot-{index}"));
            std::fs::write(&source, current).unwrap();
            std::fs::write(&snapshot, b"base").unwrap();
            plans.push(PhotoAppend {
                source,
                original_len: 4,
                bytes: b"xyz".to_vec(),
            });
            snapshots.push(snapshot);
        }
        let mut errors = PhotoCleanupErrors::default();
        let mut outcomes = vec![PhotoAppendRollback::NotAttempted; plans.len()];
        assert!(rollback_photo_appends(
            &plans,
            &snapshots,
            plans.len(),
            &root,
            &mut errors,
            &mut outcomes,
        ));
        assert!(matches!(&outcomes[0], PhotoAppendRollback::Failed(_)));
        assert_eq!(outcomes[1], PhotoAppendRollback::Restored);
        assert!(matches!(&outcomes[2], PhotoAppendRollback::Failed(_)));
        let text = errors.finish().unwrap().to_string();
        assert!(text.contains("source-0"));
        assert!(text.contains("source-2"));
        assert!(text.contains(&root.to_string_lossy().to_string()));
        assert_eq!(std::fs::read(&plans[0].source).unwrap(), b"basebad");
        assert_eq!(std::fs::read(&plans[1].source).unwrap(), b"base");
        assert_eq!(std::fs::read(&plans[2].source).unwrap(), b"baseother");
        for plan in plans {
            std::fs::remove_file(plan.source).unwrap();
        }
        for snapshot in snapshots {
            std::fs::remove_file(snapshot).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn append_rollback_checks_original_and_partial_suffix() {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-append-check-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let original = root.join("original");
        let current = root.join("current");
        std::fs::write(&original, b"base").unwrap();
        for (contents, expected) in [
            (b"base".as_slice(), true),
            (b"basexy", true),
            (b"basexyz", true),
            (b"baseq", false),
            (b"bAsex", false),
            (b"basexyzz", false),
        ] {
            std::fs::write(&current, contents).unwrap();
            assert_eq!(
                photo_append_matches(&current, &original, b"xyz").unwrap(),
                expected
            );
        }
        std::fs::remove_file(original).unwrap();
        std::fs::remove_file(current).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn database_name_selection_rejects_collisions_and_iteration_errors() {
        let entries = ["other", "Photo Database", "photo database"]
            .into_iter()
            .map(|name| Ok(PathBuf::from(name)));
        let error = select_photo_database(entries).unwrap_err().to_string();
        assert!(error.contains("ambiguous Photo Database names"));
        assert!(error.contains("Photo Database"));
        assert!(error.contains("photo database"));
        let entries = [
            Ok(PathBuf::from("Photo Database")),
            Err(std::io::Error::other("directory failure")),
        ];
        assert!(select_photo_database(entries)
            .unwrap_err()
            .to_string()
            .contains("directory failure"));
        let notes = [
            Ok(PathBuf::from("RECOVERY.TXT")),
            Ok(PathBuf::from("recovery.txt")),
        ];
        assert!(select_photo_named_entry(notes, "recovery.txt")
            .unwrap_err()
            .to_string()
            .contains("ambiguous recovery.txt names"));
        let photos = [Ok(PathBuf::from("Photos")), Ok(PathBuf::from("photos"))];
        assert!(select_photo_named_entry(photos, "Photos")
            .unwrap_err()
            .to_string()
            .contains("ambiguous Photos names"));
        let thumbs = [Ok(PathBuf::from("Thumbs")), Ok(PathBuf::from("thumbs"))];
        assert!(select_photo_named_entry(thumbs, "Thumbs")
            .unwrap_err()
            .to_string()
            .contains("ambiguous Thumbs names"));
        let devices = [Ok(PathBuf::from("Device")), Ok(PathBuf::from("device"))];
        assert!(select_photo_named_entry(devices, "Device")
            .unwrap_err()
            .to_string()
            .contains("ambiguous Device names"));
        let preferences = [
            Ok(PathBuf::from("Preferences")),
            Ok(PathBuf::from("preferences")),
        ];
        assert!(select_photo_named_entry(preferences, "Preferences")
            .unwrap_err()
            .to_string()
            .contains("ambiguous Preferences names"));
        let extended = [
            Ok(PathBuf::from("SysInfoExtended")),
            Ok(PathBuf::from("sysinfoextended")),
        ];
        assert!(select_photo_named_entry(extended, "SysInfoExtended")
            .unwrap_err()
            .to_string()
            .contains("ambiguous SysInfoExtended names"));
        let sysinfo = [Ok(PathBuf::from("SysInfo")), Ok(PathBuf::from("sYsInFo"))];
        let error = select_photo_named_entry(sysinfo, "SysInfo")
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous SysInfo names"));
        assert!(error.contains("sYsInFo"));
        let entries = [
            Ok(PathBuf::from("unrelated")),
            Ok(PathBuf::from("pHoTo dAtAbAsE")),
        ];
        assert_eq!(
            select_photo_database(entries).unwrap(),
            Some(PathBuf::from("pHoTo dAtAbAsE"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn colliding_flat_sysinfo_blocks_unqueued_format_discovery() {
        use crate::artwork::Thumb;

        if filesystem_is_case_insensitive(&std::env::temp_dir()) {
            eprintln!("skipping: case-collision fixtures need a case-sensitive filesystem");
            return;
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-flat-collision-{}", std::process::id()));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        let upper = device.join("SysInfo");
        let lower = device.join("sYsInFo");
        let orphan = thumbs.join("F3004_49.ithmb");
        std::fs::write(&upper, b"ModelNumStr: MA623\n").unwrap();
        std::fs::write(&lower, b"ModelNumStr: MA146\n").unwrap();
        std::fs::write(&orphan, b"orphan").unwrap();
        let mut db = PhotoDb::create(Some(root.clone()));
        db.add_pending_photo(Thumb::new_from_data([1u8]), -1)
            .unwrap();
        Arc::make_mut(&mut db.photos[0]).thumbnail = Some(Thumb::Ipod {
            items: Vec::new(),
            rotation: 0,
        });
        db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
        let mut detached = PhotoAlbum::new("detached");
        detached.members.push(Arc::clone(&db.photos[0]));
        let mut queue = PhotoDbSysInfoQueue::default();
        let error = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap_err();
        assert!(error.to_string().contains("ambiguous SysInfo names"));
        assert!(db.photos[0].pending_photo_timestamp.is_some());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        assert!(!root.join("Photos/Photo Database").exists());
        assert_eq!(std::fs::read(&orphan).unwrap(), b"orphan");
        assert_eq!(std::fs::read(&upper).unwrap(), b"ModelNumStr: MA623\n");
        assert_eq!(std::fs::read(&lower).unwrap(), b"ModelNumStr: MA146\n");
        std::fs::remove_file(lower).unwrap();
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
        assert!(status.sysinfo_error.is_none());
        assert!(db.photos[0].pending_photo_timestamp.is_none());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        assert!(!orphan.exists());
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(upper).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn colliding_extended_sysinfo_blocks_queued_write_until_repaired() {
        if filesystem_is_case_insensitive(&std::env::temp_dir()) {
            eprintln!("skipping: case-collision fixtures need a case-sensitive filesystem");
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-extended-collision-{}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        let upper = device.join("SysInfoExtended");
        let lower = device.join("sysinfoextended");
        std::fs::write(&upper, b"first").unwrap();
        std::fs::write(&lower, b"second").unwrap();
        let mut db = PhotoDb::create(Some(root.clone()));
        let mut queue = PhotoDbSysInfoQueue::default();
        queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        assert!(queue
            .write_to_mountpoint(&mut db, &mut [])
            .unwrap_err()
            .to_string()
            .contains("ambiguous SysInfoExtended names"));
        assert!(queue.is_pending());
        assert!(!root.join("Photos").exists());
        assert!(!device.join("SysInfo").exists());
        assert_eq!(std::fs::read(&lower).unwrap(), b"second");
        std::fs::remove_file(lower).unwrap();
        // Metadata-only writes tolerate an invalid optional capability file.
        let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
        assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(upper).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn colliding_thumbnail_directories_block_queued_write_until_repaired() {
        if filesystem_is_case_insensitive(&std::env::temp_dir()) {
            eprintln!("skipping: case-collision fixtures need a case-sensitive filesystem");
            return;
        }
        let root =
            std::env::temp_dir().join(format!("rpod-photo-thumb-dirs-{}", std::process::id()));
        let photos = root.join("Photos");
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(photos.join("Thumbs")).unwrap();
        std::fs::create_dir(photos.join("thumbs")).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        let mut db = PhotoDb::create(Some(root.clone()));
        let mut queue = PhotoDbSysInfoQueue::default();
        queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        let error = queue.write_to_mountpoint(&mut db, &mut []).unwrap_err();
        assert!(error.to_string().contains("ambiguous Thumbs names"));
        assert!(queue.is_pending());
        assert!(!photos.join("Photo Database").exists());
        assert!(!device.join("SysInfo").exists());
        std::fs::remove_dir(photos.join("thumbs")).unwrap();
        let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
        assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        std::fs::remove_file(photos.join("Photo Database")).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(photos.join("Thumbs")).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn thumbnail_name_validation_rejects_case_collisions() {
        let mut conflicts = PhotoNameConflicts::default();
        let relevant = ["f10_1.ithmb", "f10_2.ithmb"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        for name in [
            "F10_1.ithmb",
            "F10_2.ithmb",
            "NOTES",
            "notes",
            "f10_1.ITHMB",
            "f10_2.ITHMB",
        ] {
            conflicts.record(&relevant, name);
        }
        let error = conflicts
            .finish(std::path::Path::new("Thumbs"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("ambiguous photo thumbnail name"));
        assert!(error.contains("F10_1.ithmb and f10_1.ITHMB"));
        assert!(error.contains("F10_2.ithmb and f10_2.ITHMB"));
        assert!(!error.contains("NOTES"));
    }

    #[test]
    fn thumbnail_name_collision_diagnostics_are_bounded() {
        let mut conflicts = PhotoNameConflicts::default();
        let relevant = (0..10).map(|index| format!("f{index}.ithmb")).collect();
        for index in 0..10 {
            conflicts.record(&relevant, &format!("F{index}.ithmb"));
            conflicts.record(&relevant, &format!("f{index}.ITHMB"));
        }
        let error = conflicts
            .finish(std::path::Path::new("Thumbs"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("F0.ithmb and f0.ITHMB"));
        assert!(error.contains("F7.ithmb and f7.ITHMB"));
        assert!(!error.contains("F8.ithmb"));
        assert!(error.contains("2 additional name collisions"));
    }

    #[test]
    fn thumbnail_collision_scope_includes_old_references_and_scanned_formats() {
        let old = Arc::new(Artwork {
            thumbnail: Some(crate::artwork::Thumb::Ipod {
                items: vec![crate::artwork::IpodThumbItem {
                    filename: ":Thumbs:CustomPhoto".into(),
                    format_id: 99,
                    size: 4,
                    ..Default::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        });
        let format =
            crate::device::fallback_photo_formats(crate::IpodGeneration::Video1)[0].clone();
        let names =
            relevant_photo_thumbnail_names(std::iter::once(&old), std::slice::from_ref(&format));
        assert!(names.contains("customphoto"));
        assert!(names.contains(&format!("f{}_0.ithmb", format.format_id)));
        assert!(names.contains(&format!("f{}_49.ithmb", format.format_id)));
        assert!(!names.contains(&format!("f{}_50.ithmb", format.format_id)));
        assert!(!names.contains("notes"));
    }

    #[test]
    fn checked_album_add_preserves_rejected_album_and_inserts_live_members() {
        let mut db = PhotoDb::create(None::<&str>);
        let live = Arc::new(Artwork::default());
        let foreign = Arc::new(Artwork::default());
        db.photos.push(Arc::clone(&live));
        let mut album = PhotoAlbum::new("detached");
        album.members = vec![Arc::clone(&live), foreign, Arc::clone(&live)];
        let mut album = db.try_add_album(album, 0).unwrap_err();
        assert_eq!(db.photo_albums.len(), 1);
        assert_eq!(album.members.len(), 3);
        assert_eq!(db.prune_detached_album(&mut album), 1);
        assert_eq!(db.try_add_album(album, 0).unwrap(), 0);
        assert_eq!(db.photo_albums[0].members.len(), 2);
        assert!(Arc::ptr_eq(&db.photo_albums[0].members[0], &live));
        assert!(Arc::ptr_eq(&db.photo_albums[0].members[1], &live));
    }

    #[test]
    fn prune_detached_album_keeps_live_duplicates_in_order() {
        let mut db = PhotoDb::new();
        let first = Arc::new(Artwork::default());
        let second = Arc::new(Artwork::default());
        let stale = Arc::new(Artwork::default());
        db.photos.extend([Arc::clone(&first), Arc::clone(&second)]);
        let mut album = PhotoAlbum::new("detached");
        album.members = vec![
            Arc::clone(&first),
            Arc::clone(&stale),
            Arc::clone(&second),
            Arc::clone(&first),
            stale,
        ];
        assert_eq!(db.prune_detached_album(&mut album), 2);
        assert!(Arc::ptr_eq(&album.members[0], &first));
        assert!(Arc::ptr_eq(&album.members[1], &second));
        assert!(Arc::ptr_eq(&album.members[2], &first));
        assert_eq!(db.prune_detached_album(&mut album), 0);
        assert_eq!(db.photos.len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn detached_album_refreshes_after_committed_cleanup_failure() {
        use std::os::windows::fs::OpenOptionsExt;
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-detached-cleanup-{}",
            std::process::id()
        ));
        let thumbs = root.join("Photos/Thumbs");
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let orphan = thumbs.join("F10_49.ithmb");
        std::fs::write(&orphan, b"orphan").unwrap();
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&orphan)
            .unwrap();
        let sysinfo_path = device.join("SysInfo");
        std::fs::write(&sysinfo_path, b"ModelNumStr: MA146\n").unwrap();
        let sysinfo_lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&sysinfo_path)
            .unwrap();
        let mut queue = PhotoDbSysInfoQueue::default();
        queue.set(Some(&crate::device::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\nTestKey: queued\n",
        )));
        let mut db = PhotoDb::parse_from_mountpoint(&root).unwrap();
        let photo = Arc::new(Artwork {
            thumbnail: Some(crate::artwork::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(Arc::clone(&photo));
        let mut detached = PhotoAlbum::new("Detached");
        detached.members.push(photo);
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(status.sysinfo_error.is_some());
        assert!(queue.is_pending());
        assert_eq!(
            std::fs::read(&sysinfo_path).unwrap(),
            b"ModelNumStr: MA146\n"
        );
        match status.database {
            PhotoDbWriteStatus::CommittedWithCleanupError(error) => {
                assert!(error.to_string().contains("F10_49.ithmb"))
            }
            PhotoDbWriteStatus::Complete => panic!("expected a cleanup failure"),
        }
        assert!(root.join("Photos/Photo Database").is_file());
        assert!(orphan.exists());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        assert_eq!(db.photos[0].id, 64);
        drop(locked);
        drop(sysinfo_lock);
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(status.database, PhotoDbWriteStatus::Complete));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        assert_eq!(
            crate::device::FlatSysInfo::read(&root)
                .unwrap()
                .get("TestKey"),
            Some("queued")
        );
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        assert!(!orphan.exists());
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(sysinfo_path).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn append_rolls_back_if_database_rename_fails() {
        use std::os::windows::fs::OpenOptionsExt;
        let root =
            std::env::temp_dir().join(format!("rpod-photo-append-rollback-{}", std::process::id()));
        let photos = root.join("Photos");
        let thumbs = photos.join("Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let source = thumbs.join("F10_1.ithmb");
        std::fs::write(&source, b"original").unwrap();
        let second_source = thumbs.join("F10_2.ithmb");
        std::fs::write(&second_source, b"another").unwrap();
        let compact_source = thumbs.join("F11_1.ithmb");
        let compact_output = thumbs.join("F11_2.ithmb");
        std::fs::write(&compact_source, b"AAABBBCCC").unwrap();
        let db = PhotoDb::create(None::<&str>);
        let bytes = crate::artworkdb::serialize_photo_db(&db).unwrap();
        let target = photos.join("Photo Database");
        std::fs::write(&target, &bytes).unwrap();
        // Deny deletion sharing so the database rename fails after the append.
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&target)
            .unwrap();
        let plans = [
            PhotoAppend {
                source: source.clone(),
                original_len: 8,
                bytes: b"added".to_vec(),
            },
            PhotoAppend {
                source: second_source.clone(),
                original_len: 7,
                bytes: b"suffix".to_vec(),
            },
        ];
        let compacted = [PhotoCompaction {
            source: compact_source.clone(),
            filename: ":Thumbs:F11_2.ithmb".into(),
            size: 3,
            slots: vec![0, 6],
            tail: vec![b"DDD".to_vec()],
        }];
        let error = install_photo_database(
            &photos,
            Some(&thumbs),
            &[],
            &compacted,
            &plans,
            &[],
            &db,
            &bytes,
        )
        .unwrap_err();
        assert!(
            matches!(error, crate::Error::Io(ref io) if matches!(io.raw_os_error(), Some(5 | 32)))
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"original");
        assert_eq!(std::fs::read(&second_source).unwrap(), b"another");
        assert_eq!(std::fs::read(&compact_source).unwrap(), b"AAABBBCCC");
        assert!(!compact_output.exists());
        assert_eq!(std::fs::read(&target).unwrap(), bytes);
        assert!(std::fs::read_dir(&photos).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".rpodlib-photo-")));
        drop(locked);
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(second_source).unwrap();
        std::fs::remove_file(compact_source).unwrap();
        std::fs::remove_file(target).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn pending_timestamp_conversion_checks_mac_epoch_limits() {
        let epoch = 2_082_844_800i64;
        assert_eq!(photo_creation_timestamp(0, 7200).unwrap(), 0);
        assert_eq!(photo_creation_timestamp(-epoch, 0).unwrap(), 0);
        assert!(photo_creation_timestamp(-epoch - 1, 0).is_err());
        let last = i64::from(u32::MAX) - epoch;
        assert_eq!(
            photo_creation_timestamp(last, 0).unwrap(),
            i64::from(u32::MAX)
        );
        assert!(photo_creation_timestamp(last + 1, 0).is_err());
        let upper_source = last - 5400;
        assert_eq!(
            photo_provisional_timestamp(upper_source, 7200).unwrap(),
            i64::from(u32::MAX) + 1800
        );
        assert_eq!(
            photo_creation_timestamp(upper_source, 3600).unwrap(),
            i64::from(u32::MAX) - 1800
        );
        let lower_source = -epoch - 5400;
        assert_eq!(
            photo_provisional_timestamp(lower_source, 3600).unwrap(),
            -1800
        );
        assert_eq!(photo_creation_timestamp(lower_source, 7200).unwrap(), 1800);
        assert!(photo_creation_timestamp(i64::MAX, 3600).is_err());
    }

    #[test]
    fn pending_timestamp_survives_clone_and_preserves_explicit_edit() {
        for (edit, pixbuf) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-time-edit-{}-{edit}-{pixbuf}",
                std::process::id()
            ));
            let device = root.join("iPod_Control/Device");
            std::fs::create_dir_all(&device).unwrap();
            let mut prefs = vec![0u8; 2924];
            prefs[0xb22..0xb24].copy_from_slice(&600i16.to_le_bytes());
            std::fs::write(device.join("Preferences"), prefs).unwrap();
            let mut db = PhotoDb::create(None::<&str>);
            db.add_pending_photo(crate::artwork::Thumb::new_from_data([1u8]), -1)
                .unwrap();
            if pixbuf {
                Arc::make_mut(&mut db.photos[0])
                    .set_thumbnail_from_pixels(
                        crate::image::OwnedThumbnailPixels {
                            pixels: vec![1, 2, 3],
                            width: 1,
                            height: 1,
                            layout: crate::image::PixelLayout::Rgb,
                        },
                        0,
                    )
                    .unwrap();
            }
            let provisional = db.photos[0].creation_date;
            {
                let photo = Arc::make_mut(&mut db.photos[0]);
                photo.thumbnail = Some(crate::artwork::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                });
                photo.rating = 60;
                if edit {
                    photo.creation_date = 123;
                }
                assert!(photo.pending_photo_timestamp.is_some());
            }
            db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
            db.mountpoint = Some(root.clone());
            db.write_to_mountpoint().unwrap();
            let expected = if edit { 123 } else { provisional + 7200 };
            assert_eq!(db.photos[0].creation_date, expected);
            assert!(db.photos[0].pending_photo_timestamp.is_none());
            assert_eq!(
                PhotoDb::parse_from_mountpoint(&root).unwrap().photos[0].creation_date,
                expected
            );
            std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
            std::fs::remove_dir(root.join("Photos")).unwrap();
            std::fs::remove_file(device.join("Preferences")).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(root.join("iPod_Control")).unwrap();
            std::fs::remove_dir(root).unwrap();
        }
    }

    #[test]
    fn pending_photos_validate_rotation_and_join_master_album() {
        let mut db = PhotoDb::new();
        let mut invalid = crate::artwork::Thumb::new_from_data([1u8]);
        invalid.set_rotation(45);
        assert!(db.add_pending_photo(invalid, -1).is_err());
        assert!(db.photos.is_empty());
        assert!(db.photo_albums.is_empty());
        assert!(db
            .add_pending_photo(crate::artwork::Thumb::new_from_data([]), -1)
            .is_err());
        db.add_pending_photo(crate::artwork::Thumb::new_from_data([1u8]), -1)
            .unwrap();
        db.add_pending_photo(crate::artwork::Thumb::new_from_data([2u8]), 0)
            .unwrap();
        assert_eq!(db.photo_albums[0].album_type, 1);
        assert!(Arc::ptr_eq(&db.photos[0], &db.photo_albums[0].members[0]));
        assert_eq!(db.photos[0].artwork_size, 1);
    }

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
