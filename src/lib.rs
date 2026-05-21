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
#[allow(unsafe_code)]
pub mod ffi;
pub mod hash;
pub mod image;
pub mod ipod_info;
pub mod itunesdb;
#[cfg(feature = "iphone")]
#[allow(unsafe_code)]
pub mod iphone;
pub mod paths;
pub mod photodb;
pub mod playcounts;
pub mod plist;
pub mod sysinfo;
pub mod tzinfo;

mod aes;
mod error;
mod zlib;

pub use artwork::{Artwork, IpodThumbItem, Thumb};
pub use artworkdb::{parse_photo_db, serialize_photo_db};
pub use chapterdata::{Chapter, ChapterData};
pub use device::{ChecksumType, DeviceCapabilities, FlatSysInfo, IpodGeneration, ShadowDbVersion};
pub use error::{Error, ErrorKind, Result};
pub use hash::{
    hash58_checksum, hash72_compute_hash_for_sha1, hash72_extract, hash72_extract_hash_info,
    hash72_generate, hash72_itunesdb_sha1, hash_ab_generate, hash_ab_itunesdb_sha1,
    hash_ab_random_bytes, hex_uuid_from_str, write_hash58, write_hash72, write_hash_ab,
};
pub use image::{
    image_format_from_id, ipod_image_from_mhni, thumb_format_byte_order, thumb_format_is_rotated,
    ByteOrder, IpodImageItem,
};
pub use ipod_info::{
    ipod_info_from_model_number, ipod_info_from_serial, ipod_info_table, model_number_from_serial,
    resolve_ipod_info, IpodInfo, IpodModel, INVALID_IPOD_INFO, UNKNOWN_IPOD_INFO,
};
pub use itunesdb::{
    cp_file, init_ipod, time_get_mac_time, time_host_to_mac, time_mac_to_host, ItunesDb,
    LimitSort, LimitType, Playlist, SortOrder, SplAction, SplActionType, SplField, SplFieldType,
    SplMatch, SplPref, SplRule, SplRuleValue, SplRules, Track, MEDIA_TYPE_AUDIOBOOK,
    MEDIA_TYPE_PODCAST,
};
pub use paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_artwork_dir, get_artworkdb_path, get_control_dir,
    get_device_dir, get_itunes_dir, get_itunescdb_path, get_itunesdb_path, get_itunessd_path,
    get_music_dir, get_path, get_photodb_path, get_photos_dir, get_photos_thumb_dir,
    musicdirs_number_by_mountpoint, resolve_path,
};
pub use photodb::{PhotoAlbum, PhotoDb};
pub use playcounts::{
    merge_playcounts, merge_playcounts_by_dbid, merge_playcounts_from_dir, PlayCount,
    PlayCountsSource,
};
pub use sysinfo::{ArtworkFormat, SysInfoProperties, ThumbFormat};
pub use tzinfo::read_prefs_timezone;
