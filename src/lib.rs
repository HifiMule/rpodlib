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

//! Rust migration slices for gtkpod's libgpod.
//!
//! The crate starts with the device `SysInfoExtended` parsing path because it is
//! a useful, bounded vertical slice: plist parsing, typed capability data, and
//! artwork format interpretation.
//!
//! The `itunesdb` module adds parsing and serialization of the iTunesDB binary format.

#![deny(unsafe_code)]

pub mod artwork;
pub mod artworkdb;
pub mod chapterdata;
pub mod device;
pub mod device_fs;
#[allow(unsafe_code)]
pub mod ffi;
#[allow(unsafe_code)]
mod gdk_pixbuf;
#[allow(unsafe_code)]
mod glib_collation;
pub mod hash;
pub mod image;
#[cfg(feature = "iphone")]
#[allow(unsafe_code)]
pub mod iphone;
pub mod ipod;
pub mod ipod_info;
pub mod itunesdb;
pub mod paths;
pub mod photodb;
mod photodb_be;
pub mod playcounts;
pub mod plist;
pub mod sqlite;
#[allow(unsafe_code)]
pub mod storage;
pub mod sysinfo;
pub mod tzinfo;

mod aes;
mod error;
mod zlib;

pub use artwork::{
    Artwork, BigEndianFilenameTag, BigEndianStringTag, IpodThumbItem, IpodThumbnailPlan,
    PhotoDbStringTag, PhotoDbStringTail, Thumb,
};
pub use artworkdb::{
    generate_artwork, generate_artwork_with_limit, merge_existing_artwork, merge_existing_artwork_fs, parse_photo_db,
    serialize_artwork_db, serialize_photo_db, GeneratedArtwork, GeneratedIthmb, MergedArtwork,
};
pub use chapterdata::{build_chapter_blob, Chapter, ChapterData};
pub use device::{ChecksumType, DeviceCapabilities, FlatSysInfo, IpodGeneration, ShadowDbVersion};
pub use device_fs::{DeviceFs, FsError, FsMetadata, FsResult, LocalFs};
#[cfg(feature = "iphone")]
pub use device_fs::AfcFs;
pub use error::{Error, ErrorKind, Result};
pub use hash::{
    hash58_checksum, hash72_compute_hash_for_sha1, hash72_extract, hash72_extract_hash_info,
    hash72_generate, hash72_itunesdb_sha1, hash_ab_generate, hash_ab_itunesdb_sha1,
    hash_ab_random_bytes, hex_uuid_from_str, write_hash58, write_hash72, write_hash_ab,
};
pub use ipod::{ArtworkLinkUpdate, ArtworkSyncReport, ArtworkSyncReportFs, IpodDevice};
pub use image::{
    image_format_from_id, ipod_image_from_mhni, thumb_format_byte_order, thumb_format_is_rotated,
    ByteOrder, IpodImageItem, ThumbnailPreviewContext,
};
pub use ipod_info::{
    ipod_info_from_model_number, ipod_info_from_serial, ipod_info_table, model_number_from_serial,
    resolve_ipod_info, IpodInfo, IpodModel, INVALID_IPOD_INFO, UNKNOWN_IPOD_INFO,
};
pub use itunesdb::{
    cp_file, cp_file_fs, cp_get_dest_filename_fs, init_ipod, time_get_mac_time, time_host_to_mac, time_mac_to_host, ItunesDb, ItunesDbImport, PlayCountsImportStatus, OtgImportStatus, OtgImportFailure, LimitSort,
    LimitType, Playlist, SortOrder, SplAction, SplActionType, SplField, SplFieldType, SplMatch,
    SplPref, SplRule, SplRuleValue, SplRules, Track, TrackThumbnailRequest, TrackThumbnailResult, ThumbnailMemoryUsage,
    MEDIA_TYPE_AUDIOBOOK, MEDIA_TYPE_PODCAST,
};
pub use paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_artwork_dir, get_artwork_dir_fs,
    get_artworkdb_path, get_artworkdb_path_fs, get_control_dir, get_control_dir_fs,
    get_device_dir, get_device_dir_fs, get_itunes_dir, get_itunes_dir_fs, get_itunescdb_path,
    get_itunescdb_path_fs, get_itunesdb_path, get_itunesdb_path_fs, get_itunessd_path,
    get_itunessd_path_fs, get_music_dir, get_music_dir_fs, get_path, get_path_fs,
    get_photodb_path, get_photodb_path_fs, get_photos_dir, get_photos_dir_fs,
    get_photos_thumb_dir, get_photos_thumb_dir_fs, musicdirs_number_by_mountpoint,
    musicdirs_number_fs, resolve_path, resolve_path_fs,
};
pub use photodb::{
    PhotoAlbum, PhotoAlbumHeaderLayout, PhotoAlbumHeaderPadding, PhotoAlbumMemberHeaders, PhotoDb,
    PhotoDbDeviceWriteStatus, PhotoDbHeaderMetadata, PhotoDbRecoveryEntry, PhotoDbRecoveryFileType,
    PhotoDbRecoveryKind, PhotoDbRecoveryNoteEnding, PhotoDbSysInfoQueue, PhotoDbWriteStatus,
    PHOTO_DB_RECOVERY_NOTE_END_MARKER, PHOTO_DB_RECOVERY_NOTE_MAX_BYTES,
    PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER,
};
pub use playcounts::{
    merge_itunesstats, merge_playcounts, merge_playcounts_by_dbid, merge_playcounts_from_dir, merge_playcounts_from_dir_with_timezone, PlayCount,
    PlayCountsSource,
};
pub use sysinfo::{ArtworkFormat, SysInfoProperties, ThumbFormat};
pub use storage::{music_dir_storage_info, storage_info, StorageInfo};
pub use tzinfo::read_prefs_timezone;
pub use zlib::compress_itunescdb;
