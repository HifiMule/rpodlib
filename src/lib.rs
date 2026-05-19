//! Rust migration slices for gtkpod's libgpod.
//!
//! The crate starts with the device `SysInfoExtended` parsing path because it is
//! a useful, bounded vertical slice: plist parsing, typed capability data, and
//! artwork format interpretation.
//!
//! The `itunesdb` module adds read-only parsing of the iTunesDB binary format.

#![deny(unsafe_code)]

pub mod chapterdata;
pub mod device;
#[allow(unsafe_code)]
pub mod ffi;
pub mod ipod_info;
pub mod itunesdb;
pub mod paths;
pub mod playcounts;
pub mod plist;
pub mod sysinfo;
pub mod tzinfo;

mod error;
mod zlib;

pub use chapterdata::{Chapter, ChapterData};
pub use device::{DeviceCapabilities, IpodGeneration, ShadowDbVersion};
pub use error::{Error, ErrorKind, Result};
pub use ipod_info::{
    ipod_info_from_model_number, ipod_info_from_serial, ipod_info_table, model_number_from_serial,
    resolve_ipod_info, IpodInfo, IpodModel, INVALID_IPOD_INFO, UNKNOWN_IPOD_INFO,
};
pub use itunesdb::{
    ItunesDb, LimitSort, LimitType, Playlist, SortOrder, SplAction, SplActionType, SplField,
    SplFieldType, SplMatch, SplPref, SplRule, SplRuleValue, SplRules, Track, MEDIA_TYPE_AUDIOBOOK,
};
pub use paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_artwork_dir, get_artworkdb_path, get_control_dir,
    get_device_dir, get_itunes_dir, get_itunescdb_path, get_itunesdb_path, get_itunessd_path,
    get_music_dir, get_path, get_photodb_path, get_photos_dir, get_photos_thumb_dir,
    musicdirs_number_by_mountpoint, resolve_path,
};
pub use playcounts::{merge_playcounts, merge_playcounts_by_dbid, PlayCount};
pub use sysinfo::{ArtworkFormat, SysInfoProperties, ThumbFormat};
pub use tzinfo::read_prefs_timezone;
