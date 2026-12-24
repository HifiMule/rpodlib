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

//! C ABI wrappers for the ported rpodlib functionality.
//!
//! ## Ownership
//!
//! - Functions returning `*mut c_char` transfer ownership to the caller.
//!   Free with [`rpodlib_string_free`].
//! - Functions returning `*const RpodlibIpodInfo` return a **borrowed** pointer
//!   into a static table.  Do **not** free it.
//! - NULL arguments for string parameters are always safe; functions return
//!   NULL / 0 / a sentinel rather than panicking.
//! - All exported functions catch panics and return a safe sentinel on unwind.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, CStr, CString};
use std::panic;
use std::path::PathBuf;
use std::sync::Arc;

use crate::artworkdb::{parse_photo_db, serialize_photo_db};
use crate::device::{DeviceCapabilities, FlatSysInfo, IpodGeneration};
use crate::hash::{
    hash58_checksum, hash72_compute_hash_for_sha1, hash72_extract, hash72_extract_hash_info,
    hash72_generate, hash72_itunesdb_sha1, hash_ab_generate, hash_ab_itunesdb_sha1,
    hash_ab_random_bytes, hex_uuid_from_str, write_hash58, write_hash72, write_hash_ab,
};
use crate::image::{
    ipod_image_from_mhni, thumb_format_byte_order, thumb_format_is_rotated, ByteOrder,
    IpodImageItem,
};
use crate::ipod_info::{IpodInfo, IpodModel, INVALID_IPOD_INFO, UNKNOWN_IPOD_INFO};
use crate::itunesdb::{
    cp_file, ItunesDb, Playlist, SortOrder, SplAction, SplActionType, SplField, SplFieldType,
    SplRuleValue, Track, TrackThumbnailRequest,
};
use crate::paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_artwork_dir, get_artworkdb_path, get_control_dir,
    get_device_dir, get_itunes_dir, get_itunescdb_path, get_itunesdb_path, get_itunessd_path,
    get_music_dir, get_path, get_photodb_path, get_photos_dir, get_photos_thumb_dir,
    musicdirs_number_by_mountpoint,
};
use crate::photodb::{PhotoAlbum, PhotoDb};
use crate::playcounts::{merge_playcounts_from_dir_for_device, PlayCountsSource};
use crate::sysinfo::{SysInfoProperties, ThumbFormat};
use crate::tzinfo::read_prefs_timezone;
use crate::zlib::compress_itunescdb;
use crate::{ipod_info_from_model_number, ipod_info_from_serial, resolve_ipod_info};

// ---------------------------------------------------------------------------
// Opaque handle type
// ---------------------------------------------------------------------------

/// Opaque handle for an `IpodInfo` entry.
///
/// Non-null pointers are `*const IpodInfo` cast to this type.  Lifetime is
/// `'static`; do **not** free these pointers.
#[repr(C)]
pub struct RpodlibIpodInfo {
    _opaque: [u8; 0],
}

fn info_to_ptr(info: &'static IpodInfo) -> *const RpodlibIpodInfo {
    (info as *const IpodInfo).cast()
}

/// # Safety
/// `ptr` must be null or have been produced by `info_to_ptr` in this module.
unsafe fn ptr_to_info(ptr: *const RpodlibIpodInfo) -> Option<&'static IpodInfo> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: every non-null RpodlibIpodInfo pointer originates from
    // `info_to_ptr`, which casts a `&'static IpodInfo`.  The pointer therefore
    // has static lifetime, is properly aligned, and points to an initialised
    // value.
    Some(unsafe { &*ptr.cast::<IpodInfo>() })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Run `f`, returning `fallback` if `f` unwinds.
fn catching<T, F>(fallback: T, f: F) -> T
where
    F: FnOnce() -> T + panic::UnwindSafe,
{
    panic::catch_unwind(f).unwrap_or(fallback)
}

/// Run an `Option`-returning `f`, returning `fallback` on `None` or unwind.
fn catching_opt<T, F>(fallback: T, f: F) -> T
where
    F: FnOnce() -> Option<T> + panic::UnwindSafe,
{
    panic::catch_unwind(f).ok().flatten().unwrap_or(fallback)
}

/// Borrow a C string as `&str`.
///
/// # Safety
/// `ptr` must be null or a valid NUL-terminated C string for at least `'a`.
unsafe fn cstr_to_str<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `ptr` is a valid NUL-terminated C string.
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

/// Convert an `Option<PathBuf>` to a heap-allocated `*mut c_char`.
/// Returns null on `None` or when the path contains interior NUL bytes.
fn pathbuf_to_ptr(path: Option<PathBuf>) -> *mut c_char {
    path.and_then(|p| CString::new(p.into_os_string().into_encoded_bytes()).ok())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

fn generation_caps(generation: i32) -> Option<DeviceCapabilities<'static>> {
    IpodGeneration::from_libgpod_value(generation).map(DeviceCapabilities::new)
}

fn playcounts_source_to_c(source: Option<PlayCountsSource>) -> i32 {
    match source {
        None => 0,
        Some(PlayCountsSource::PlayCounts) => 1,
        Some(PlayCountsSource::ItunesStats) => 2,
        Some(PlayCountsSource::PlayCountsPlist) => 3,
    }
}

unsafe fn bytes_from_raw<'a>(ptr: *const u8, len: usize) -> Option<&'a [u8]> {
    if ptr.is_null() {
        return (len == 0).then_some(&[]);
    }
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

unsafe fn bytes_from_raw_mut<'a>(ptr: *mut u8, len: usize) -> Option<&'a mut [u8]> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts_mut(ptr, len) })
}

unsafe fn write_digest_out(out: *mut u8, digest: &[u8; 20]) -> Option<()> {
    if out.is_null() {
        return None;
    }
    unsafe { std::slice::from_raw_parts_mut(out, 20) }.copy_from_slice(digest);
    Some(())
}

fn thumb_format_from_c(format: i32) -> Option<ThumbFormat> {
    match format {
        0 => Some(ThumbFormat::UyvyLe),
        1 => Some(ThumbFormat::UyvyBe),
        2 => Some(ThumbFormat::I420Le),
        3 => Some(ThumbFormat::I420Be),
        4 => Some(ThumbFormat::Rgb565Le),
        5 => Some(ThumbFormat::Rgb565Le90),
        6 => Some(ThumbFormat::Rgb565Be),
        7 => Some(ThumbFormat::Rgb565Be90),
        8 => Some(ThumbFormat::Rgb555Le),
        9 => Some(ThumbFormat::Rgb555Le90),
        10 => Some(ThumbFormat::Rgb555Be),
        11 => Some(ThumbFormat::Rgb555Be90),
        12 => Some(ThumbFormat::RecRgb555Le),
        13 => Some(ThumbFormat::RecRgb555Le90),
        14 => Some(ThumbFormat::RecRgb555Be),
        15 => Some(ThumbFormat::RecRgb555Be90),
        16 => Some(ThumbFormat::Rgb888Le),
        17 => Some(ThumbFormat::Rgb888Le90),
        18 => Some(ThumbFormat::Rgb888Be),
        19 => Some(ThumbFormat::Rgb888Be90),
        20 => Some(ThumbFormat::ExperimentalLe),
        21 => Some(ThumbFormat::ExperimentalBe),
        _ => None,
    }
}

fn byte_order_from_c(byte_order: i32) -> Option<ByteOrder> {
    match byte_order {
        1234 => Some(ByteOrder::Little),
        4321 => Some(ByteOrder::Big),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// SysInfo opaque handle — heap-allocated SysInfoProperties
// ---------------------------------------------------------------------------

/// Opaque handle for a parsed `SysInfoExtended` property set.
///
/// Created by [`rpodlib_sysinfo_parse`]; freed by [`rpodlib_sysinfo_free`].
/// The caller owns the allocation between those two calls.
#[repr(C)]
pub struct RpodlibSysInfo {
    _opaque: [u8; 0],
}

fn sysinfo_into_ptr(sysinfo: SysInfoProperties) -> *mut RpodlibSysInfo {
    Box::into_raw(Box::new(sysinfo)).cast()
}

/// # Safety
/// `ptr` must be null or have been produced by `sysinfo_into_ptr` in this
/// module and not yet freed.
unsafe fn ptr_to_sysinfo<'a>(ptr: *const RpodlibSysInfo) -> Option<&'a SysInfoProperties> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: every non-null RpodlibSysInfo pointer originates from
    // `sysinfo_into_ptr`, which stores a `Box<SysInfoProperties>` raw pointer.
    // The allocation remains live until `rpodlib_sysinfo_free` is called.
    Some(unsafe { &*ptr.cast::<SysInfoProperties>() })
}

// ---------------------------------------------------------------------------
// FlatSysInfo opaque handle — heap-allocated FlatSysInfo
// ---------------------------------------------------------------------------

/// Opaque handle for the flat `SysInfo` key/value store.
///
/// Created by [`rpodlib_flat_sysinfo_read`] or [`rpodlib_flat_sysinfo_new`];
/// freed by [`rpodlib_flat_sysinfo_free`].
#[repr(C)]
pub struct RpodlibFlatSysInfo {
    _opaque: [u8; 0],
}

fn flat_sysinfo_into_ptr(info: FlatSysInfo) -> *mut RpodlibFlatSysInfo {
    Box::into_raw(Box::new(info)).cast()
}

/// # Safety
/// `ptr` must be null or from `flat_sysinfo_into_ptr` in this module and not
/// yet freed.
unsafe fn ptr_to_flat_sysinfo<'a>(ptr: *const RpodlibFlatSysInfo) -> Option<&'a FlatSysInfo> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: every non-null RpodlibFlatSysInfo pointer originates from
    // `flat_sysinfo_into_ptr` (Box<FlatSysInfo> raw pointer).
    Some(unsafe { &*ptr.cast::<FlatSysInfo>() })
}

/// # Safety
/// `ptr` must be null or from `flat_sysinfo_into_ptr` and not yet freed.
unsafe fn ptr_to_flat_sysinfo_mut<'a>(ptr: *mut RpodlibFlatSysInfo) -> Option<&'a mut FlatSysInfo> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { &mut *ptr.cast::<FlatSysInfo>() })
}

// ---------------------------------------------------------------------------
// ItunesDb opaque handle — heap-allocated ItunesDb
// ---------------------------------------------------------------------------

/// Opaque handle for a parsed iTunesDB.
///
/// Created by [`rpodlib_itunesdb_parse`]; freed by [`rpodlib_itunesdb_free`].
/// The caller owns the allocation between those two calls.
///
/// [`RpodlibTrack`] and [`RpodlibPlaylist`] pointers obtained from this
/// database are borrowed — they are valid only while the owning
/// `RpodlibItunesDb` is alive.
#[repr(C)]
pub struct RpodlibItunesDb {
    _opaque: [u8; 0],
}

fn itunesdb_into_ptr(db: ItunesDb) -> *mut RpodlibItunesDb {
    Box::into_raw(Box::new(db)).cast()
}

/// # Safety
/// `ptr` must be null or have been produced by `itunesdb_into_ptr` and not
/// yet freed.
unsafe fn ptr_to_itunesdb<'a>(ptr: *const RpodlibItunesDb) -> Option<&'a ItunesDb> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: every non-null RpodlibItunesDb pointer originates from
    // `itunesdb_into_ptr`, which stores a `Box<ItunesDb>` raw pointer.
    Some(unsafe { &*ptr.cast::<ItunesDb>() })
}

/// # Safety
/// `ptr` must be null or have been produced by `itunesdb_into_ptr` and not
/// yet freed.
unsafe fn ptr_to_itunesdb_mut<'a>(ptr: *mut RpodlibItunesDb) -> Option<&'a mut ItunesDb> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { &mut *ptr.cast::<ItunesDb>() })
}

/// Opaque handle for a single `Track` record borrowed from an `ItunesDb`.
///
/// Do **not** free these pointers.  Their lifetime is the lifetime of the
/// owning `RpodlibItunesDb` handle.
#[repr(C)]
pub struct RpodlibTrack {
    _opaque: [u8; 0],
}

fn track_to_ptr(track: &Track) -> *const RpodlibTrack {
    (track as *const Track).cast()
}

/// # Safety
/// `ptr` must be null or a pointer obtained from `track_to_ptr` whose
/// underlying `ItunesDb` is still alive.
unsafe fn ptr_to_track<'a>(ptr: *const RpodlibTrack) -> Option<&'a Track> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: see `track_to_ptr`.
    Some(unsafe { &*ptr.cast::<Track>() })
}

/// Opaque handle for a single `Playlist` record borrowed from an `ItunesDb`.
///
/// Do **not** free these pointers.  Their lifetime is the lifetime of the
/// owning `RpodlibItunesDb` handle.
#[repr(C)]
pub struct RpodlibPlaylist {
    _opaque: [u8; 0],
}

fn playlist_to_ptr(pl: &Playlist) -> *const RpodlibPlaylist {
    (pl as *const Playlist).cast()
}

/// # Safety
/// `ptr` must be null or a pointer obtained from `playlist_to_ptr` whose
/// underlying `ItunesDb` is still alive.
unsafe fn ptr_to_playlist<'a>(ptr: *const RpodlibPlaylist) -> Option<&'a Playlist> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: see `playlist_to_ptr`.
    Some(unsafe { &*ptr.cast::<Playlist>() })
}

/// Opaque handle for an owned list of sorted track pointers.
///
/// Track pointers inside the list are borrowed from the originating
/// `RpodlibItunesDb`; the database **must** outlive this list.
/// Created by [`rpodlib_itunesdb_sorted_playlist_tracks`]; freed by
/// [`rpodlib_track_list_free`].
#[repr(C)]
pub struct RpodlibTrackList {
    _opaque: [u8; 0],
}

fn track_list_into_ptr(list: Vec<*const Track>) -> *mut RpodlibTrackList {
    Box::into_raw(Box::new(list)).cast()
}

/// # Safety
/// `ptr` must be null or have been produced by `track_list_into_ptr` and not
/// yet freed.
unsafe fn ptr_to_track_list<'a>(ptr: *const RpodlibTrackList) -> Option<&'a Vec<*const Track>> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: see `track_list_into_ptr`.
    Some(unsafe { &*ptr.cast::<Vec<*const Track>>() })
}

/// Opaque handle for a `Track` that has been constructed but not yet added to
/// any database.
///
/// Created by [`rpodlib_track_new`]; freed by [`rpodlib_track_free`] or
/// consumed (ownership transferred) by [`rpodlib_itunesdb_add_track`].
///
/// After `rpodlib_itunesdb_add_track` returns, the `RpodlibOwnedTrack` pointer
/// is no longer valid — do **not** free it.
#[repr(C)]
pub struct RpodlibOwnedTrack {
    _opaque: [u8; 0],
}

fn owned_track_into_ptr(t: Track) -> *mut RpodlibOwnedTrack {
    Box::into_raw(Box::new(t)).cast()
}

/// # Safety
/// `ptr` must be null or have been produced by `owned_track_into_ptr` and not
/// yet consumed by `rpodlib_itunesdb_add_track` or freed.
unsafe fn ptr_to_owned_track_mut<'a>(ptr: *mut RpodlibOwnedTrack) -> Option<&'a mut Track> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: every non-null RpodlibOwnedTrack pointer originates from
    // `owned_track_into_ptr`, which stores a `Box<Track>` raw pointer.
    Some(unsafe { &mut *ptr.cast::<Track>() })
}

// ---------------------------------------------------------------------------
// ChapterData opaque handles
// ---------------------------------------------------------------------------

/// Opaque handle for a `ChapterData` value.
///
/// **Owned** (created by [`rpodlib_chapterdata_new`]): must be freed with
/// [`rpodlib_chapterdata_free`], or ownership can be transferred to a track
/// via [`rpodlib_owned_track_set_chapterdata`].
///
/// **Borrowed** (returned by [`rpodlib_track_chapterdata`]): valid only while
/// the owning `RpodlibItunesDb` is alive.  Do **not** free borrowed pointers.
#[repr(C)]
pub struct RpodlibChapterData {
    _opaque: [u8; 0],
}

fn chapterdata_into_ptr(cd: crate::chapterdata::ChapterData) -> *mut RpodlibChapterData {
    Box::into_raw(Box::new(cd)).cast()
}

fn chapterdata_to_ptr(cd: &crate::chapterdata::ChapterData) -> *const RpodlibChapterData {
    (cd as *const crate::chapterdata::ChapterData).cast()
}

/// # Safety
/// `ptr` must be null, a pointer produced by `chapterdata_into_ptr` (owned),
/// or a pointer produced by `chapterdata_to_ptr` (borrowed).
unsafe fn ptr_to_chapterdata<'a>(
    ptr: *const RpodlibChapterData,
) -> Option<&'a crate::chapterdata::ChapterData> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { &*ptr.cast::<crate::chapterdata::ChapterData>() })
}

/// # Safety
/// `ptr` must be null or a pointer produced by `chapterdata_into_ptr` (owned).
unsafe fn ptr_to_chapterdata_mut<'a>(
    ptr: *mut RpodlibChapterData,
) -> Option<&'a mut crate::chapterdata::ChapterData> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { &mut *ptr.cast::<crate::chapterdata::ChapterData>() })
}

// ---------------------------------------------------------------------------
// OwnedPlaylist opaque handles
// ---------------------------------------------------------------------------

/// Opaque handle for a `Playlist` that has been constructed but not yet added
/// to any database.
///
/// Created by [`rpodlib_playlist_new`]; freed by [`rpodlib_playlist_free`] or
/// consumed (ownership transferred) by [`rpodlib_itunesdb_playlist_add`].
///
/// After `rpodlib_itunesdb_playlist_add` returns, the `RpodlibOwnedPlaylist`
/// pointer is no longer valid — do **not** free it.
#[repr(C)]
pub struct RpodlibOwnedPlaylist {
    _opaque: [u8; 0],
}

fn owned_playlist_into_ptr(p: Playlist) -> *mut RpodlibOwnedPlaylist {
    Box::into_raw(Box::new(p)).cast()
}

// ---------------------------------------------------------------------------
// Image/hash C structs
// ---------------------------------------------------------------------------

/// Parsed `mhni` image item metadata.
///
/// Filled by [`rpodlib_ipod_image_from_mhni`]. The format fields mirror the
/// resolved `Itdb_ArtworkFormat`; the trailing fields mirror
/// `Itdb_Thumb_Ipod_Item` values from the `mhni` record.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RpodlibIpodImageItem {
    pub format_id: i32,
    pub format_width: i32,
    pub format_height: i32,
    pub thumb_format: i32,
    pub padding: i32,
    pub crop: i32,
    pub rotation: i32,
    pub back_color: [u8; 4],
    pub display_width: i32,
    pub interlaced: i32,
    pub color_adjustment: i32,
    pub gamma: f64,
    pub associated_format: i32,
    pub row_bytes_alignment: i32,
    pub offset: u32,
    pub size: u32,
    pub width: i16,
    pub height: i16,
    pub horizontal_padding: i16,
    pub vertical_padding: i16,
}

impl Default for RpodlibIpodImageItem {
    fn default() -> Self {
        Self {
            format_id: 0,
            format_width: 0,
            format_height: 0,
            thumb_format: 0,
            padding: 0,
            crop: 0,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: 0,
            color_adjustment: 0,
            gamma: 0.0,
            associated_format: 0,
            row_bytes_alignment: 0,
            offset: 0,
            size: 0,
            width: 0,
            height: 0,
            horizontal_padding: 0,
            vertical_padding: 0,
        }
    }
}

fn image_item_to_c(item: IpodImageItem) -> RpodlibIpodImageItem {
    RpodlibIpodImageItem {
        format_id: item.format.format_id,
        format_width: item.format.width,
        format_height: item.format.height,
        thumb_format: item.format.format.as_libgpod_value(),
        padding: item.format.padding,
        crop: item.format.crop as i32,
        rotation: item.format.rotation,
        back_color: item.format.back_color,
        display_width: item.format.display_width,
        interlaced: item.format.interlaced as i32,
        color_adjustment: item.format.color_adjustment,
        gamma: item.format.gamma,
        associated_format: item.format.associated_format,
        row_bytes_alignment: item.format.row_bytes_alignment,
        offset: item.offset,
        size: item.size,
        width: item.width,
        height: item.height,
        horizontal_padding: item.horizontal_padding,
        vertical_padding: item.vertical_padding,
    }
}

// ---------------------------------------------------------------------------
// SortOrder — integer constants and converter
// ---------------------------------------------------------------------------

/// Values for the `sort_order` parameter of
/// [`rpodlib_itunesdb_sorted_playlist_tracks`].
///
/// Match the `RPODLIB_SORT_*` constants in `rpodlib.h`.
pub const RPODLIB_SORT_TITLE: i32 = 0;
pub const RPODLIB_SORT_ALBUM: i32 = 1;
pub const RPODLIB_SORT_ARTIST: i32 = 2;
pub const RPODLIB_SORT_GENRE: i32 = 3;
pub const RPODLIB_SORT_MOST_RECENTLY_ADDED: i32 = 4;
pub const RPODLIB_SORT_LEAST_RECENTLY_ADDED: i32 = 5;
pub const RPODLIB_SORT_MOST_OFTEN_PLAYED: i32 = 6;
pub const RPODLIB_SORT_LEAST_OFTEN_PLAYED: i32 = 7;
pub const RPODLIB_SORT_MOST_RECENTLY_PLAYED: i32 = 8;
pub const RPODLIB_SORT_LEAST_RECENTLY_PLAYED: i32 = 9;
pub const RPODLIB_SORT_HIGHEST_RATING: i32 = 10;
pub const RPODLIB_SORT_LOWEST_RATING: i32 = 11;

fn sort_order_from_c(v: i32) -> Option<SortOrder> {
    match v {
        RPODLIB_SORT_TITLE => Some(SortOrder::Title),
        RPODLIB_SORT_ALBUM => Some(SortOrder::Album),
        RPODLIB_SORT_ARTIST => Some(SortOrder::Artist),
        RPODLIB_SORT_GENRE => Some(SortOrder::Genre),
        RPODLIB_SORT_MOST_RECENTLY_ADDED => Some(SortOrder::MostRecentlyAdded),
        RPODLIB_SORT_LEAST_RECENTLY_ADDED => Some(SortOrder::LeastRecentlyAdded),
        RPODLIB_SORT_MOST_OFTEN_PLAYED => Some(SortOrder::MostOftenPlayed),
        RPODLIB_SORT_LEAST_OFTEN_PLAYED => Some(SortOrder::LeastOftenPlayed),
        RPODLIB_SORT_MOST_RECENTLY_PLAYED => Some(SortOrder::MostRecentlyPlayed),
        RPODLIB_SORT_LEAST_RECENTLY_PLAYED => Some(SortOrder::LeastRecentlyPlayed),
        RPODLIB_SORT_HIGHEST_RATING => Some(SortOrder::HighestRating),
        RPODLIB_SORT_LOWEST_RATING => Some(SortOrder::LowestRating),
        _ => None,
    }
}

/// Convert an `Option<&str>` to a heap-allocated `*mut c_char`, or null.
fn opt_str_to_ptr(s: Option<&str>) -> *mut c_char {
    s.and_then(|s| CString::new(s).ok())
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

// ---------------------------------------------------------------------------
// String memory management
// ---------------------------------------------------------------------------

/// Free a string returned by any `rpodlib_*` function.  Passing `NULL` is a
/// no-op.
///
/// # Safety
/// `s` must be null or a pointer previously returned by a `rpodlib_*` function
/// with a `*mut c_char` return type.  Do not free the same pointer twice.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_string_free(s: *mut c_char) {
    if !s.is_null() {
        // SAFETY: `s` was produced by `CString::into_raw()` inside this crate.
        drop(unsafe { CString::from_raw(s) });
    }
}

// ---------------------------------------------------------------------------
// IpodInfo lookup
// ---------------------------------------------------------------------------

/// Look up model info by abbreviated model number (e.g. `"A350"` or `"MA350"`).
///
/// Returns a borrowed pointer into the static info table, or `NULL` if not
/// found.  Do not free.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_from_model_number(
    model_number: *const c_char,
) -> *const RpodlibIpodInfo {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `model_number` is a caller-supplied NUL-terminated C string.
        let s = unsafe { cstr_to_str(model_number) }?;
        Some(info_to_ptr(ipod_info_from_model_number(s)?))
    })
}

/// Look up model info from the last three bytes of a serial number string.
///
/// Returns a borrowed pointer into the static info table, or `NULL` if not
/// found.  Do not free.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_from_serial(serial: *const c_char) -> *const RpodlibIpodInfo {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `serial` is a caller-supplied NUL-terminated C string.
        let s = unsafe { cstr_to_str(serial) }?;
        Some(info_to_ptr(ipod_info_from_serial(s)?))
    })
}

/// Resolve device identity like libgpod's `itdb_device_get_ipod_info`.
///
/// Either argument may be `NULL`.  Never returns `NULL`; falls back to
/// `INVALID_IPOD_INFO` or `UNKNOWN_IPOD_INFO`.  Do not free.
#[no_mangle]
pub extern "C" fn rpodlib_resolve_ipod_info(
    sysinfo_serial: *const c_char,
    model_num_str: *const c_char,
) -> *const RpodlibIpodInfo {
    catching(info_to_ptr(&INVALID_IPOD_INFO), || {
        // SAFETY: both are caller-supplied NUL-terminated C strings or null.
        let serial = unsafe { cstr_to_str(sysinfo_serial) };
        let model = unsafe { cstr_to_str(model_num_str) };
        info_to_ptr(resolve_ipod_info(serial, model))
    })
}

/// Return the `INVALID_IPOD_INFO` sentinel.  Do not free.
#[no_mangle]
pub extern "C" fn rpodlib_invalid_ipod_info() -> *const RpodlibIpodInfo {
    info_to_ptr(&INVALID_IPOD_INFO)
}

/// Return the `UNKNOWN_IPOD_INFO` sentinel.  Do not free.
#[no_mangle]
pub extern "C" fn rpodlib_unknown_ipod_info() -> *const RpodlibIpodInfo {
    info_to_ptr(&UNKNOWN_IPOD_INFO)
}

// ---------------------------------------------------------------------------
// IpodInfo field getters
// ---------------------------------------------------------------------------

/// Return the abbreviated model number string (e.g. `"A350"`).
///
/// Returns a heap-allocated string.  Free with `rpodlib_string_free`.
/// Returns `NULL` on null `info`.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_model_number(info: *const RpodlibIpodInfo) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `info` is either null or produced by `info_to_ptr`.
        let info = unsafe { ptr_to_info(info) }?;
        CString::new(info.model_number).ok().map(CString::into_raw)
    })
}

/// Return storage capacity in gigabytes.  Returns `0.0` on null `info`.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_capacity_gb(info: *const RpodlibIpodInfo) -> f64 {
    catching(0.0, || {
        // SAFETY: `info` is either null or produced by `info_to_ptr`.
        unsafe { ptr_to_info(info) }.map_or(0.0, |i| i.capacity_gb)
    })
}

/// Return the `IpodModel` discriminant as `int32_t` (matches `Itdb_IpodModel`).
/// Returns `0` (`ITDB_IPOD_MODEL_INVALID`) on null `info`.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_model(info: *const RpodlibIpodInfo) -> i32 {
    catching(0, || {
        // SAFETY: `info` is either null or produced by `info_to_ptr`.
        unsafe { ptr_to_info(info) }.map_or(0, |i| i.model.as_libgpod_value())
    })
}

/// Return the `IpodGeneration` discriminant as `int32_t` (matches
/// `Itdb_IpodGeneration`).  Returns `0` on null `info`.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_generation(info: *const RpodlibIpodInfo) -> i32 {
    catching(0, || {
        // SAFETY: `info` is either null or produced by `info_to_ptr`.
        unsafe { ptr_to_info(info) }.map_or(0, |i| i.generation.as_libgpod_value())
    })
}

/// Return the human-readable model name for a libgpod `Itdb_IpodModel` discriminant.
///
/// Mirrors `itdb_info_get_ipod_model_name_string()` from `itdb_device.c`.
/// Returns a heap-allocated NUL-terminated string or NULL for an unknown value.
/// Free with [`rpodlib_string_free`].
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_model_name_string(model: i32) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        let m = IpodModel::from_libgpod_value(model)?;
        CString::new(m.name_string()).ok().map(CString::into_raw)
    })
}

/// Return the human-readable generation name for a libgpod `Itdb_IpodGeneration` discriminant.
///
/// Mirrors `itdb_info_get_ipod_generation_string()` from `itdb_device.c`.
/// Returns a heap-allocated NUL-terminated string or NULL for an unknown value.
/// Free with [`rpodlib_string_free`].
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_generation_name_string(generation: i32) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        let g = IpodGeneration::from_libgpod_value(generation)?;
        CString::new(g.name_string()).ok().map(CString::into_raw)
    })
}

/// Return the number of `Fnn` music subdirectories.  Returns `0` on null `info`.
#[no_mangle]
pub extern "C" fn rpodlib_ipod_info_musicdirs(info: *const RpodlibIpodInfo) -> u16 {
    catching(0, || {
        // SAFETY: `info` is either null or produced by `info_to_ptr`.
        unsafe { ptr_to_info(info) }.map_or(0, |i| i.musicdirs)
    })
}

// ---------------------------------------------------------------------------
// Generation-based device capability queries (no SysInfoExtended)
// ---------------------------------------------------------------------------

/// Returns `1` if the generation supports cover-art, `0` otherwise.
/// Returns `0` for unknown generation values.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_artwork(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_artwork() as i32)
    })
}

/// Returns `1` if the generation supports photo sync, `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_photo(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_photo() as i32)
    })
}

/// Returns `1` if the generation supports chapter images, `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_chapter_image(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_chapter_image() as i32)
    })
}

/// Returns `1` if the generation supports video, `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_video(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_video() as i32)
    })
}

/// Returns `1` if the generation supports podcasts, `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_podcast(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_podcast() as i32)
    })
}

/// Returns `1` if the generation supports the SQLite database format,
/// `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_sqlite(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_sqlite() as i32)
    })
}

/// Returns `1` if the generation supports sparse artwork, `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_supports_sparse_artwork(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.supports_sparse_artwork() as i32)
    })
}

/// Returns `1` if the generation is a Shuffle model, `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_is_shuffle(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.is_shuffle() as i32)
    })
}

/// Returns `1` if the generation belongs to the iPhone/iPod touch/iPad family,
/// `0` otherwise.
#[no_mangle]
pub extern "C" fn rpodlib_generation_is_iphone_family(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.is_iphone_family() as i32)
    })
}

/// Return the shadow-DB version as an `int32_t` libgpod value (0 = unknown,
/// 1 = v1, 2 = v2).  Returns `0` for unknown generation values.
#[no_mangle]
pub extern "C" fn rpodlib_generation_shadow_db_version(generation: i32) -> i32 {
    catching(0, || {
        generation_caps(generation).map_or(0, |c| c.shadow_db_version().as_libgpod_value())
    })
}

/// Return the checksum type as a libgpod `ItdbChecksumType` value.
///
/// -1 = unknown, 0 = none, 1 = hash58, 2 = hash72, 3 = hashAB.  Returns `0`
/// for unknown generation values, matching libgpod's generation fallback path.
#[no_mangle]
pub extern "C" fn rpodlib_generation_checksum_type(generation: i32) -> i32 {
    catching(0, || {
        IpodGeneration::from_libgpod_value(generation).map_or(0, |gen| {
            gen.checksum_type_without_sysinfo().as_libgpod_value()
        })
    })
}

// ---------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------

/// Convert a filesystem-style path to libgpod's colon-separated iPod path.
/// Returns NULL when `filename` is NULL or contains invalid UTF-8.
#[no_mangle]
pub extern "C" fn rpodlib_filename_fs_to_ipod(filename: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `filename` is a caller-supplied NUL-terminated C string.
        let filename = unsafe { cstr_to_str(filename) }?;
        Some(opt_str_to_ptr(Some(&filename_fs_to_ipod(filename))))
    })
}

/// Convert libgpod's colon-separated iPod path to a filesystem-style path.
/// Returns NULL when `ipod_file` is NULL or contains invalid UTF-8.
#[no_mangle]
pub extern "C" fn rpodlib_filename_ipod_to_fs(ipod_file: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `ipod_file` is a caller-supplied NUL-terminated C string.
        let ipod_file = unsafe { cstr_to_str(ipod_file) }?;
        Some(opt_str_to_ptr(Some(&filename_ipod_to_fs(ipod_file))))
    })
}

/// Return the control directory path for the mountpoint.
///
/// Returns a heap-allocated NUL-terminated string, or `NULL` on failure.
/// Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_control_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_control_dir(mp)))
    })
}

/// Return the `iTunes` subdirectory under the control directory.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_itunes_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_itunes_dir(mp)))
    })
}

/// Return the `Music` subdirectory under the control directory.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_music_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_music_dir(mp)))
    })
}

/// Return the `Device` subdirectory under the control directory.
///
/// Mirrors `itdb_get_device_dir()`.
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_device_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_device_dir(mp)))
    })
}

/// Return the `Artwork` subdirectory under the control directory.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_artwork_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_artwork_dir(mp)))
    })
}

/// Return the `Photos` directory under the mountpoint.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_photos_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_photos_dir(mp)))
    })
}

/// Return the `Photos/Thumbs` directory under the mountpoint.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_photos_thumb_dir(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_photos_thumb_dir(mp)))
    })
}

/// Return the path to `iTunesCDB` (preferred) or `iTunesDB`.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_itunesdb_path(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_itunesdb_path(mp)))
    })
}

/// Return the path to `iTunesCDB` if it exists.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_itunescdb_path(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_itunescdb_path(mp)))
    })
}

/// Return the path to `iTunesSD` if it exists.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_itunessd_path(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_itunessd_path(mp)))
    })
}

/// Return the path to `ArtworkDB` if it exists.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_artworkdb_path(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_artworkdb_path(mp)))
    })
}

/// Return the path to `Photo Database` if it exists.
///
/// Returns a heap-allocated string or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_photodb_path(mountpoint: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(get_photodb_path(mp)))
    })
}

/// Resolve a filename inside `dir` using libgpod's case-repair rules.
///
/// Returns a heap-allocated path or `NULL`.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_get_path(dir: *const c_char, file: *const c_char) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `dir` and `file` are caller-supplied NUL-terminated C strings.
        let dir_str = unsafe { cstr_to_str(dir) }?;
        let file_str = unsafe { cstr_to_str(file) }?;
        Some(pathbuf_to_ptr(get_path(dir_str, file_str)))
    })
}

/// Count consecutive `Fnn` entries under the mountpoint's Music directory.
///
/// Returns `0` if the Music directory is absent or `mountpoint` is null.
#[no_mangle]
pub extern "C" fn rpodlib_musicdirs_number_by_mountpoint(mountpoint: *const c_char) -> u32 {
    catching_opt(0u32, || {
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        u32::try_from(musicdirs_number_by_mountpoint(mp)).ok()
    })
}

/// Query filesystem capacity and free space in bytes.
///
/// Returns 1 on success, or 0 without changing either output on failure.
/// On Windows free space is available to the calling user; on Unix it is
/// the filesystem's total free space, matching libgpod.
///
/// # Safety
/// `mountpoint` must be null or a valid NUL-terminated UTF-8 string. Each
/// non-null output must point to writable, aligned `u64` storage.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_storage_info(
    mountpoint: *const c_char,
    capacity: *mut u64,
    free: *mut u64,
) -> i32 {
    catching_opt(0, || {
        if capacity.is_null() || free.is_null() {
            return None;
        }
        // SAFETY: the caller guarantees mountpoint is null or a valid C string.
        let mountpoint = unsafe { cstr_to_str(mountpoint) }?;
        let info = crate::storage::storage_info(mountpoint).ok()?;
        // SAFETY: both non-null output pointers are writable and aligned.
        unsafe {
            capacity.write(info.capacity);
            free.write(info.free);
        }
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// Timezone
// ---------------------------------------------------------------------------

/// Read the UTC timezone offset in seconds from an iPod `Preferences` file.
///
/// Returns the offset in seconds, or `INT32_MIN` when:
/// - `prefs_path` is `NULL`
/// - the file cannot be opened or read
/// - the file size is not recognised
/// - the computed offset is outside the ±12-hour guard range
#[no_mangle]
pub extern "C" fn rpodlib_read_prefs_timezone(prefs_path: *const c_char) -> i32 {
    const SENTINEL: i32 = i32::MIN;
    catching_opt(SENTINEL, || {
        // SAFETY: `prefs_path` is a caller-supplied NUL-terminated C string.
        let path_str = unsafe { cstr_to_str(prefs_path) }?;
        read_prefs_timezone(std::path::Path::new(path_str)).map(|offset_hours| offset_hours * 3600)
    })
}

// ---------------------------------------------------------------------------
// SysInfo lifecycle
// ---------------------------------------------------------------------------

/// Parse a `SysInfoExtended` XML plist and return an opaque capability handle.
///
/// `xml` must point to `len` bytes of valid UTF-8 XML; it does **not** need a
/// NUL terminator.  Passing `NULL` for `xml` or a zero `len` returns `NULL`.
/// Returns `NULL` on any parse error.
///
/// Free the returned handle with [`rpodlib_sysinfo_free`].
///
/// # Safety
/// `xml` must be a valid pointer to at least `len` readable bytes, or `NULL`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_parse(
    xml: *const c_char,
    len: usize,
) -> *mut RpodlibSysInfo {
    catching_opt(std::ptr::null_mut(), || {
        if xml.is_null() || len == 0 {
            return None;
        }
        // SAFETY: caller guarantees `xml` points to `len` valid bytes.
        let bytes = unsafe { std::slice::from_raw_parts(xml.cast::<u8>(), len) };
        let xml_str = std::str::from_utf8(bytes).ok()?;
        let sysinfo = SysInfoProperties::from_xml(xml_str).ok()?;
        Some(sysinfo_into_ptr(sysinfo))
    })
}

/// Free a `RpodlibSysInfo` handle created by [`rpodlib_sysinfo_parse`].
///
/// Passing `NULL` is a no-op.  Do not call this more than once on the same
/// pointer.
///
/// # Safety
/// `sysinfo` must be `NULL` or a pointer previously returned by
/// [`rpodlib_sysinfo_parse`] that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_free(sysinfo: *mut RpodlibSysInfo) {
    if !sysinfo.is_null() {
        // SAFETY: sysinfo was produced by Box::into_raw inside sysinfo_into_ptr.
        drop(unsafe { Box::from_raw(sysinfo.cast::<SysInfoProperties>()) });
    }
}

// ---------------------------------------------------------------------------
// SysInfo property accessors
// ---------------------------------------------------------------------------
//
// These mirror `itdb_sysinfo_properties_get_*` from `itdb_sysinfo_extended_parser.c`.
// All string-returning functions return a heap-allocated copy; free with
// `rpodlib_string_free`.  NULL input always returns NULL / 0.

/// Returns the iPod serial number from `sysinfo`, or NULL.
///
/// Free the returned string with [`rpodlib_string_free`].
///
/// # Safety
/// `sysinfo` must be NULL or a pointer from [`rpodlib_sysinfo_parse`] that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_serial_number(
    sysinfo: *const RpodlibSysInfo,
) -> *mut c_char {
    // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
    match unsafe { ptr_to_sysinfo(sysinfo) } {
        Some(s) => opt_str_to_ptr(s.serial_number()),
        None => std::ptr::null_mut(),
    }
}

/// Returns the iPod FireWire / device GUID from `sysinfo`, or NULL.
///
/// The firewire ID is also set on USB iPods and is needed to generate the
/// checksum for iPod Classic / Nano Video databases.
///
/// Free the returned string with [`rpodlib_string_free`].
///
/// # Safety
/// `sysinfo` must be NULL or a pointer from [`rpodlib_sysinfo_parse`] that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_firewire_id(
    sysinfo: *const RpodlibSysInfo,
) -> *mut c_char {
    // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
    match unsafe { ptr_to_sysinfo(sysinfo) } {
        Some(s) => opt_str_to_ptr(s.firewire_id()),
        None => std::ptr::null_mut(),
    }
}

/// Returns the iPod firmware version string from `sysinfo` (`VisibleBuildID`), or NULL.
///
/// Free the returned string with [`rpodlib_string_free`].
///
/// # Safety
/// `sysinfo` must be NULL or a pointer from [`rpodlib_sysinfo_parse`] that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_firmware_version(
    sysinfo: *const RpodlibSysInfo,
) -> *mut c_char {
    // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
    match unsafe { ptr_to_sysinfo(sysinfo) } {
        Some(s) => opt_str_to_ptr(s.firmware_version()),
        None => std::ptr::null_mut(),
    }
}

/// Returns the `FamilyID` integer from `sysinfo`, or 0 on NULL input.
///
/// # Safety
/// `sysinfo` must be NULL or a pointer from [`rpodlib_sysinfo_parse`] that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_family_id(sysinfo: *const RpodlibSysInfo) -> i32 {
    // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
    match unsafe { ptr_to_sysinfo(sysinfo) } {
        Some(s) => s.family_id,
        None => 0,
    }
}

/// Returns the `DBVersion` integer from `sysinfo`, or 0 on NULL input.
///
/// # Safety
/// `sysinfo` must be NULL or a pointer from [`rpodlib_sysinfo_parse`] that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_db_version(sysinfo: *const RpodlibSysInfo) -> i32 {
    // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
    match unsafe { ptr_to_sysinfo(sysinfo) } {
        Some(s) => s.db_version,
        None => 0,
    }
}

/// Returns the shadow DB version integer from `sysinfo`, or 0 on NULL input.
///
/// Unlike [`rpodlib_device_caps_shadow_db_version`] this is a direct field
/// read with no generation fallback.
///
/// # Safety
/// `sysinfo` must be NULL or a pointer from [`rpodlib_sysinfo_parse`] that
/// has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_sysinfo_shadow_db_version(sysinfo: *const RpodlibSysInfo) -> i32 {
    // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
    match unsafe { ptr_to_sysinfo(sysinfo) } {
        Some(s) => s.shadowdb_version,
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// SysInfo-aware device capability queries
// ---------------------------------------------------------------------------
//
// These mirror the `rpodlib_generation_*` family but accept an optional parsed
// `SysInfoExtended` handle.  When `sysinfo` is non-null its data takes
// precedence over generation-based fallbacks, matching
// `itdb_device_supports_*` in libgpod.  Pass `NULL` for `sysinfo` to get
// generation-only answers identical to `rpodlib_generation_*`.

/// Returns 1 if the device supports cover-art, 0 otherwise.
///
/// `sysinfo` may be NULL (generation-only fallback).
/// Returns 0 for unknown generation values.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_artwork(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_artwork() as i32)
    })
}

/// Returns 1 if the device supports photo sync, 0 otherwise.
///
/// `sysinfo` may be NULL.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_photo(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_photo() as i32)
    })
}

/// Returns 1 if the device supports chapter images, 0 otherwise.
///
/// `sysinfo` may be NULL.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_chapter_image(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_chapter_image() as i32)
    })
}

/// Returns 1 if the device supports video playback, 0 otherwise.
///
/// `sysinfo` may be NULL.  Video support is determined by generation only.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_video(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_video() as i32)
    })
}

/// Returns 1 if the device supports podcasts, 0 otherwise.
///
/// `sysinfo` may be NULL.  When sysinfo is present its `PodcastsSupported`
/// field takes precedence.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_podcast(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_podcast() as i32)
    })
}

/// Returns 1 if the device supports the SQLite database format, 0 otherwise.
///
/// `sysinfo` may be NULL.  When sysinfo is present its `SQLiteDB` field takes
/// precedence over the generation fallback.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_sqlite(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_sqlite() as i32)
    })
}

/// Returns 1 if the device supports sparse artwork, 0 otherwise.
///
/// `sysinfo` may be NULL.  A true sysinfo `SupportsSparseArtwork` wins;
/// otherwise the generation fallback may still report support.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_supports_sparse_artwork(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.supports_sparse_artwork() as i32)
    })
}

/// Returns 1 if the device is a Shuffle model, 0 otherwise.
///
/// `sysinfo` may be NULL.  Shuffle detection is generation-only.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_is_shuffle(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.is_shuffle() as i32)
    })
}

/// Returns 1 if the device belongs to the iPhone/iPod touch/iPad family, 0
/// otherwise.
///
/// `sysinfo` may be NULL.  When sysinfo is present a `FamilyID >= 10000`
/// indicates iPhone-family, otherwise the generation fallback is used.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_is_iphone_family(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.is_iphone_family() as i32)
    })
}

/// Return the shadow-DB version as an `int32_t` libgpod value.
///
/// 0 = unknown, 1 = v1, 2 = v2.  `sysinfo` may be NULL.  A non-zero
/// `ShadowDBVersion` in sysinfo takes precedence; zero falls back by
/// generation.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_shadow_db_version(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.shadow_db_version().as_libgpod_value())
    })
}

/// Return the checksum type as a libgpod `ItdbChecksumType` value.
///
/// -1 = unknown, 0 = none, 1 = hash58, 2 = hash72, 3 = hashAB.  When sysinfo
/// is present its `DBVersion` field takes precedence over generation fallback.
#[no_mangle]
pub extern "C" fn rpodlib_device_caps_checksum_type(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> i32 {
    catching_opt(0, || {
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        Some(caps.checksum_type().as_libgpod_value())
    })
}

// ---------------------------------------------------------------------------
// Image and hash helpers
// ---------------------------------------------------------------------------

/// Return `G_LITTLE_ENDIAN` (1234) or `G_BIG_ENDIAN` (4321) for a libgpod
/// `ItdbThumbFormat` value. Returns -1 for invalid formats.
#[no_mangle]
pub extern "C" fn rpodlib_thumb_format_byte_order(format: i32) -> i32 {
    catching_opt(-1, || {
        let format = thumb_format_from_c(format)?;
        Some(thumb_format_byte_order(format).as_glib_value())
    })
}

/// Return 1 when the libgpod `ItdbThumbFormat` represents a rotated `_90`
/// format, 0 otherwise. Invalid formats return 0.
#[no_mangle]
pub extern "C" fn rpodlib_thumb_format_is_rotated(format: i32) -> i32 {
    catching_opt(0, || {
        let format = thumb_format_from_c(format)?;
        Some(thumb_format_is_rotated(format) as i32)
    })
}

/// Parse one `mhni` record into image-item metadata.
///
/// Returns 1 when `out_item` is filled, 0 when the record is valid but its
/// format ID is unknown, and -1 on NULL input, invalid generation/byte-order,
/// or parse failure.
///
/// # Safety
/// `mhni` must point to `len` readable bytes. `sysinfo` may be NULL or a live
/// handle from `rpodlib_sysinfo_parse`. `out_item` must point to writable
/// storage for one `RpodlibIpodImageItem`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_ipod_image_from_mhni(
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    mhni: *const u8,
    len: usize,
    byte_order: i32,
    out_item: *mut RpodlibIpodImageItem,
) -> i32 {
    catching_opt(-1, || {
        if out_item.is_null() {
            return None;
        }
        let gen = IpodGeneration::from_libgpod_value(generation)?;
        let byte_order = byte_order_from_c(byte_order)?;
        // SAFETY: caller supplies `mhni`/`len` for a readable buffer.
        let mhni = unsafe { bytes_from_raw(mhni, len) }?;
        // SAFETY: sysinfo is null or from rpodlib_sysinfo_parse and not yet freed.
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(s) => DeviceCapabilities::with_sysinfo(gen, s),
            None => DeviceCapabilities::new(gen),
        };
        let Some(item) = ipod_image_from_mhni(mhni, &caps, byte_order).ok()? else {
            return Some(0);
        };
        // SAFETY: `out_item` is non-null and caller promises writable storage.
        unsafe { *out_item = image_item_to_c(item) };
        Some(1)
    })
}

/// Compute a hash58 HMAC-SHA1 digest for already-normalized iTunesDB data.
///
/// `out_digest20` must point to 20 writable bytes. Returns 1 on success and 0
/// on NULL input, invalid FireWire GUID, or panic.
///
/// # Safety
/// `data` must point to `len` readable bytes. `firewire_id_hex` must be a
/// valid NUL-terminated UTF-8 string. `out_digest20` must point to 20 writable
/// bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash58_checksum(
    firewire_id_hex: *const c_char,
    data: *const u8,
    len: usize,
    out_digest20: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies a NUL-terminated GUID string.
        let firewire_id_hex = unsafe { cstr_to_str(firewire_id_hex) }?;
        // SAFETY: caller supplies `data`/`len` for a readable buffer.
        let data = unsafe { bytes_from_raw(data, len) }?;
        let firewire_id = hex_uuid_from_str(firewire_id_hex).ok()?;
        let digest = hash58_checksum(&firewire_id, data);
        // SAFETY: caller supplies 20 writable output bytes.
        unsafe { write_digest_out(out_digest20, &digest) }?;
        Some(1)
    })
}

/// Apply hash58 header mutation and checksum writing to an iTunesDB buffer.
///
/// `out_digest20` may be NULL; when non-NULL it receives the 20-byte digest.
/// Returns 1 on success and 0 on NULL/invalid input or hash failure.
///
/// # Safety
/// `data` must point to `len` writable bytes. `firewire_id_hex` must be a
/// valid NUL-terminated UTF-8 string. If non-NULL, `out_digest20` must point
/// to 20 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_write_hash58(
    data: *mut u8,
    len: usize,
    firewire_id_hex: *const c_char,
    out_digest20: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies a NUL-terminated GUID string.
        let firewire_id_hex = unsafe { cstr_to_str(firewire_id_hex) }?;
        // SAFETY: caller supplies `data`/`len` for a writable buffer.
        let data = unsafe { bytes_from_raw_mut(data, len) }?;
        let digest = write_hash58(data, firewire_id_hex).ok()?;
        if !out_digest20.is_null() {
            // SAFETY: non-null output pointer must reference 20 writable bytes.
            unsafe { write_digest_out(out_digest20, &digest) }?;
        }
        Some(1)
    })
}

/// Compute the normalized iTunesDB SHA-1 input used by hash72 signatures.
///
/// Returns 1 on success and 0 on NULL/invalid input or parse failure.
///
/// # Safety
/// `data` must point to `len` readable bytes. `out_digest20` must point to 20
/// writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash72_itunesdb_sha1(
    data: *const u8,
    len: usize,
    out_digest20: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies `data`/`len` for a readable buffer.
        let data = unsafe { bytes_from_raw(data, len) }?;
        let digest = hash72_itunesdb_sha1(data).ok()?;
        // SAFETY: caller supplies 20 writable output bytes.
        unsafe { write_digest_out(out_digest20, &digest) }?;
        Some(1)
    })
}

/// Compute the normalized iTunesDB SHA-1 input used by hashAB signatures.
///
/// Returns 1 on success and 0 on NULL/invalid input or parse failure.
///
/// # Safety
/// `data` must point to `len` readable bytes. `out_digest20` must point to 20
/// writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hashab_itunesdb_sha1(
    data: *const u8,
    len: usize,
    out_digest20: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies `data`/`len` for a readable buffer.
        let data = unsafe { bytes_from_raw(data, len) }?;
        let digest = hash_ab_itunesdb_sha1(data).ok()?;
        // SAFETY: caller supplies 20 writable output bytes.
        unsafe { write_digest_out(out_digest20, &digest) }?;
        Some(1)
    })
}

/// Recover the 23-byte random component from a 57-byte hashAB signature.
///
/// Direct reconstruction of `get_random_bytes_from_hashAB` from
/// `libhashab_original.so`. Returns 1 on success, 0 on NULL input.
///
/// # Safety
/// `hash_ab57` must point to 57 readable bytes. `out_random23` must point to
/// 23 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash_ab_random_bytes(
    hash_ab57: *const u8,
    out_random23: *mut u8,
) -> i32 {
    catching_opt(0, || {
        if hash_ab57.is_null() || out_random23.is_null() {
            return None;
        }
        // SAFETY: caller supplies exactly 57 readable bytes.
        let signature: [u8; 57] = unsafe { std::slice::from_raw_parts(hash_ab57, 57) }
            .try_into()
            .ok()?;
        let random_bytes = hash_ab_random_bytes(&signature);
        // SAFETY: caller supplies exactly 23 writable bytes.
        unsafe { std::slice::from_raw_parts_mut(out_random23, 23) }.copy_from_slice(&random_bytes);
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// hash72 / hashAB write helpers
// ---------------------------------------------------------------------------

/// Extract IV + random-bytes from a signed device iTunesDB and save a HashInfo
/// file so future calls to `rpodlib_hash72_write_hash` can sign without the
/// device being present.
///
/// `data` / `len` — readable buffer containing the raw iTunesDB bytes.
/// `uuid20` — pointer to exactly 20 bytes of binary UUID (output of
///   `itdb_device_get_hex_uuid`).
/// `hash_info_path` — NUL-terminated path to write the 54-byte HashInfo file.
///
/// Returns 1 if the file was written successfully or already existed, 0 on
/// any error.
///
/// # Safety
/// `data` must point to `len` readable bytes. `uuid20` must point to 20
/// readable bytes. `hash_info_path` must be a valid NUL-terminated UTF-8 path.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash72_extract_hash_info(
    data: *const u8,
    len: usize,
    uuid20: *const u8,
    hash_info_path: *const c_char,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies readable buffer.
        let data = unsafe { bytes_from_raw(data, len) }?;
        // SAFETY: caller supplies 20-byte UUID.
        let uuid: [u8; 20] = unsafe {
            if uuid20.is_null() {
                return None;
            }
            std::slice::from_raw_parts(uuid20, 20)
        }
        .try_into()
        .ok()?;
        // SAFETY: caller supplies NUL-terminated path.
        let path_str = unsafe { cstr_to_str(hash_info_path) }?;
        let path = std::path::Path::new(path_str);
        hash72_extract_hash_info(data, &uuid, path)
            .ok()
            .and_then(|ok| if ok { Some(1) } else { None })
    })
}

/// Compute and write a hash72 signature into an iTunesDB buffer.
///
/// `data` / `len` — writable buffer containing the raw iTunesDB bytes.
/// `uuid20` — pointer to exactly 20 bytes of binary UUID.
/// `hash_info_path` — NUL-terminated path to the HashInfo file.
/// `out_sig46` — if non-NULL, receives the 46-byte signature.
///
/// Returns 1 on success, 0 on error.
///
/// # Safety
/// `data` must point to `len` writable bytes. `uuid20` must point to 20
/// readable bytes. `hash_info_path` must be a valid NUL-terminated UTF-8 path.
/// If non-NULL, `out_sig46` must point to 46 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash72_write_hash(
    data: *mut u8,
    len: usize,
    uuid20: *const u8,
    hash_info_path: *const c_char,
    out_sig46: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies writable buffer.
        let data = unsafe { bytes_from_raw_mut(data, len) }?;
        // SAFETY: caller supplies 20-byte UUID.
        let uuid: [u8; 20] = unsafe {
            if uuid20.is_null() {
                return None;
            }
            std::slice::from_raw_parts(uuid20, 20)
        }
        .try_into()
        .ok()?;
        // SAFETY: caller supplies NUL-terminated path.
        let path_str = unsafe { cstr_to_str(hash_info_path) }?;
        let path = std::path::Path::new(path_str);
        let sig = write_hash72(data, &uuid, path).ok()?;
        if !out_sig46.is_null() {
            // SAFETY: non-null output pointer must reference 46 writable bytes.
            unsafe { std::slice::from_raw_parts_mut(out_sig46, 46) }.copy_from_slice(&sig);
        }
        Some(1)
    })
}

/// Compute and write a hashAB signature into an iTunesDB buffer.
///
/// `data` / `len` — writable buffer containing the raw iTunesDB bytes.
/// `uuid20` — pointer to exactly 20 bytes of binary UUID.
/// `out_sig57` — if non-NULL, receives the 57-byte signature.
///
/// Returns 1 on success, 0 on error.
///
/// # Safety
/// `data` must point to `len` writable bytes. `uuid20` must point to 20
/// readable bytes. If non-NULL, `out_sig57` must point to 57 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash_ab_write_hash(
    data: *mut u8,
    len: usize,
    uuid20: *const u8,
    out_sig57: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies writable buffer.
        let data = unsafe { bytes_from_raw_mut(data, len) }?;
        // SAFETY: caller supplies 20-byte UUID.
        let uuid: [u8; 20] = unsafe {
            if uuid20.is_null() {
                return None;
            }
            std::slice::from_raw_parts(uuid20, 20)
        }
        .try_into()
        .ok()?;
        let sig = write_hash_ab(data, &uuid).ok()?;
        if !out_sig57.is_null() {
            // SAFETY: non-null output pointer must reference 57 writable bytes.
            unsafe { std::slice::from_raw_parts_mut(out_sig57, 57) }.copy_from_slice(&sig);
        }
        Some(1)
    })
}

/// Parse a hex FireWire GUID string (with optional `0x`/`0X` prefix) into a
/// 20-byte binary UUID.  Returns 1 on success, 0 on invalid or NULL input.
///
/// Mirrors `itdb_device_get_hex_uuid()` hex-parsing semantics.
///
/// # Safety
/// `hex_str` must be a valid NUL-terminated UTF-8 string.  `out_uuid20` must
/// point to 20 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hex_uuid_from_str(
    hex_str: *const c_char,
    out_uuid20: *mut u8,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller supplies a NUL-terminated string.
        let s = unsafe { cstr_to_str(hex_str) }?;
        let uuid = hex_uuid_from_str(s).ok()?;
        // SAFETY: caller supplies 20 writable bytes.
        unsafe { write_digest_out(out_uuid20, &uuid) }?;
        Some(1)
    })
}

/// Build a 46-byte hash72 signature from `sha1` + `iv` + `rnd`.
///
/// `sha1_20` — pointer to 20 readable bytes (iTunesDB SHA-1).
/// `iv16`    — pointer to 16 readable bytes (AES IV).
/// `rnd12`   — pointer to 12 readable bytes (random nonce).
/// `out_sig46` — pointer to 46 writable bytes for the output signature.
///
/// Returns 1 on success, 0 on NULL input.
///
/// # Safety
/// All pointer arguments must be valid and of the stated lengths.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash72_generate(
    sha1_20: *const u8,
    iv16: *const u8,
    rnd12: *const u8,
    out_sig46: *mut u8,
) -> i32 {
    catching_opt(0, || {
        if sha1_20.is_null() || iv16.is_null() || rnd12.is_null() || out_sig46.is_null() {
            return None;
        }
        let sha1: [u8; 20] = unsafe { std::slice::from_raw_parts(sha1_20, 20) }
            .try_into()
            .ok()?;
        let iv: [u8; 16] = unsafe { std::slice::from_raw_parts(iv16, 16) }
            .try_into()
            .ok()?;
        let rnd: [u8; 12] = unsafe { std::slice::from_raw_parts(rnd12, 12) }
            .try_into()
            .ok()?;
        let sig = hash72_generate(&sha1, &iv, &rnd);
        unsafe { std::slice::from_raw_parts_mut(out_sig46, 46) }.copy_from_slice(&sig);
        Some(1)
    })
}

/// Recover `(iv, rnd)` from an existing hash72 signature given the SHA-1.
///
/// `sig46`    — pointer to 46 readable bytes (existing hash72 signature).
/// `sha1_20`  — pointer to 20 readable bytes (normalized iTunesDB SHA-1).
/// `out_iv16` — pointer to 16 writable bytes for the recovered IV.
/// `out_rnd12`— pointer to 12 writable bytes for the recovered random nonce.
///
/// Returns 1 on success (signature verified), 0 on NULL/invalid input or
/// verification failure.
///
/// # Safety
/// All pointer arguments must be valid and of the stated lengths.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash72_extract(
    sig46: *const u8,
    sha1_20: *const u8,
    out_iv16: *mut u8,
    out_rnd12: *mut u8,
) -> i32 {
    catching_opt(0, || {
        if sig46.is_null() || sha1_20.is_null() || out_iv16.is_null() || out_rnd12.is_null() {
            return None;
        }
        let sig: [u8; 46] = unsafe { std::slice::from_raw_parts(sig46, 46) }
            .try_into()
            .ok()?;
        let sha1: [u8; 20] = unsafe { std::slice::from_raw_parts(sha1_20, 20) }
            .try_into()
            .ok()?;
        let (iv, rnd) = hash72_extract(&sig, &sha1)?;
        unsafe { std::slice::from_raw_parts_mut(out_iv16, 16) }.copy_from_slice(&iv);
        unsafe { std::slice::from_raw_parts_mut(out_rnd12, 12) }.copy_from_slice(&rnd);
        Some(1)
    })
}

/// Read the HashInfo file and compute a 46-byte hash72 signature for `sha1`.
///
/// `sha1_20`        — pointer to 20 readable bytes.
/// `uuid20`         — pointer to 20 readable bytes (binary UUID).
/// `hash_info_path` — NUL-terminated path to the HashInfo file.
/// `out_sig46`      — pointer to 46 writable bytes for the output signature.
///
/// Returns 1 on success, 0 on NULL/invalid input or missing HashInfo file.
///
/// # Safety
/// `sha1_20` and `uuid20` must each point to 20 readable bytes.
/// `hash_info_path` must be a valid NUL-terminated UTF-8 path.
/// `out_sig46` must point to 46 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash72_compute_hash_for_sha1(
    sha1_20: *const u8,
    uuid20: *const u8,
    hash_info_path: *const c_char,
    out_sig46: *mut u8,
) -> i32 {
    catching_opt(0, || {
        if sha1_20.is_null() || uuid20.is_null() || out_sig46.is_null() {
            return None;
        }
        let sha1: [u8; 20] = unsafe { std::slice::from_raw_parts(sha1_20, 20) }
            .try_into()
            .ok()?;
        let uuid: [u8; 20] = unsafe { std::slice::from_raw_parts(uuid20, 20) }
            .try_into()
            .ok()?;
        let path_str = unsafe { cstr_to_str(hash_info_path) }?;
        let path = std::path::Path::new(path_str);
        let sig = hash72_compute_hash_for_sha1(&sha1, &uuid, path).ok()?;
        unsafe { std::slice::from_raw_parts_mut(out_sig46, 46) }.copy_from_slice(&sig);
        Some(1)
    })
}

/// Build a 57-byte hashAB signature from `sha1` + `uuid`.
///
/// Runs the bundled `calcHashAB.wasm` signer. Returns 1 on success, 0 on
/// NULL input or WASM execution failure.
///
/// `sha1_20`   — pointer to 20 readable bytes.
/// `uuid20`    — pointer to 20 readable bytes (binary UUID).
/// `out_sig57` — pointer to 57 writable bytes.
///
/// # Safety
/// `sha1_20` and `uuid20` must point to 20 readable bytes each.
/// `out_sig57` must point to 57 writable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_hash_ab_generate(
    sha1_20: *const u8,
    uuid20: *const u8,
    out_sig57: *mut u8,
) -> i32 {
    catching_opt(0, || {
        if sha1_20.is_null() || uuid20.is_null() || out_sig57.is_null() {
            return None;
        }
        let sha1: [u8; 20] = unsafe { std::slice::from_raw_parts(sha1_20, 20) }
            .try_into()
            .ok()?;
        let uuid: [u8; 20] = unsafe { std::slice::from_raw_parts(uuid20, 20) }
            .try_into()
            .ok()?;
        let sig = hash_ab_generate(&sha1, &uuid).ok()?;
        unsafe { std::slice::from_raw_parts_mut(out_sig57, 57) }.copy_from_slice(&sig);
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// Smart playlist helpers
// ---------------------------------------------------------------------------

/// Return 1 when `action` is one of libgpod's recognised smart-playlist
/// action codes, 0 otherwise.
///
/// Mirrors `itdb_spl_action_known()` in `itdb_playlist.c`.
#[no_mangle]
pub extern "C" fn rpodlib_spl_action_known(action: u32) -> i32 {
    catching(0, || SplAction(action).is_known() as i32)
}

// ---------------------------------------------------------------------------
// iTunesCDB compress
// ---------------------------------------------------------------------------

/// Compress the body of an iTunesCDB buffer by zlib-deflating everything after
/// the header.
///
/// If the compression flag at offset 0xa8 is already `1`, returns a copy of
/// the input unchanged.  On success sets `*out_len` to the compressed buffer
/// length and returns a heap-allocated byte buffer.  Returns NULL on invalid
/// input or compression failure.
///
/// Free the returned buffer with `rpodlib_photodb_bytes_free(ptr, *out_len)`.
///
/// Mirrors `itdb_zlib_check_compress_fexp` from `gtkpod-libgpod/src/itdb_zlib.c`.
///
/// # Safety
/// `data` must point to `len` readable bytes.  `out_len` must be a valid
/// writable pointer if non-NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_compress_itunescdb(
    data: *const u8,
    len: usize,
    out_len: *mut usize,
) -> *mut u8 {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: caller supplies readable buffer.
        let bytes = unsafe { bytes_from_raw(data, len) }?;
        let compressed = compress_itunescdb(bytes).ok()?;
        let compressed_len = compressed.len();
        if !out_len.is_null() {
            // SAFETY: caller supplies valid writable pointer.
            unsafe { *out_len = compressed_len };
        }
        let ptr = Box::into_raw(compressed.into_boxed_slice()) as *mut u8;
        Some(ptr)
    })
}

// ItunesDb lifecycle
// ---------------------------------------------------------------------------

/// Parse an iTunesDB (or iTunesCDB) binary and return an opaque handle.
///
/// `data` must point to `len` bytes of valid iTunesDB binary content; no
/// NUL terminator is required.  Returns NULL on any parse error or when
/// `data` is NULL or `len` is 0.
///
/// Free the returned handle with [`rpodlib_itunesdb_free`].
///
/// # Safety
/// `data` must be a valid pointer to at least `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_parse(
    data: *const u8,
    len: usize,
) -> *mut RpodlibItunesDb {
    if data.is_null() || len == 0 {
        return std::ptr::null_mut();
    }
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: caller guarantees `data` points to `len` readable bytes.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        ItunesDb::parse(bytes).ok().map(itunesdb_into_ptr)
    })
}

/// Parse the iTunesDB from a mounted iPod filesystem.
///
/// Mirrors `itdb_parse()` from `itdb_itunesdb.c`: searches the mountpoint for
/// `iTunesCDB` first, then `iTunesDB`, parses the database, and stores the
/// mountpoint on the returned handle.
///
/// Returns NULL when `mountpoint` is NULL, invalid UTF-8, no database is found,
/// or parsing fails.
///
/// # Safety
/// `mountpoint` must be null or a valid NUL-terminated UTF-8 C string for the
/// lifetime of this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_parse_from_mountpoint(
    mountpoint: *const c_char,
) -> *mut RpodlibItunesDb {
    catching_opt(std::ptr::null_mut(), || {
        let mp = unsafe { cstr_to_str(mountpoint) }?;
        ItunesDb::parse_from_mountpoint(PathBuf::from(mp))
            .ok()
            .map(itunesdb_into_ptr)
    })
}

/// Parse a mounted database and report the ancillary play-count import status.
/// Status is 0 for no usable source, 1–3 for a merged source, -1 for an
/// ancillary failure, and -2 when the database itself could not be parsed.
/// If requested, an ancillary error string is owned by the caller and must be
/// freed with `rpodlib_string_free`. Output pointers may be null.
///
/// # Safety
/// `mountpoint` must be null or a valid NUL-terminated UTF-8 string. Non-null
/// outputs must be valid, writable, and not overlap each other or the input.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_parse_from_mountpoint_with_status(
    mountpoint: *const c_char,
    out_status: *mut i32,
    out_warning: *mut *mut c_char,
) -> *mut RpodlibItunesDb {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: the caller guarantees that non-null outputs are writable.
        unsafe {
            if !out_status.is_null() { out_status.write(-2); }
            if !out_warning.is_null() { out_warning.write(std::ptr::null_mut()); }
        }
        // SAFETY: mountpoint is null or a valid C string by caller contract.
        let mountpoint = unsafe { cstr_to_str(mountpoint) }?;
        let imported = ItunesDb::parse_from_mountpoint_with_status(mountpoint).ok()?;
        let (status, warning) = match imported.playcounts {
            crate::itunesdb::PlayCountsImportStatus::NoUsableSource => (0, None),
            crate::itunesdb::PlayCountsImportStatus::Merged(PlayCountsSource::PlayCounts) => (1, None),
            crate::itunesdb::PlayCountsImportStatus::Merged(PlayCountsSource::ItunesStats) => (2, None),
            crate::itunesdb::PlayCountsImportStatus::Merged(PlayCountsSource::PlayCountsPlist) => (3, None),
            crate::itunesdb::PlayCountsImportStatus::Failed(error) => (-1, Some(error.to_string())),
        };
        let db = itunesdb_into_ptr(imported.database);
        // SAFETY: the caller guarantees that non-null outputs are writable.
        unsafe {
            if !out_status.is_null() { out_status.write(status); }
            if !out_warning.is_null() { out_warning.write(opt_str_to_ptr(warning.as_deref())); }
        }
        Some(db)
    })
}

/// Parse a mounted database and report both play-count and On-The-Go imports.
/// See `rpodlib.h` for status values and ownership of warning strings.
///
/// # Safety
/// The mountpoint must be null or a valid NUL-terminated UTF-8 string. All
/// non-null output pointers must be writable and must not overlap each other
/// or the input string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_parse_from_mountpoint_with_import_status(
    mountpoint: *const c_char,
    out_playcounts: *mut i32,
    out_playcounts_warning: *mut *mut c_char,
    out_otg: *mut i32,
    out_otg_files: *mut usize,
    out_otg_playlists: *mut usize,
    out_otg_warning: *mut *mut c_char,
) -> *mut RpodlibItunesDb {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: all non-null outputs are writable by caller contract.
        unsafe {
            if !out_playcounts.is_null() { out_playcounts.write(-2); }
            if !out_playcounts_warning.is_null() { out_playcounts_warning.write(std::ptr::null_mut()); }
            if !out_otg.is_null() { out_otg.write(-2); }
            if !out_otg_files.is_null() { out_otg_files.write(0); }
            if !out_otg_playlists.is_null() { out_otg_playlists.write(0); }
            if !out_otg_warning.is_null() { out_otg_warning.write(std::ptr::null_mut()); }
        }
        // SAFETY: mountpoint is null or a valid C string by caller contract.
        let mountpoint = unsafe { cstr_to_str(mountpoint) }?;
        let imported = ItunesDb::parse_from_mountpoint_with_status(mountpoint).ok()?;
        let (playcounts_status, playcounts_warning) = match imported.playcounts {
            crate::itunesdb::PlayCountsImportStatus::NoUsableSource => (0, None),
            crate::itunesdb::PlayCountsImportStatus::Merged(PlayCountsSource::PlayCounts) => (1, None),
            crate::itunesdb::PlayCountsImportStatus::Merged(PlayCountsSource::ItunesStats) => (2, None),
            crate::itunesdb::PlayCountsImportStatus::Merged(PlayCountsSource::PlayCountsPlist) => (3, None),
            crate::itunesdb::PlayCountsImportStatus::Failed(error) => (-1, Some(error.to_string())),
        };
        let otg_status = if imported.otg.failure.is_some() { -1 } else if imported.otg.files_read > 0 { 1 } else { 0 };
        let otg_warning = imported.otg.failure.as_ref().map(|failure| format!("{}: {}", failure.path.display(), failure.error));
        let db = itunesdb_into_ptr(imported.database);
        // SAFETY: all non-null outputs are writable by caller contract.
        unsafe {
            if !out_playcounts.is_null() { out_playcounts.write(playcounts_status); }
            if !out_playcounts_warning.is_null() { out_playcounts_warning.write(opt_str_to_ptr(playcounts_warning.as_deref())); }
            if !out_otg.is_null() { out_otg.write(otg_status); }
            if !out_otg_files.is_null() { out_otg_files.write(imported.otg.files_read); }
            if !out_otg_playlists.is_null() { out_otg_playlists.write(imported.otg.playlists_added); }
            if !out_otg_warning.is_null() { out_otg_warning.write(opt_str_to_ptr(otg_warning.as_deref())); }
        }
        Some(db)
    })
}

/// Create a new empty `ItunesDb` with sensible defaults.
///
/// Mirrors `itdb_new()`: version `0x13`, random `id` and `pid`, language
/// `en` (`0x656e`), platform `1` (macOS).  No tracks or playlists are added.
///
/// Free the returned handle with [`rpodlib_itunesdb_free`].
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_new() -> *mut RpodlibItunesDb {
    catching_opt(std::ptr::null_mut(), || {
        Some(itunesdb_into_ptr(ItunesDb::new()))
    })
}

/// Serialize `db` and write it to the NUL-terminated path `path`.
///
/// Mirrors `itdb_write_file()` from `itdb_itunesdb.c`.  Returns `1` on
/// success, `0` on error (NULL `db`, NULL `path`, or I/O failure).
///
/// # Safety
/// `db` must be null or a valid handle.  `path` must be a valid NUL-terminated
/// UTF-8 C string for the lifetime of this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_write_file(
    db: *const RpodlibItunesDb,
    path: *const std::ffi::c_char,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb(db) }?;
        if path.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `path` is a valid NUL-terminated C string.
        let c_str = unsafe { std::ffi::CStr::from_ptr(path) };
        let path_str = c_str.to_str().ok()?;
        let rust_path = std::path::Path::new(path_str);
        db.write_file(rust_path).ok()?;
        Some(1)
    })
}

/// Write a compressed iTunesCDB. Signing and companion databases are separate.
/// Returns 1 on success and 0 on invalid input or failure.
///
/// # Safety
/// `db` must be null or a valid handle, and `path` must be null or a valid
/// NUL-terminated UTF-8 string for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_write_compressed_file(
    db: *const RpodlibItunesDb,
    path: *const std::ffi::c_char,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller supplies a valid handle or null.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        if path.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a valid NUL-terminated string.
        let path = unsafe { std::ffi::CStr::from_ptr(path) }.to_str().ok()?;
        db.write_compressed_file(std::path::Path::new(path)).ok()?;
        Some(1)
    })
}

/// Write the database to its stored mountpoint.
///
/// Writes device-appropriate databases and companions; artwork image creation
/// is separate, and iPhone sync requires the `iphone` feature. The handle must
/// have a mountpoint set via
/// [`rpodlib_itunesdb_parse_from_mountpoint`] or
/// [`rpodlib_itunesdb_set_mountpoint`].
///
/// Returns `1` on success and `0` on NULL input, missing mountpoint, missing
/// iTunes control directory, or I/O failure.
///
/// # Safety
/// `db` must be null or a valid handle returned by this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_write_to_mountpoint(
    db: *const RpodlibItunesDb,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.write_to_mountpoint().ok()?;
        Some(1)
    })
}

/// Write to the mountpoint and refresh installed artwork IDs on `db`.
/// Returns 1 on success and 0 on invalid input or failure.
///
/// # Safety
/// `db` must be null or a valid uniquely borrowed database handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_write_to_mountpoint_and_refresh(
    db: *mut RpodlibItunesDb,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees a valid unique handle or null.
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        db.write_to_mountpoint_and_refresh().ok()?;
        Some(1)
    })
}

/// Configure logical UYVY dimensions for one physical device format. Pass
/// zero for both dimensions to remove the override. Returns 1 on success.
///
/// # Safety
/// `db` must be null or a valid uniquely borrowed database handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_set_uyvy_logical_size(
    db: *mut RpodlibItunesDb,
    format_id: i32,
    width: u32,
    height: u32,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees a valid unique handle or null.
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        if width == 0 && height == 0 {
            db.uyvy_logical_sizes.remove(&format_id);
        } else {
            if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
                return None;
            }
            db.uyvy_logical_sizes.insert(format_id, (width, height));
        }
        Some(1)
    })
}

/// Rename and remove post-write ancillary files under `mountpoint`.
///
/// Mirrors `itdb_rename_files()` from `itdb_itunesdb.c`:
/// renames `"Play Counts"` → `"Play Counts.bak"` and removes
/// `"OTGPlaylistInfo"`, `"iTunesShuffle"`, and `"iTunesStats"` if present.
///
/// Returns `1` on success, `0` on error (NULL `mountpoint`, iTunes control
/// directory not found, or any rename/remove failure).
///
/// # Safety
/// `mountpoint` must be a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_rename_post_write_files(
    mountpoint: *const std::ffi::c_char,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if mountpoint.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `mountpoint` is a valid NUL-terminated C string.
        let c_str = unsafe { std::ffi::CStr::from_ptr(mountpoint) };
        let path_str = c_str.to_str().ok()?;
        let mp = std::path::Path::new(path_str);
        ItunesDb::rename_post_write_files(mp).ok()?;
        Some(1)
    })
}

/// Write an iPod Shuffle (iTunesSD) database file.
///
/// `is_2g_shuffle`: non-zero selects the old 24-bit Shuffle 2G binary format;
/// zero selects the newer bdhs/hths/hphs format.
///
/// Mirrors `itdb_shuffle_write_file()` from `itdb_itunesdb.c`.  Returns `1` on
/// success, `0` on error (NULL inputs or I/O failure).
///
/// # Safety
/// `db` must be null or a valid handle.  `path` must be a valid NUL-terminated
/// UTF-8 C string for the lifetime of this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_write_itunessd_file(
    db: *const RpodlibItunesDb,
    path: *const std::ffi::c_char,
    is_2g_shuffle: std::ffi::c_int,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb(db) }?;
        if path.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `path` is a valid NUL-terminated C string.
        let c_str = unsafe { std::ffi::CStr::from_ptr(path) };
        let path_str = c_str.to_str().ok()?;
        let rust_path = std::path::Path::new(path_str);
        db.write_itunessd_file(rust_path, is_2g_shuffle != 0).ok()?;
        Some(1)
    })
}

/// Write an iPod Shuffle (iTunesSD) database to the mountpoint stored in the
/// database handle.
///
/// `is_2g_shuffle`: non-zero selects the old 24-bit Shuffle 2G binary format.
///
/// Mirrors `itdb_shuffle_write()` from `itdb_itunesdb.c`.  Returns `1` on
/// success, `0` on NULL, missing mountpoint, or I/O failure.
///
/// # Safety
/// `db` must be null or a valid handle returned by [`rpodlib_itunesdb_parse`]
/// or [`rpodlib_itunesdb_new`].
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_write_shuffle_to_mountpoint(
    db: *const RpodlibItunesDb,
    is_2g_shuffle: std::ffi::c_int,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.write_shuffle_to_mountpoint(is_2g_shuffle != 0).ok()?;
        Some(1)
    })
}

/// Copy one host media file to the mounted iPod and finalize the track.
///
/// Mirrors `itdb_cp_track_to_ipod()` from `itdb_itunesdb.c`: if the track is
/// already marked transferred this is a successful no-op; otherwise it chooses
/// a libgpod-style destination, copies bytes, and updates the track's transfer
/// metadata.
///
/// Returns `1` on success and `0` on NULL input, missing mountpoint, unknown
/// track ID, invalid UTF-8 filename, or I/O failure.
///
/// # Safety
/// `db` must be null or a valid mutable handle returned by this library.
/// `filename` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_cp_track_to_ipod(
    db: *mut RpodlibItunesDb,
    track_id: u32,
    filename: *const c_char,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        let filename = unsafe { cstr_to_str(filename) }?;
        db.cp_track_to_ipod(track_id, PathBuf::from(filename))
            .ok()?;
        Some(1)
    })
}

/// Discover and merge an on-device Play Counts file into an existing database.
///
/// Mirrors `playcounts_init()` from `itdb_itunesdb.c` over an already-resolved
/// iTunes directory: `"Play Counts"` wins over `"iTunesStats"`, which wins over
/// `"PlayCounts.plist"`, using libgpod-style case-repair path lookup.  Matching
/// libgpod, the absence of all three files is a successful no-op.
///
/// Return values:
/// - `1`: merged `"Play Counts"`
/// - `2`: merged `"iTunesStats"`
/// - `3`: merged `"PlayCounts.plist"`
/// - `0`: success, but no usable source was present
/// - `-1`: NULL input, invalid UTF-8 path, parse error, or I/O error
///
/// # Safety
/// `db` must be null or have been produced by `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed. `itunes_dir` must be a valid
/// NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_merge_playcounts_from_dir(
    db: *mut RpodlibItunesDb,
    itunes_dir: *const c_char,
) -> i32 {
    catching_opt(-1, || {
        if db.is_null() {
            return None;
        }
        // SAFETY: `itunes_dir` is a caller-supplied NUL-terminated string.
        let itunes_dir = unsafe { cstr_to_str(itunes_dir) }?;
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let timezone = db_ref.mountpoint.as_ref().map_or(0, crate::tzinfo::timezone_for_mountpoint);
        let format = db_ref.mountpoint.as_deref().map(|mountpoint| {
            crate::playcounts::itunesstats_format_for_mountpoint(mountpoint, db_ref.sysinfo.as_ref())
        });
        let source = merge_playcounts_from_dir_for_device(
            &mut db_ref.tracks,
            std::path::Path::new(itunes_dir),
            timezone,
            format,
        ).ok()?;
        Some(playcounts_source_to_c(source))
    })
}

/// Free a `RpodlibItunesDb` handle created by [`rpodlib_itunesdb_parse`] or
/// [`rpodlib_itunesdb_new`].
///
/// Passing NULL is a no-op.  Do not call this more than once on the same
/// pointer.  All [`RpodlibTrack`] and [`RpodlibPlaylist`] pointers obtained
/// from this database become invalid after this call.
///
/// # Safety
/// `db` must be null or have been produced by `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_free(db: *mut RpodlibItunesDb) {
    if !db.is_null() {
        // SAFETY: `db` was produced by `itunesdb_into_ptr` (Box::into_raw).
        drop(unsafe { Box::from_raw(db.cast::<ItunesDb>()) });
    }
}

// ---------------------------------------------------------------------------
// ItunesDb accessors
// ---------------------------------------------------------------------------

/// Return the number of tracks in the database.  Returns 0 on NULL `db`.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_track_count(db: *const RpodlibItunesDb) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        unsafe { ptr_to_itunesdb(db) }.map_or(0, ItunesDb::tracks_number)
    })
}

/// Return the number of tracks whose media files are not yet transferred.
/// Returns 0 on NULL `db`.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_nontransferred_track_count(db: *const RpodlibItunesDb) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        unsafe { ptr_to_itunesdb(db) }.map_or(0, ItunesDb::tracks_number_nontransferred)
    })
}

/// Remove the track with the given `id` from the database's track list,
/// returning `1` on success and `0` if the track was not found or `db` is
/// NULL.
///
/// Mirrors `itdb_track_unlink()`: the track is removed from
/// `itdb->tracks` but playlist membership is *not* updated — any
/// playlists that reference this track ID will contain dangling
/// references after this call.  The caller is responsible for cleaning
/// them up if needed.
///
/// Unlike `itdb_track_unlink()`, this function drops the track
/// immediately (the C version keeps it alive until `itdb_track_free`).
/// If you need the data after unlinking, read the fields before calling.
///
/// # Safety
/// `db` must be null or have been produced by `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_unlink_track(db: *mut RpodlibItunesDb, id: u32) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        if db_ref.unlink_track(id).is_some() {
            1
        } else {
            0
        }
    })
}

/// Finalize a copied media file and update the track with `track_id`.
///
/// Mirrors `itdb_cp_finalize()` for an existing track.  The destination file
/// must exist below `mountpoint`.  On success this updates `transferred`,
/// `size`, `filetype_marker`, and `ipod_path`.
///
/// Returns `1` on success, `0` on null input, missing track, or I/O failure.
///
/// # Safety
/// `db` must be null or have been produced by `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.  `mountpoint` and `dest_filename`
/// must be valid NUL-terminated UTF-8 C strings.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_finalize_copy(
    db: *mut RpodlibItunesDb,
    track_id: u32,
    mountpoint: *const c_char,
    dest_filename: *const c_char,
) -> i32 {
    catching_opt(0, || {
        if db.is_null() {
            return None;
        }
        // SAFETY: string pointers are caller-supplied NUL-terminated strings.
        let mountpoint = unsafe { cstr_to_str(mountpoint) }?;
        let dest_filename = unsafe { cstr_to_str(dest_filename) }?;
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let track = db_ref
            .tracks
            .iter_mut()
            .find(|track| track.id == track_id)?;
        track
            .finalize_copy(
                std::path::Path::new(mountpoint),
                std::path::Path::new(dest_filename),
            )
            .ok()?;
        Some(1)
    })
}

/// Return a borrowed pointer to the track at `idx`, or NULL if out of bounds
/// or `db` is NULL.
///
/// The returned pointer is valid until `rpodlib_itunesdb_free` is called.
/// Do **not** free it.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_track_at(
    db: *const RpodlibItunesDb,
    idx: usize,
) -> *const RpodlibTrack {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        Some(track_to_ptr(db.tracks.get(idx)?))
    })
}

/// Return a borrowed pointer to the first track with the given `id`, or NULL
/// if not found.
///
/// Mirrors `itdb_track_by_id` (O(n) linear scan).  The returned pointer is
/// valid until `rpodlib_itunesdb_free` is called.  Do **not** free it.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_track_by_id(
    db: *const RpodlibItunesDb,
    id: u32,
) -> *const RpodlibTrack {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        Some(track_to_ptr(db.track_by_id(id)?))
    })
}

/// Choose a destination filename for copying a media file to an iPod mount.
///
/// Mirrors `itdb_cp_get_dest_filename()`, with one deliberate ABI constraint:
/// `mountpoint` is required because `rpodlib` does not store a mutable device
/// mountpoint on `ItunesDb` yet.  When `track` is non-NULL and its existing
/// `ipod_path` resolves below `mountpoint`, that path is reused.
///
/// Returns a heap-allocated path, or NULL on invalid input / lookup failure.
/// Free with [`rpodlib_string_free`].
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_cp_get_dest_filename(
    track: *const RpodlibTrack,
    mountpoint: *const c_char,
    filename: *const c_char,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let track = unsafe { ptr_to_track(track) };
        // SAFETY: `mountpoint` and `filename` are caller-supplied C strings.
        let mountpoint = unsafe { cstr_to_str(mountpoint) }?;
        let filename = unsafe { cstr_to_str(filename) }?;
        let dest = ItunesDb::cp_get_dest_filename(track, mountpoint, filename).ok()?;
        Some(pathbuf_to_ptr(Some(dest)))
    })
}

/// Copy a media file to its chosen destination.
///
/// Mirrors `itdb_cp()`: creates/truncates `to_file`, streams bytes from
/// `from_file`, and removes `to_file` on failure.
///
/// Returns `1` on success, `0` on null input or I/O failure.
///
/// # Safety
/// `from_file` and `to_file` must be valid NUL-terminated UTF-8 C strings.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_cp(from_file: *const c_char, to_file: *const c_char) -> i32 {
    catching_opt(0, || {
        // SAFETY: string pointers are caller-supplied NUL-terminated strings.
        let from_file = unsafe { cstr_to_str(from_file) }?;
        let to_file = unsafe { cstr_to_str(to_file) }?;
        cp_file(from_file, to_file).ok()?;
        Some(1)
    })
}

/// Return the number of playlists in the database.  Returns 0 on NULL `db`.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_count(db: *const RpodlibItunesDb) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        unsafe { ptr_to_itunesdb(db) }.map_or(0, ItunesDb::playlists_number)
    })
}

/// Return a borrowed pointer to the playlist at `idx`, or NULL if out of
/// bounds or `db` is NULL.
///
/// The returned pointer is valid until `rpodlib_itunesdb_free` is called.
/// Do **not** free it.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_at(
    db: *const RpodlibItunesDb,
    idx: usize,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        Some(playlist_to_ptr(db.playlists.get(idx)?))
    })
}

/// Return the number of private `mhsd` type-5 playlists in the database.
///
/// These mirror libgpod's private `mhsd5_playlists` list and are not included
/// in [`rpodlib_itunesdb_playlist_count`].
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_mhsd5_playlist_count(db: *const RpodlibItunesDb) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        unsafe { ptr_to_itunesdb(db) }.map_or(0, ItunesDb::mhsd5_playlists_number)
    })
}

/// Return a borrowed pointer to the private `mhsd` type-5 playlist at `idx`,
/// or NULL if out of bounds or `db` is NULL.
///
/// The returned pointer is valid until `rpodlib_itunesdb_free` is called.
/// Do **not** free it.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_mhsd5_playlist_at(
    db: *const RpodlibItunesDb,
    idx: usize,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.mhsd5_playlist_by_index(idx).map(playlist_to_ptr)
    })
}

/// Return a borrowed pointer to the first playlist with `id`, or NULL.
///
/// Mirrors `itdb_playlist_by_id`.  Do **not** free the returned pointer.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_by_id(
    db: *const RpodlibItunesDb,
    id: u64,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.playlist_by_id(id).map(playlist_to_ptr)
    })
}

/// Return a borrowed pointer to the first playlist whose name exactly matches
/// `name`, or NULL.
///
/// Mirrors `itdb_playlist_by_name`.  Do **not** free the returned pointer.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_by_name(
    db: *const RpodlibItunesDb,
    name: *const c_char,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        // SAFETY: `name` is a caller-supplied NUL-terminated C string.
        let name = unsafe { cstr_to_str(name) }?;
        db.playlist_by_name(name).map(playlist_to_ptr)
    })
}

/// Return a borrowed pointer to the playlist at position `num` (0-based), or
/// NULL if `num` is out of range or `db` is NULL.
///
/// Mirrors `itdb_playlist_by_nr`.  Do **not** free the returned pointer.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_by_nr(
    db: *const RpodlibItunesDb,
    num: u32,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.playlist_by_index(num as usize).map(playlist_to_ptr)
    })
}

/// Return the master playlist (index 0 and marked master), or NULL.
///
/// Mirrors `itdb_playlist_mpl`.  Do **not** free the returned pointer.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_master_playlist(
    db: *const RpodlibItunesDb,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.master_playlist().map(playlist_to_ptr)
    })
}

/// Return the Podcasts playlist, or NULL.
///
/// Mirrors `itdb_playlist_podcasts`.  Do **not** free the returned pointer.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_podcasts_playlist(
    db: *const RpodlibItunesDb,
) -> *const RpodlibPlaylist {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        db.podcasts_playlist().map(playlist_to_ptr)
    })
}

/// Count non-master playlists containing `track_id`.
///
/// Mirrors `itdb_playlist_contain_track_number`.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_track_playlist_count(
    db: *const RpodlibItunesDb,
    track_id: u32,
) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        unsafe { ptr_to_itunesdb(db) }.map_or(0, |db| db.track_playlist_count(track_id))
    })
}

/// Return 1 when all tracks in the playlist are audiobooks, 0 otherwise.
///
/// Mirrors `itdb_playlist_is_audiobooks`.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_is_audiobooks(
    db: *const RpodlibItunesDb,
    playlist: *const RpodlibPlaylist,
) -> i32 {
    catching(0, || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let Some(db) = (unsafe { ptr_to_itunesdb(db) }) else {
            return 0;
        };
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        let Some(playlist) = (unsafe { ptr_to_playlist(playlist) }) else {
            return 0;
        };
        db.playlist_is_audiobooks(playlist) as i32
    })
}

// ---------------------------------------------------------------------------
// Playlist mutation helpers (playlist_move, set_mpl, set_podcasts)
// ---------------------------------------------------------------------------

/// Move the playlist with `playlist_id` to position `pos` (0-based).
///
/// Pass `pos = -1` to append at the end.  Returns `1` on success, `0` when
/// `db` is NULL or the playlist is not found.
/// Mirrors `itdb_playlist_move()` from `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_move(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    pos: i32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let insert_pos = if pos < 0 { None } else { Some(pos as usize) };
        Some(db_ref.move_playlist(playlist_id, insert_pos) as i32)
    })
}

/// Mark the playlist with `playlist_id` as the master playlist.
///
/// Returns `1` on success, `0` when `db` is NULL or the playlist is not found.
/// Mirrors `itdb_playlist_set_mpl()` from `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_set_mpl(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        pl.set_mpl();
        Some(1)
    })
}

/// Mark the playlist with `playlist_id` as the Podcasts special playlist.
///
/// Returns `1` on success, `0` when `db` is NULL or the playlist is not found.
/// Mirrors `itdb_playlist_set_podcasts()` from `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_set_podcasts(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        pl.set_podcasts();
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// Sorted playlist tracks
// ---------------------------------------------------------------------------

/// Return an owned list of tracks in `playlist` sorted by `sort_order`.
///
/// `playlist_idx` is the index of the target playlist within `db`.
/// `sort_order` is one of the `RPODLIB_SORT_*` constants.
///
/// Returns NULL if `db` is NULL, `playlist_idx` is out of bounds, or
/// `sort_order` is unrecognised.
///
/// The track pointers inside the returned list are **borrowed** from `db`.
/// The database must remain alive until [`rpodlib_track_list_free`] is
/// called.  Free the list with [`rpodlib_track_list_free`].
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_sorted_playlist_tracks(
    db: *const RpodlibItunesDb,
    playlist_idx: usize,
    sort_order: i32,
) -> *mut RpodlibTrackList {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `db` is null or from rpodlib_itunesdb_parse and not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        let playlist = db.playlists.get(playlist_idx)?;
        let order = sort_order_from_c(sort_order)?;
        let sorted: Vec<*const Track> = db
            .sorted_playlist_tracks(playlist, order)
            .into_iter()
            .map(|t| t as *const Track)
            .collect();
        Some(track_list_into_ptr(sorted))
    })
}

/// Return the number of tracks in a sorted track list.  Returns 0 on NULL.
#[no_mangle]
pub extern "C" fn rpodlib_track_list_count(list: *const RpodlibTrackList) -> usize {
    catching(0, || {
        // SAFETY: `list` is null or from rpodlib_itunesdb_sorted_playlist_tracks.
        unsafe { ptr_to_track_list(list) }.map_or(0, |v| v.len())
    })
}

/// Return the track pointer at `idx` within the sorted list, or NULL if out
/// of bounds.
///
/// Do **not** free the returned pointer.  Its lifetime is the same as the
/// owning `RpodlibItunesDb`.
#[no_mangle]
pub extern "C" fn rpodlib_track_list_at(
    list: *const RpodlibTrackList,
    idx: usize,
) -> *const RpodlibTrack {
    catching_opt(std::ptr::null(), || {
        // SAFETY: `list` is null or from rpodlib_itunesdb_sorted_playlist_tracks.
        let v = unsafe { ptr_to_track_list(list) }?;
        Some((*v.get(idx)?).cast::<RpodlibTrack>())
    })
}

/// Free a track list created by [`rpodlib_itunesdb_sorted_playlist_tracks`].
///
/// Passing NULL is a no-op.
///
/// # Safety
/// `list` must be null or have been produced by
/// [`rpodlib_itunesdb_sorted_playlist_tracks`].
#[no_mangle]
pub unsafe extern "C" fn rpodlib_track_list_free(list: *mut RpodlibTrackList) {
    if !list.is_null() {
        // SAFETY: `list` was produced by `track_list_into_ptr` (Box::into_raw).
        drop(unsafe { Box::from_raw(list.cast::<Vec<*const Track>>()) });
    }
}

// ---------------------------------------------------------------------------
// Track field accessors
// ---------------------------------------------------------------------------

/// Return the iPod-internal track ID.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_id(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.id)
    })
}

/// Return the associated ArtworkDB ID, or zero when absent or null.
#[no_mangle]
pub extern "C" fn rpodlib_track_artwork_id(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.artwork_id)
    })
}

/// Return the track title, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_title(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.title.as_deref()))
    })
}

/// Return the track artist, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_artist(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.artist.as_deref()))
    })
}

/// Return the track album, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_album(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.album.as_deref()))
    })
}

/// Return the album artist, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_album_artist(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.album_artist.as_deref()))
    })
}

/// Return the composer, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_composer(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.composer.as_deref()))
    })
}

/// Return the genre, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_genre(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.genre.as_deref()))
    })
}

/// Return the iPod filesystem path (colon-separated), or NULL if absent.
/// Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_ipod_path(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.ipod_path.as_deref()))
    })
}

/// Return the resolved filesystem path for this track below `mountpoint`.
///
/// Mirrors `itdb_filename_on_ipod`. The returned path must already exist.
/// Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_filename_on_ipod(
    track: *const RpodlibTrack,
    mountpoint: *const c_char,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let track = unsafe { ptr_to_track(track) }?;
        // SAFETY: `mountpoint` is a caller-supplied NUL-terminated C string.
        let mountpoint = unsafe { cstr_to_str(mountpoint) }?;
        Some(pathbuf_to_ptr(track.filename_on_ipod(mountpoint)))
    })
}

/// Return the track duration in milliseconds.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_duration_ms(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.duration_ms)
    })
}

/// Return the cumulative play count.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_play_count(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.play_count)
    })
}

/// Return the plays added by the most recent Play Counts merge.
/// Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_recent_play_count(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.recent_playcount)
    })
}

/// Return the skips added by the most recent Play Counts merge.
/// Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_recent_skip_count(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.recent_skipcount)
    })
}

/// Return the Unix timestamp (seconds) when the track was added.
/// Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_time_added(track: *const RpodlibTrack) -> i64 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.time_added)
    })
}

/// Return the Unix timestamp (seconds) of the most recent play.
/// Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_time_played(track: *const RpodlibTrack) -> i64 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.time_played)
    })
}

/// Return the low byte of the user rating. Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_rating(track: *const RpodlibTrack) -> u8 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.rating as u8)
    })
}

/// Return the full in-memory user rating. Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_rating_u32(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.rating)
    })
}

/// Return the release year.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_year(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.year)
    })
}

/// Return the bitrate in kbps.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_bitrate(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.bitrate)
    })
}

/// Return the track number within its album.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_track_number(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.track_number)
    })
}

/// Return 1 if the track's media file is already transferred, 0 otherwise.
/// Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_transferred(track: *const RpodlibTrack) -> i32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.transferred as i32)
    })
}

// ---------------------------------------------------------------------------
// Track field getters (slice 42) — getter symmetry for all setter-paired fields
// ---------------------------------------------------------------------------

/// Return the total track count on the album.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_track_count(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.track_count)
    })
}

/// Return the disc number.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_disc_number(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.disc_number)
    })
}

/// Return the total disc count.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_disc_count(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.disc_count)
    })
}

/// Return the sample rate in Hz.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_sample_rate(track: *const RpodlibTrack) -> u16 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.sample_rate)
    })
}

/// Return the file size in bytes.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_size(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.size)
    })
}

/// Return the BPM.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_bpm(track: *const RpodlibTrack) -> u16 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.bpm)
    })
}

/// Return the media type flags.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_media_type(track: *const RpodlibTrack) -> u32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.media_type)
    })
}

/// Return the volume adjustment.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_volume(track: *const RpodlibTrack) -> i32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.volume)
    })
}

/// Return the last-modified timestamp (seconds since Unix epoch).  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_time_modified(track: *const RpodlibTrack) -> i64 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.time_modified)
    })
}

/// Return the 64-bit database ID.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_dbid(track: *const RpodlibTrack) -> u64 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.dbid)
    })
}

/// Return 1 if this is a compilation track, 0 otherwise.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_compilation(track: *const RpodlibTrack) -> i32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.compilation as i32)
    })
}

/// Return 1 if this track is visible in the library, 0 otherwise.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_visible(track: *const RpodlibTrack) -> i32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.visible as i32)
    })
}

/// Return 1 if this track is checked (enabled), 0 otherwise.  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_checked(track: *const RpodlibTrack) -> i32 {
    catching(0, || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_track(track) }.map_or(0, |t| t.checked as i32)
    })
}

/// Return the filetype string, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_filetype(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.filetype.as_deref()))
    })
}

/// Return the comment string, or NULL if absent.  Free with `rpodlib_string_free`.
#[no_mangle]
pub extern "C" fn rpodlib_track_comment(track: *const RpodlibTrack) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `track` is null or borrowed from a live ItunesDb.
        let t = unsafe { ptr_to_track(track) };
        opt_str_to_ptr(t.and_then(|t| t.comment.as_deref()))
    })
}

// ---------------------------------------------------------------------------
// Owned Track lifecycle and field setters
// ---------------------------------------------------------------------------

/// Create a new empty track.
///
/// Sets `visible = true` (matching `itdb_track_new()`) and leaves all other
/// fields at their zero / `None` defaults.  Add it to a database with
/// `rpodlib_itunesdb_add_track`; free it without adding using
/// `rpodlib_track_free`.
///
/// Mirrors `itdb_track_new()` in `itdb_track.c`.
#[no_mangle]
pub extern "C" fn rpodlib_track_new() -> *mut RpodlibOwnedTrack {
    catching(std::ptr::null_mut(), || owned_track_into_ptr(Track::new()))
}

/// Free an owned track that was **not** passed to `rpodlib_itunesdb_add_track`.
///
/// NULL is a no-op.  Do **not** call this after `rpodlib_itunesdb_add_track`
/// has consumed the pointer.
///
/// # Safety
/// `track` must be null or have been produced by `rpodlib_track_new` and not
/// yet consumed or freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_track_free(track: *mut RpodlibOwnedTrack) {
    if !track.is_null() {
        // SAFETY: pointer came from `owned_track_into_ptr` (Box<Track>).
        drop(unsafe { Box::from_raw(track.cast::<Track>()) });
    }
}

/// Set the track title.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_title(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.title = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the track artist.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_artist(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.artist = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the track album.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_album(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.album = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the album artist.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_album_artist(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.album_artist = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the composer.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_composer(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.composer = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the genre.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_genre(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.genre = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the filetype string (e.g. `"MPEG audio file"`).  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_filetype(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.filetype = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the comment.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_comment(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.comment = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the colon-separated iPod path.  Pass NULL to clear.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_ipod_path(
    track: *mut RpodlibOwnedTrack,
    value: *const c_char,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.ipod_path = unsafe { cstr_to_str(value) }.map(str::to_owned);
        }
    });
}

/// Set the track duration in milliseconds.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_duration_ms(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.duration_ms = value;
        }
    });
}

/// Set the track number within its album.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_track_number(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.track_number = value;
        }
    });
}

/// Set the total track count for the album.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_track_count(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.track_count = value;
        }
    });
}

/// Set the disc number.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_disc_number(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.disc_number = value;
        }
    });
}

/// Set the disc count.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_disc_count(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.disc_count = value;
        }
    });
}

/// Set the release year.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_year(track: *mut RpodlibOwnedTrack, value: u32) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.year = value;
        }
    });
}

/// Set the bitrate in kbps.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_bitrate(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.bitrate = value;
        }
    });
}

/// Set the sample rate in Hz.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_sample_rate(
    track: *mut RpodlibOwnedTrack,
    value: u16,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.sample_rate = value;
        }
    });
}

/// Set the file size in bytes.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_size(track: *mut RpodlibOwnedTrack, value: u32) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.size = value;
        }
    });
}

/// Set the play count.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_play_count(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.play_count = value;
        }
    });
}

/// Set the star rating (0–100; iTunes uses multiples of 20).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_rating(track: *mut RpodlibOwnedTrack, value: u8) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.rating = u32::from(value);
        }
    });
}

/// Set the full in-memory user rating.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_rating_u32(track: *mut RpodlibOwnedTrack, value: u32) {
    catching((), || {
        // SAFETY: the caller guarantees the handle is valid and owned.
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.rating = value;
        }
    });
}

/// Set the BPM (beats per minute).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_bpm(track: *mut RpodlibOwnedTrack, value: u16) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.bpm = value;
        }
    });
}

/// Set the media type (e.g. `1` = audio, `2` = video, `4` = podcast).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_media_type(
    track: *mut RpodlibOwnedTrack,
    value: u32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.media_type = value;
        }
    });
}

/// Set the volume adjustment (in units; negative = quieter).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_volume(track: *mut RpodlibOwnedTrack, value: i32) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.volume = value;
        }
    });
}

/// Set the time the track was added (Unix timestamp).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_time_added(
    track: *mut RpodlibOwnedTrack,
    value: i64,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.time_added = value;
        }
    });
}

/// Set the time the track was last modified (Unix timestamp).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_time_modified(
    track: *mut RpodlibOwnedTrack,
    value: i64,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.time_modified = value;
        }
    });
}

/// Set the unique database ID for this track.
///
/// When 0, `rpodlib_itunesdb_add_track` auto-assigns a unique ID, matching
/// `itdb_track_set_defaults()`.
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_dbid(track: *mut RpodlibOwnedTrack, value: u64) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.dbid = value;
        }
    });
}

/// Set the visible flag (non-zero = visible on device).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_visible(
    track: *mut RpodlibOwnedTrack,
    value: i32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.visible = value != 0;
        }
    });
}

/// Set the compilation flag (non-zero = part of a compilation).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_compilation(
    track: *mut RpodlibOwnedTrack,
    value: i32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.compilation = value != 0;
        }
    });
}

/// Set the checked (enabled) flag (non-zero = checked/enabled in iTunes).
///
/// # Safety
/// `track` must be from `rpodlib_track_new` and not yet consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_checked(
    track: *mut RpodlibOwnedTrack,
    value: i32,
) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_owned_track_mut(track) } {
            t.checked = value != 0;
        }
    });
}

/// Add an owned track to a database and apply default field values.
///
/// Mirrors `itdb_track_add()` in `itdb_track.c`.  The database takes
/// ownership of `track`; the `RpodlibOwnedTrack` pointer is invalidated and
/// must **not** be freed or used after this call.
///
/// `pos` is 0-based; pass `-1` to append at the end, matching `itdb_track_add`'s
/// `-1` sentinel.
///
/// `device_supports_video` should be non-zero for iPod Video / Classic so that
/// `apply_defaults` can infer the correct media type from the filetype string,
/// matching `itdb_device_supports_video()`.
///
/// Returns the new track's `id` (always ≥ 1) on success, `0` on null input.
///
/// # Safety
/// `db` must be null or have been produced by `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.  `track` must be null or have
/// been produced by `rpodlib_track_new` and not yet consumed or freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_add_track(
    db: *mut RpodlibItunesDb,
    track: *mut RpodlibOwnedTrack,
    device_supports_video: i32,
    pos: i32,
) -> u32 {
    catching(0, || {
        if db.is_null() || track.is_null() {
            return 0;
        }
        // Consume the owned track by reconstructing the Box.
        // SAFETY: `track` is from `owned_track_into_ptr` (Box<Track>), not yet
        // consumed or freed.
        let owned = unsafe { Box::from_raw(track.cast::<Track>()) };
        let t = *owned;

        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let insert_pos = if pos < 0 { None } else { Some(pos as usize) };
        db_ref.add_track(t, insert_pos, device_supports_video != 0);
        // Return the id that was assigned (last element when appended).
        let idx = match insert_pos {
            None => db_ref.tracks.len().saturating_sub(1),
            Some(i) => i.min(db_ref.tracks.len().saturating_sub(1)),
        };
        db_ref.tracks[idx].id
    })
}

/// Add a track (by ID) to a playlist (by ID) in the given database.
///
/// Mirrors `itdb_playlist_add_track()` in `itdb_playlist.c`.
/// `pos` is 0-based; pass `-1` to append at the end.
///
/// Returns `1` on success, `0` on null input or if either ID is not found.
///
/// # Safety
/// `db` must be null or have been produced by `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_add_track(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    track_id: u32,
    pos: i32,
) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        // Verify track exists.
        if db_ref.tracks.iter().all(|t| t.id != track_id) {
            return 0;
        }
        let insert_pos = if pos < 0 { None } else { Some(pos as usize) };
        if let Some(pl) = db_ref.playlist_by_id_mut(playlist_id) {
            pl.add_track(track_id, insert_pos);
            1
        } else {
            0
        }
    })
}

// ---------------------------------------------------------------------------
// Playlist field accessors
// ---------------------------------------------------------------------------

/// Return the playlist ID.  Returns 0 on NULL `playlist`.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_id(playlist: *const RpodlibPlaylist) -> u64 {
    catching(0, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }.map_or(0, |p| p.id)
    })
}

/// Return the playlist name.  Free with `rpodlib_string_free`.
/// Returns NULL on NULL `playlist`.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_name(playlist: *const RpodlibPlaylist) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        let p = unsafe { ptr_to_playlist(playlist) };
        opt_str_to_ptr(p.map(|p| p.name.as_str()))
    })
}

/// Return 1 if the playlist is the master playlist (contains all tracks),
/// 0 otherwise.  Returns 0 on NULL `playlist`.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_is_master(playlist: *const RpodlibPlaylist) -> i32 {
    catching(0, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }.map_or(0, |p| p.is_master as i32)
    })
}

/// Return 1 if the playlist is the special Podcasts playlist, 0 otherwise.
/// Returns 0 on NULL `playlist`.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_is_podcast(playlist: *const RpodlibPlaylist) -> i32 {
    catching(0, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }.map_or(0, |p| p.is_podcast as i32)
    })
}

/// Return the `mhsd` type-5 playlist subtype, or -1 when the playlist is NULL
/// or does not come from the private type-5 list.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_mhsd5_type(playlist: *const RpodlibPlaylist) -> i32 {
    catching(-1, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }
            .and_then(|p| p.mhsd5_type)
            .map_or(-1, i32::from)
    })
}

/// Return the number of track IDs in the playlist.  Returns 0 on NULL.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_track_count(playlist: *const RpodlibPlaylist) -> usize {
    catching(0, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }.map_or(0, |p| p.track_ids.len())
    })
}

/// Return the track ID at `idx` within the playlist's track-ID list.
///
/// Returns 0 when `playlist` is NULL or `idx` is out of bounds.
/// Note: 0 is not a valid track ID in libgpod, so this unambiguously signals
/// an absent entry.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_track_id_at(
    playlist: *const RpodlibPlaylist,
    idx: usize,
) -> u32 {
    catching_opt(0u32, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        let p = unsafe { ptr_to_playlist(playlist) }?;
        p.track_ids.get(idx).copied()
    })
}

// ---------------------------------------------------------------------------
// Playlist type predicates and setters — mirrors itdb_playlist.c
// ---------------------------------------------------------------------------

/// Return 1 if the playlist is the master playlist, 0 otherwise.
///
/// Mirrors `itdb_playlist_is_mpl()`.  Alias for
/// `rpodlib_playlist_is_master`.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_is_mpl(playlist: *const RpodlibPlaylist) -> i32 {
    catching(0, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }.map_or(0, |p| p.is_master as i32)
    })
}

/// Return 1 if the playlist is the special Podcasts playlist, 0 otherwise.
///
/// Mirrors `itdb_playlist_is_podcasts()`.  Alias for
/// `rpodlib_playlist_is_podcast`.
#[no_mangle]
pub extern "C" fn rpodlib_playlist_is_podcasts(playlist: *const RpodlibPlaylist) -> i32 {
    catching(0, || {
        // SAFETY: `playlist` is null or borrowed from a live ItunesDb.
        unsafe { ptr_to_playlist(playlist) }.map_or(0, |p| p.is_podcast as i32)
    })
}

/// Set the master-playlist flag on the playlist with `id`.
///
/// Returns 1 on success, 0 when no playlist with that ID exists, and 0 on
/// NULL `db`.  Mirrors `itdb_playlist_set_mpl()` applied via DB lookup.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_set_playlist_mpl(
    db: *mut RpodlibItunesDb,
    id: u64,
) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        match db_ref.playlist_by_id_mut(id) {
            Some(pl) => {
                pl.set_mpl();
                1
            }
            None => 0,
        }
    })
}

/// Set the Podcasts-playlist flag on the playlist with `id`.
///
/// Returns 1 on success, 0 when no playlist with that ID exists, and 0 on
/// NULL `db`.  Mirrors `itdb_playlist_set_podcasts()` applied via DB lookup.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_set_playlist_podcasts(
    db: *mut RpodlibItunesDb,
    id: u64,
) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        match db_ref.playlist_by_id_mut(id) {
            Some(pl) => {
                pl.set_podcasts();
                1
            }
            None => 0,
        }
    })
}

/// Remove the playlist with `id` from the database and drop it.
///
/// Returns 1 when a playlist was removed, 0 when no playlist with that ID
/// exists, and 0 on NULL `db`.  Mirrors `itdb_playlist_remove()` (which frees
/// the playlist) and `itdb_playlist_unlink()` (which removes without freeing)
/// — in Rust the returned value is simply dropped, unifying both C functions.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_remove_playlist(
    db: *mut RpodlibItunesDb,
    id: u64,
) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        if db_ref.remove_playlist(id).is_some() {
            1
        } else {
            0
        }
    })
}

/// Move the playlist with `id` to `new_pos` within the normal playlist list.
///
/// Returns 1 on success, 0 when no playlist with that ID exists, and 0 on
/// NULL `db`.  Pass `SIZE_MAX` for `new_pos` to move to the end.
/// Mirrors `itdb_playlist_move()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_move_playlist(
    db: *mut RpodlibItunesDb,
    id: u64,
    new_pos: usize,
) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let pos = if new_pos == usize::MAX {
            None
        } else {
            Some(new_pos)
        };
        if db_ref.move_playlist(id, pos) {
            1
        } else {
            0
        }
    })
}

/// Return 1 if playlist `playlist_id` contains `track_id`, 0 otherwise.
/// Returns 0 on NULL `db` or missing playlist.
/// Mirrors `itdb_playlist_contains_track()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_contains_track(
    db: *const RpodlibItunesDb,
    playlist_id: u64,
    track_id: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb(db) }?;
        let pl = db_ref.playlist_by_id(playlist_id)?;
        Some(pl.contains_track(track_id) as i32)
    })
}

// ---------------------------------------------------------------------------
// Owned-playlist lifecycle
// ---------------------------------------------------------------------------

/// Create a new unattached playlist.
///
/// Mirrors `itdb_playlist_new()` in `itdb_playlist.c`.  `smart != 0` produces
/// a smart playlist with libgpod's default SPL preferences and one default
/// rule (Artist contains "").  The playlist ID is zero until the playlist is
/// added to a database via [`rpodlib_itunesdb_playlist_add`].
///
/// Returns NULL on NULL or invalid `title`.  Free with
/// [`rpodlib_playlist_free`] if not passed to
/// [`rpodlib_itunesdb_playlist_add`].
///
/// # Safety
/// `title` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_new(
    title: *const c_char,
    smart: i32,
) -> *mut RpodlibOwnedPlaylist {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `title` is null or a valid NUL-terminated string.
        let name = unsafe { cstr_to_str(title) }?;
        Some(owned_playlist_into_ptr(Playlist::new(name, smart != 0)))
    })
}

/// Free an owned playlist that was **not** passed to
/// `rpodlib_itunesdb_playlist_add`.
///
/// NULL is a no-op.  Do **not** call this after
/// `rpodlib_itunesdb_playlist_add` has consumed the pointer.
///
/// # Safety
/// `pl` must be null or have been produced by `rpodlib_playlist_new` /
/// `rpodlib_playlist_duplicate` and not yet consumed or freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_free(pl: *mut RpodlibOwnedPlaylist) {
    if !pl.is_null() {
        // SAFETY: `pl` was produced by `owned_playlist_into_ptr` (Box::into_raw).
        drop(unsafe { Box::from_raw(pl.cast::<Playlist>()) });
    }
}

/// Add an owned playlist to the database and return its assigned ID.
///
/// Mirrors `itdb_playlist_add()` in `itdb_playlist.c`: a unique ID is
/// assigned when the incoming ID is zero.  `pos` is 0-based; pass `-1` to
/// append at the end.  Transfers ownership of `pl` — the pointer is invalid
/// after this call.
///
/// Returns the assigned playlist ID on success, `0` on NULL input.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.  `pl` must be from `rpodlib_playlist_new` /
/// `rpodlib_playlist_duplicate` and not yet consumed or freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_add(
    db: *mut RpodlibItunesDb,
    pl: *mut RpodlibOwnedPlaylist,
    pos: i32,
) -> u64 {
    catching(0, || {
        if db.is_null() || pl.is_null() {
            return 0;
        }
        // Consume the owned playlist by reconstructing the Box.
        // SAFETY: `pl` is from `owned_playlist_into_ptr` (Box<Playlist>), not yet
        // consumed or freed.
        let owned = unsafe { Box::from_raw(pl.cast::<Playlist>()) };
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let insert_pos = if pos < 0 { None } else { Some(pos as usize) };
        db_ref.add_playlist(*owned, insert_pos);
        let idx = match insert_pos {
            None => db_ref.playlists.len().saturating_sub(1),
            Some(i) => i.min(db_ref.playlists.len().saturating_sub(1)),
        };
        db_ref.playlists[idx].id
    })
}

/// Deep-clone a playlist from the database, returning a new owned handle.
///
/// Mirrors `itdb_playlist_duplicate()` in `itdb_playlist.c`: the clone's ID
/// is reset to zero so that [`rpodlib_itunesdb_playlist_add`] will assign a
/// fresh unique value.  The original playlist stays in the database.
///
/// Returns NULL on NULL input or when `playlist_id` is not found.  Free with
/// [`rpodlib_playlist_free`].
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_duplicate(
    db: *const RpodlibItunesDb,
    playlist_id: u64,
) -> *mut RpodlibOwnedPlaylist {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb(db) }?;
        let pl = db_ref.playlist_by_id(playlist_id)?;
        Some(owned_playlist_into_ptr(pl.duplicate_for_add()))
    })
}

/// Check whether the playlist with `playlist_id` exists in the database.
///
/// Returns `1` when found, `0` otherwise (including NULL `db`).
/// Mirrors `itdb_playlist_exists()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_exists(
    db: *const RpodlibItunesDb,
    playlist_id: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb(db) }?;
        Some(if db_ref.playlist_exists(playlist_id) {
            1
        } else {
            0
        })
    })
}

/// Remove the first occurrence of `track_id` from the playlist with
/// `playlist_id`.
///
/// Returns `1` on success, `0` when either ID is not found or `db` is NULL.
/// Does not free or remove the track from the database — only its membership
/// in this playlist is removed.  Mirrors `itdb_playlist_remove_track()` in
/// `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_remove_track(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    track_id: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        Some(if pl.remove_track(track_id) { 1 } else { 0 })
    })
}

/// Remove the playlist with `playlist_id` from the database without freeing
/// it, returning an owned handle the caller can re-add elsewhere.
///
/// Returns NULL when `playlist_id` is not found or `db` is NULL.  Mirrors
/// `itdb_playlist_unlink()` in `itdb_playlist.c`.  Free the returned handle
/// with [`rpodlib_playlist_free`], or transfer ownership to another database
/// via [`rpodlib_itunesdb_playlist_add`].
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_unlink(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
) -> *mut RpodlibOwnedPlaylist {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.remove_playlist(playlist_id)?;
        Some(owned_playlist_into_ptr(pl))
    })
}

// ---------------------------------------------------------------------------
// SPL rule write operations on DB playlists
// ---------------------------------------------------------------------------

/// Add a new default smart-playlist rule to the playlist with `playlist_id`
/// at position `pos` (0-based; `-1` to append at the end).
///
/// Returns the 0-based index of the inserted rule on success, `-1` on NULL
/// `db`, missing playlist, or non-smart playlist.  Mirrors
/// `itdb_splr_add_new()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_add_rule(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    pos: i32,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let insert_pos = if pos < 0 { None } else { Some(pos as usize) };
        let idx = pl.add_default_spl_rule(insert_pos);
        Some(idx as i32)
    })
}

/// Remove the smart-playlist rule at `rule_idx` from the playlist with
/// `playlist_id`.
///
/// Returns `1` on success, `0` when `db` is NULL, `playlist_id` is not
/// found, the playlist is not a smart playlist, or `rule_idx` is out of
/// range.  Mirrors `itdb_splr_remove()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_remove_rule(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        pl.remove_spl_rule(rule_idx as usize).map(|_| 1)
    })
}

/// Copy all SPL preferences and rules from the source playlist (`src_id`) to
/// the destination playlist (`dest_id`), replacing any existing rules.
///
/// Returns `1` on success, `0` when `db` is NULL, either ID is not found, or
/// either playlist is not a smart playlist.  Mirrors `itdb_spl_copy_rules()`
/// in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_copy_rules(
    db: *mut RpodlibItunesDb,
    dest_id: u64,
    src_id: u64,
) -> i32 {
    catching(0, || {
        if db.is_null() {
            return 0;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let src = match db_ref.playlist_by_id(src_id) {
            Some(p) => p.clone(),
            None => return 0,
        };
        let dest = match db_ref.playlist_by_id_mut(dest_id) {
            Some(p) => p,
            None => return 0,
        };
        if dest.copy_spl_rules_from(&src) {
            1
        } else {
            0
        }
    })
}

/// Validate and normalise the numeric sub-fields of the SPL rule at `rule_idx`
/// in the playlist with `playlist_id`, setting unused fields to their
/// canonical defaults for the rule's action type.
///
/// Returns `1` on success, `0` on NULL `db`, missing IDs, non-SPL playlist,
/// out-of-range `rule_idx`, or an invalid/unknown action type.  Mirrors
/// `itdb_splr_validate()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_validate_rule(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        let rules = pl.spl_rules.as_mut()?;
        let rule = rules.rules.get_mut(rule_idx as usize)?;
        Some(if rule.validate() { 1 } else { 0 })
    })
}

// ---------------------------------------------------------------------------
// Track duplicate
// ---------------------------------------------------------------------------

/// Deep-clone the track with `track_id` from the database, returning a new
/// owned handle.
///
/// Mirrors `itdb_track_duplicate()` in `itdb_track.c`: all string fields and
/// chapter data are copied.  The clone's ID is preserved — assign a fresh ID
/// (via [`rpodlib_owned_track_set_dbid`] etc.) or pass ID 0 before calling
/// [`rpodlib_itunesdb_add_track`] to avoid collisions.  Artwork metadata
/// fields are copied verbatim (the out-of-scope thumbnail payload is not
/// duplicated).
///
/// Returns NULL on NULL `db` or when `track_id` is not found.  Free with
/// [`rpodlib_track_free`].
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_track_duplicate(
    db: *const RpodlibItunesDb,
    track_id: u32,
) -> *mut RpodlibOwnedTrack {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb(db) }?;
        let track = db_ref.tracks.iter().find(|t| t.id == track_id)?;
        Some(owned_track_into_ptr(track.duplicate()))
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    fn cstr(s: &str) -> CString {
        CString::new(s).unwrap()
    }

    fn take_c_string(ptr: *mut c_char) -> String {
        assert!(!ptr.is_null());
        // SAFETY: ptr is a valid string returned by an rpodlib function.
        let value = unsafe { CStr::from_ptr(ptr) }.to_str().unwrap().to_owned();
        // SAFETY: ptr is owned by the caller and was allocated by rpodlib.
        unsafe { rpodlib_string_free(ptr) };
        value
    }

    fn build_play_counts(playcount: u32, skip_count: u32) -> Vec<u8> {
        const MAC_EPOCH_DIFF: u32 = 2_082_844_800;
        let mut data = Vec::new();
        data.extend_from_slice(b"mhdp");
        data.extend_from_slice(&0x60u32.to_le_bytes());
        data.extend_from_slice(&0x1cu32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        data.resize(0x60, 0);
        data.extend_from_slice(&playcount.to_le_bytes());
        data.extend_from_slice(&MAC_EPOCH_DIFF.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&skip_count.to_le_bytes());
        data.extend_from_slice(&MAC_EPOCH_DIFF.to_le_bytes());
        data
    }

    #[test]
    fn filename_conversion_ffi_uses_colon_format() {
        let fs_path = cstr("/iPod_Control/Music/F00/Test.MP3");
        let ipod = take_c_string(rpodlib_filename_fs_to_ipod(fs_path.as_ptr()));
        assert_eq!(ipod, ":iPod_Control:Music:F00:Test.MP3");

        let ipod_path = cstr(":iPod_Control:Music:F00:Test.MP3");
        let fs = take_c_string(rpodlib_filename_ipod_to_fs(ipod_path.as_ptr()));
        assert_eq!(fs, "/iPod_Control/Music/F00/Test.MP3");

        assert!(rpodlib_filename_fs_to_ipod(std::ptr::null()).is_null());
        assert!(rpodlib_filename_ipod_to_fs(std::ptr::null()).is_null());
    }

    #[test]
    fn track_filename_on_ipod_ffi_resolves_existing_path() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-ffi-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let actual_dir = root.join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&actual_dir).unwrap();
        let actual_file = actual_dir.join("Song.MP3");
        std::fs::write(&actual_file, b"").unwrap();

        let track = Track {
            ipod_path: Some(":ipod_control:music:f00:song.mp3".into()),
            ..Default::default()
        };
        let mountpoint = cstr(root.to_str().unwrap());
        let resolved = take_c_string(rpodlib_track_filename_on_ipod(
            track_to_ptr(&track),
            mountpoint.as_ptr(),
        ));
        let requested_file = root
            .join("ipod_control")
            .join("music")
            .join("f00")
            .join("song.mp3");
        let expected_file = if requested_file.exists() {
            requested_file
        } else {
            actual_file
        };
        assert_eq!(resolved, expected_file.to_str().unwrap());

        assert!(rpodlib_track_filename_on_ipod(std::ptr::null(), mountpoint.as_ptr()).is_null());
        assert!(rpodlib_track_filename_on_ipod(track_to_ptr(&track), std::ptr::null()).is_null());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cp_get_dest_filename_ffi_generates_destination() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-ffi-cp-dest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let music_f00 = root.join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&music_f00).unwrap();

        let mountpoint = cstr(root.to_str().unwrap());
        let source = cstr("/host/Music/Song.MP3");
        let dest = take_c_string(rpodlib_itunesdb_cp_get_dest_filename(
            std::ptr::null(),
            mountpoint.as_ptr(),
            source.as_ptr(),
        ));
        let dest_path = std::path::PathBuf::from(&dest);
        assert_eq!(dest_path.parent().unwrap(), music_f00.as_path());
        assert!(dest_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("libgpod"));
        assert!(dest.ends_with(".mp3"));

        assert!(rpodlib_itunesdb_cp_get_dest_filename(
            std::ptr::null(),
            std::ptr::null(),
            source.as_ptr()
        )
        .is_null());
        assert!(rpodlib_itunesdb_cp_get_dest_filename(
            std::ptr::null(),
            mountpoint.as_ptr(),
            std::ptr::null()
        )
        .is_null());

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cp_ffi_copies_bytes_and_handles_nulls() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-ffi-cp-file-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source.m4a");
        let dest = root.join("dest.m4a");
        std::fs::write(&source, b"song bytes").unwrap();
        let source_c = cstr(source.to_str().unwrap());
        let dest_c = cstr(dest.to_str().unwrap());

        assert_eq!(unsafe { rpodlib_cp(source_c.as_ptr(), dest_c.as_ptr()) }, 1);
        assert_eq!(std::fs::read(&dest).unwrap(), b"song bytes");
        assert_eq!(unsafe { rpodlib_cp(std::ptr::null(), dest_c.as_ptr()) }, 0);
        assert_eq!(
            unsafe { rpodlib_cp(source_c.as_ptr(), std::ptr::null()) },
            0
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn merge_playcounts_from_dir_ffi_updates_tracks_and_reports_source() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-ffi-playcounts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("Play Counts"), build_play_counts(3, 2)).unwrap();

        let db = itunesdb_into_ptr(ItunesDb {
            tracks: vec![Track {
                id: 7,
                play_count: 10,
                ..Default::default()
            }],
            ..Default::default()
        });
        let dir = cstr(root.to_str().unwrap());

        assert_eq!(
            unsafe { rpodlib_itunesdb_merge_playcounts_from_dir(db, dir.as_ptr()) },
            1
        );
        let track = rpodlib_itunesdb_track_by_id(db, 7);
        assert_eq!(rpodlib_track_play_count(track), 13);
        assert_eq!(rpodlib_track_recent_play_count(track), 3);
        assert_eq!(rpodlib_track_recent_skip_count(track), 2);

        assert_eq!(
            unsafe {
                rpodlib_itunesdb_merge_playcounts_from_dir(std::ptr::null_mut(), dir.as_ptr())
            },
            -1
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_merge_playcounts_from_dir(db, std::ptr::null()) },
            -1
        );

        unsafe { rpodlib_itunesdb_free(db) };
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn merge_playcounts_ffi_uses_database_device_timezone() {
        let root = std::env::temp_dir().join(format!("rpodlib-ffi-playcounts-tz-{}", std::process::id()));
        let device = root.join("iPod_Control/Device");
        let itunes = root.join("iPod_Control/iTunes");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&itunes).unwrap();
        let mut prefs = vec![0u8; 2924];
        prefs[0xb22..0xb24].copy_from_slice(&540i16.to_le_bytes());
        std::fs::write(device.join("Preferences"), prefs).unwrap();
        let mut counts = build_play_counts(1, 0);
        counts[0x64..0x68].copy_from_slice(&(2_082_844_800u32 + 5000).to_le_bytes());
        std::fs::write(itunes.join("Play Counts"), counts).unwrap();
        let db = itunesdb_into_ptr(ItunesDb { mountpoint: Some(root.clone()), tracks: vec![Track::new()], ..Default::default() });
        let dir = cstr(itunes.to_str().unwrap());
        // SAFETY: db and the directory string are valid for these calls.
        unsafe {
            assert_eq!(rpodlib_itunesdb_merge_playcounts_from_dir(db, dir.as_ptr()), 1);
            let db_ref = &*db.cast::<ItunesDb>();
            assert_eq!(db_ref.tracks[0].time_played, 1400);
            rpodlib_itunesdb_free(db);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn track_finalize_copy_ffi_updates_existing_track() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-ffi-finalize-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dest = root
            .join("iPod_Control")
            .join("Music")
            .join("F00")
            .join("Song.MP3");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, b"song bytes").unwrap();

        let db = itunesdb_into_ptr(ItunesDb {
            tracks: vec![Track {
                id: 7,
                ..Default::default()
            }],
            ..Default::default()
        });
        let mountpoint = cstr(root.to_str().unwrap());
        let dest_c = cstr(dest.to_str().unwrap());

        assert_eq!(
            unsafe {
                rpodlib_itunesdb_track_finalize_copy(db, 7, mountpoint.as_ptr(), dest_c.as_ptr())
            },
            1
        );
        let track = rpodlib_itunesdb_track_by_id(db, 7);
        assert_eq!(rpodlib_track_transferred(track), 1);
        let ipod_path = take_c_string(rpodlib_track_ipod_path(track));
        assert_eq!(ipod_path, ":iPod_Control:Music:F00:Song.MP3");

        assert_eq!(
            unsafe {
                rpodlib_itunesdb_track_finalize_copy(db, 999, mountpoint.as_ptr(), dest_c.as_ptr())
            },
            0
        );
        assert_eq!(
            unsafe {
                rpodlib_itunesdb_track_finalize_copy(
                    std::ptr::null_mut(),
                    7,
                    mountpoint.as_ptr(),
                    dest_c.as_ptr(),
                )
            },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn spl_action_known_matches_libgpod_recognised_codes() {
        assert_eq!(rpodlib_spl_action_known(0x0100_0002), 1); // CONTAINS
        assert_eq!(rpodlib_spl_action_known(0x0200_0800), 1); // BINARY_UNKNOWN2
        assert_eq!(rpodlib_spl_action_known(0), 0);
    }

    #[test]
    fn resolve_ipod_info_null_both_returns_invalid() {
        let ptr = rpodlib_resolve_ipod_info(std::ptr::null(), std::ptr::null());
        assert_eq!(ptr, rpodlib_invalid_ipod_info());
    }

    #[test]
    fn resolve_ipod_info_model_number_fallback() {
        let model = cstr("MA350");
        let ptr = rpodlib_resolve_ipod_info(std::ptr::null(), model.as_ptr());
        assert!(!ptr.is_null());

        let mn_ptr = rpodlib_ipod_info_model_number(ptr);
        assert!(!mn_ptr.is_null());
        // SAFETY: mn_ptr was returned by rpodlib_ipod_info_model_number.
        let model_str = unsafe { CStr::from_ptr(mn_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        // SAFETY: free the allocated string.
        unsafe { rpodlib_string_free(mn_ptr) };
        assert_eq!(model_str, "A350");
    }

    #[test]
    fn from_model_number_unknown_returns_null() {
        let model = cstr("ZZZZZ_NOT_A_MODEL");
        let ptr = rpodlib_ipod_info_from_model_number(model.as_ptr());
        assert!(ptr.is_null());
    }

    #[test]
    fn from_model_number_null_returns_null() {
        let ptr = rpodlib_ipod_info_from_model_number(std::ptr::null());
        assert!(ptr.is_null());
    }

    #[test]
    fn capacity_and_musicdirs_on_known_model() {
        let model = cstr("MA350");
        let ptr = rpodlib_resolve_ipod_info(std::ptr::null(), model.as_ptr());
        assert!(!ptr.is_null());
        assert!(rpodlib_ipod_info_capacity_gb(ptr) > 0.0);
        assert!(rpodlib_ipod_info_musicdirs(ptr) > 0);
    }

    #[test]
    fn generation_nano3_supports_video() {
        // Nano3 = generation 14
        assert_eq!(rpodlib_generation_supports_video(14), 1);
    }

    #[test]
    fn generation_shuffle1_is_shuffle() {
        // Shuffle1 = generation 9
        assert_eq!(rpodlib_generation_is_shuffle(9), 1);
    }

    #[test]
    fn generation_touch1_is_iphone_family() {
        // Touch1 = generation 20
        assert_eq!(rpodlib_generation_is_iphone_family(20), 1);
    }

    #[test]
    fn generation_checksum_type_matches_libgpod_values() {
        assert_eq!(rpodlib_generation_checksum_type(14), 1); // Nano3 -> hash58
        assert_eq!(rpodlib_generation_checksum_type(27), 2); // Nano5 -> hash72
        assert_eq!(rpodlib_generation_checksum_type(32), 3); // Nano6 -> hashAB
        assert_eq!(rpodlib_generation_checksum_type(16), 0); // Video1 -> none
    }

    #[test]
    fn generation_unknown_value_returns_zero() {
        assert_eq!(rpodlib_generation_supports_artwork(9999), 0);
        assert_eq!(rpodlib_generation_is_shuffle(9999), 0);
        assert_eq!(rpodlib_generation_checksum_type(9999), 0);
    }

    #[test]
    fn string_free_null_is_noop() {
        // SAFETY: null is safe per the documented contract.
        unsafe { rpodlib_string_free(std::ptr::null_mut()) };
    }

    #[test]
    fn get_control_dir_null_returns_null() {
        assert!(rpodlib_get_control_dir(std::ptr::null()).is_null());
    }

    #[test]
    fn get_device_dir_null_returns_null() {
        assert!(rpodlib_get_device_dir(std::ptr::null()).is_null());
    }

    #[test]
    fn model_name_string_known_value() {
        let s = rpodlib_ipod_info_model_name_string(11); // IpodModel::Shuffle = 11
        assert!(!s.is_null());
        // SAFETY: just returned by rpodlib_ipod_info_model_name_string.
        let name = unsafe { std::ffi::CStr::from_ptr(s) }.to_str().unwrap();
        assert_eq!(name, "Shuffle");
        unsafe { rpodlib_string_free(s) };
    }

    #[test]
    fn model_name_string_invalid_discriminant_returns_null() {
        assert!(rpodlib_ipod_info_model_name_string(9999).is_null());
    }

    #[test]
    fn generation_name_string_known_value() {
        let s = rpodlib_ipod_info_generation_name_string(5); // IpodGeneration::Photo = 5
        assert!(!s.is_null());
        // SAFETY: just returned by rpodlib_ipod_info_generation_name_string.
        let name = unsafe { std::ffi::CStr::from_ptr(s) }.to_str().unwrap();
        assert_eq!(name, "Photo");
        unsafe { rpodlib_string_free(s) };
    }

    #[test]
    fn generation_name_string_invalid_discriminant_returns_null() {
        assert!(rpodlib_ipod_info_generation_name_string(9999).is_null());
    }

    #[test]
    fn compress_itunescdb_null_returns_null() {
        let mut out_len: usize = 0;
        let ptr = unsafe { rpodlib_compress_itunescdb(std::ptr::null(), 0, &mut out_len) };
        assert!(ptr.is_null());
    }

    #[test]
    fn musicdirs_nonexistent_mountpoint_returns_zero() {
        let mp = cstr("/does/not/exist/rpodlib-test");
        assert_eq!(rpodlib_musicdirs_number_by_mountpoint(mp.as_ptr()), 0);
    }

    #[test]
    fn wide_rating_ffi_preserves_existing_byte_accessor() {
        let db = rpodlib_itunesdb_new();
        let track = rpodlib_track_new();
        // SAFETY: handles are live and ownership is transferred once.
        unsafe {
            rpodlib_owned_track_set_rating_u32(track, 0x1234);
            let id = rpodlib_itunesdb_add_track(db, track, 0, -1);
            let borrowed = rpodlib_itunesdb_track_by_id(db, id);
            assert_eq!(rpodlib_track_rating_u32(borrowed), 0x1234);
            assert_eq!(rpodlib_track_rating(borrowed), 0x34);
            rpodlib_itunesdb_free(db);
        }
        assert_eq!(rpodlib_track_rating_u32(std::ptr::null()), 0);
    }

    #[test]
    fn storage_info_ffi_reports_capacity_and_preserves_outputs_on_failure() {
        let root = std::env::temp_dir();
        let path = cstr(root.to_str().unwrap());
        let expected = crate::storage::storage_info(&root).unwrap();
        let (mut capacity, mut free) = (11, 22);
        // SAFETY: strings and output pointers remain valid for each call.
        unsafe {
            assert_eq!(
                rpodlib_storage_info(path.as_ptr(), &mut capacity, &mut free),
                1
            );
            assert_eq!(capacity, expected.capacity);
            assert!(free <= capacity);
            capacity = 11;
            free = 22;
            assert_eq!(
                rpodlib_storage_info(std::ptr::null(), &mut capacity, &mut free),
                0
            );
            assert_eq!(
                rpodlib_storage_info(path.as_ptr(), std::ptr::null_mut(), &mut free),
                0
            );
            assert_eq!(
                rpodlib_storage_info(path.as_ptr(), &mut capacity, std::ptr::null_mut()),
                0
            );
            let missing = cstr(
                root.join(format!("rpodlib-no-storage-{}", std::process::id()))
                    .join("missing")
                    .to_str()
                    .unwrap(),
            );
            assert_eq!(
                rpodlib_storage_info(missing.as_ptr(), &mut capacity, &mut free),
                0
            );
            let invalid = [0xffu8, 0];
            assert_eq!(
                rpodlib_storage_info(invalid.as_ptr().cast(), &mut capacity, &mut free),
                0
            );
        }
        assert_eq!((capacity, free), (11, 22));
    }

    #[test]
    fn read_prefs_timezone_null_returns_sentinel() {
        assert_eq!(rpodlib_read_prefs_timezone(std::ptr::null()), i32::MIN);
    }

    #[test]
    fn read_prefs_timezone_missing_file_returns_sentinel() {
        let path = cstr("/does/not/exist/Preferences");
        assert_eq!(rpodlib_read_prefs_timezone(path.as_ptr()), i32::MIN);
    }

    // -----------------------------------------------------------------------
    // SysInfo parse / free
    // -----------------------------------------------------------------------

    const MINIMAL_SYSINFO_XML: &str = r#"<?xml version="1.0"?>
<plist version="1.0">
  <dict>
    <key>SerialNumber</key><string>SN_TEST</string>
    <key>FamilyID</key><integer>12345</integer>
    <key>PodcastsSupported</key><true/>
    <key>SQLiteDB</key><true/>
    <key>DBVersion</key><integer>4</integer>
    <key>ShadowDBVersion</key><integer>1</integer>
    <key>SupportsSparseArtwork</key><true/>
  </dict>
</plist>"#;

    #[test]
    fn sysinfo_parse_null_returns_null() {
        // SAFETY: null is documented as safe.
        let ptr = unsafe { rpodlib_sysinfo_parse(std::ptr::null(), 0) };
        assert!(ptr.is_null());
    }

    #[test]
    fn sysinfo_parse_zero_len_returns_null() {
        let xml = cstr(MINIMAL_SYSINFO_XML);
        // SAFETY: valid pointer but len == 0.
        let ptr = unsafe { rpodlib_sysinfo_parse(xml.as_ptr(), 0) };
        assert!(ptr.is_null());
    }

    #[test]
    fn sysinfo_parse_invalid_xml_returns_null() {
        let xml = cstr("not xml at all");
        // SAFETY: valid pointer and length.
        let ptr = unsafe { rpodlib_sysinfo_parse(xml.as_ptr(), xml.as_bytes().len()) };
        assert!(ptr.is_null());
    }

    #[test]
    fn sysinfo_parse_valid_xml_returns_non_null_and_free_works() {
        let xml = cstr(MINIMAL_SYSINFO_XML);
        // SAFETY: valid pointer and length.
        let ptr = unsafe { rpodlib_sysinfo_parse(xml.as_ptr(), xml.as_bytes().len()) };
        assert!(!ptr.is_null());
        // SAFETY: ptr was returned by rpodlib_sysinfo_parse.
        unsafe { rpodlib_sysinfo_free(ptr) };
    }

    #[test]
    fn sysinfo_free_null_is_noop() {
        // SAFETY: null is documented as a no-op.
        unsafe { rpodlib_sysinfo_free(std::ptr::null_mut()) };
    }

    // -----------------------------------------------------------------------
    // rpodlib_device_caps_* — null sysinfo matches generation-only fallback
    // -----------------------------------------------------------------------

    #[test]
    fn device_caps_null_sysinfo_matches_generation_functions() {
        // Classic1 = generation 18
        let gen = 18i32;
        assert_eq!(
            rpodlib_device_caps_supports_artwork(gen, std::ptr::null()),
            rpodlib_generation_supports_artwork(gen)
        );
        assert_eq!(
            rpodlib_device_caps_supports_photo(gen, std::ptr::null()),
            rpodlib_generation_supports_photo(gen)
        );
        assert_eq!(
            rpodlib_device_caps_supports_chapter_image(gen, std::ptr::null()),
            rpodlib_generation_supports_chapter_image(gen)
        );
        assert_eq!(
            rpodlib_device_caps_supports_video(gen, std::ptr::null()),
            rpodlib_generation_supports_video(gen)
        );
        assert_eq!(
            rpodlib_device_caps_supports_podcast(gen, std::ptr::null()),
            rpodlib_generation_supports_podcast(gen)
        );
        assert_eq!(
            rpodlib_device_caps_supports_sqlite(gen, std::ptr::null()),
            rpodlib_generation_supports_sqlite(gen)
        );
        assert_eq!(
            rpodlib_device_caps_supports_sparse_artwork(gen, std::ptr::null()),
            rpodlib_generation_supports_sparse_artwork(gen)
        );
        assert_eq!(
            rpodlib_device_caps_is_shuffle(gen, std::ptr::null()),
            rpodlib_generation_is_shuffle(gen)
        );
        assert_eq!(
            rpodlib_device_caps_is_iphone_family(gen, std::ptr::null()),
            rpodlib_generation_is_iphone_family(gen)
        );
        assert_eq!(
            rpodlib_device_caps_shadow_db_version(gen, std::ptr::null()),
            rpodlib_generation_shadow_db_version(gen)
        );
        assert_eq!(
            rpodlib_device_caps_checksum_type(gen, std::ptr::null()),
            rpodlib_generation_checksum_type(gen)
        );
    }

    #[test]
    fn device_caps_unknown_generation_returns_zero() {
        assert_eq!(
            rpodlib_device_caps_supports_artwork(9999, std::ptr::null()),
            0
        );
        assert_eq!(
            rpodlib_device_caps_supports_sqlite(9999, std::ptr::null()),
            0
        );
        assert_eq!(rpodlib_device_caps_checksum_type(9999, std::ptr::null()), 0);
    }

    // -----------------------------------------------------------------------
    // rpodlib_device_caps_* — sysinfo overrides generation fallbacks
    // -----------------------------------------------------------------------

    fn parse_minimal_sysinfo() -> *mut RpodlibSysInfo {
        let xml = CString::new(MINIMAL_SYSINFO_XML).unwrap();
        // SAFETY: valid pointer and length.
        unsafe { rpodlib_sysinfo_parse(xml.as_ptr(), xml.as_bytes().len()) }
    }

    #[test]
    fn device_caps_sqlite_sysinfo_true_overrides_generation() {
        // Nano1 (gen 12) does NOT support sqlite by generation.
        assert_eq!(rpodlib_generation_supports_sqlite(12), 0);

        let sysinfo = parse_minimal_sysinfo();
        assert!(!sysinfo.is_null());
        // With sysinfo SQLiteDB=true, result is 1.
        assert_eq!(rpodlib_device_caps_supports_sqlite(12, sysinfo), 1);
        // SAFETY: sysinfo was just parsed.
        unsafe { rpodlib_sysinfo_free(sysinfo) };
    }

    #[test]
    fn device_caps_podcast_sysinfo_true_overrides_generation() {
        // Mobile (gen 6) does NOT support podcasts by generation.
        assert_eq!(rpodlib_generation_supports_podcast(6), 0);

        let sysinfo = parse_minimal_sysinfo();
        assert!(!sysinfo.is_null());
        // With sysinfo PodcastsSupported=true, result is 1.
        assert_eq!(rpodlib_device_caps_supports_podcast(6, sysinfo), 1);
        // SAFETY: sysinfo was just parsed.
        unsafe { rpodlib_sysinfo_free(sysinfo) };
    }

    #[test]
    fn device_caps_iphone_family_via_sysinfo_family_id() {
        // Classic1 (gen 18) is not iPhone-family by generation.
        assert_eq!(rpodlib_generation_is_iphone_family(18), 0);

        // FamilyID 12345 >= 10000 → iPhone-family.
        let sysinfo = parse_minimal_sysinfo();
        assert!(!sysinfo.is_null());
        assert_eq!(rpodlib_device_caps_is_iphone_family(18, sysinfo), 1);
        // SAFETY: sysinfo was just parsed.
        unsafe { rpodlib_sysinfo_free(sysinfo) };
    }

    #[test]
    fn device_caps_shadow_db_version_from_sysinfo() {
        // Classic1 (gen 18) has unknown shadow-DB by generation.
        assert_eq!(rpodlib_generation_shadow_db_version(18), 0);

        // ShadowDBVersion=1 in sysinfo → v1.
        let sysinfo = parse_minimal_sysinfo();
        assert!(!sysinfo.is_null());
        assert_eq!(rpodlib_device_caps_shadow_db_version(18, sysinfo), 1);
        // SAFETY: sysinfo was just parsed.
        unsafe { rpodlib_sysinfo_free(sysinfo) };
    }

    #[test]
    fn device_caps_checksum_type_from_sysinfo_db_version() {
        // Nano3 (gen 14) is hash58 by generation.
        assert_eq!(rpodlib_generation_checksum_type(14), 1);

        // DBVersion=4 in sysinfo takes precedence -> hash72.
        let sysinfo = parse_minimal_sysinfo();
        assert!(!sysinfo.is_null());
        assert_eq!(rpodlib_device_caps_checksum_type(14, sysinfo), 2);
        // SAFETY: sysinfo was just parsed.
        unsafe { rpodlib_sysinfo_free(sysinfo) };
    }

    #[test]
    fn device_caps_sparse_artwork_sysinfo_true() {
        // Nano1 (gen 12) does NOT support sparse artwork by generation.
        assert_eq!(rpodlib_generation_supports_sparse_artwork(12), 0);

        let sysinfo = parse_minimal_sysinfo();
        assert!(!sysinfo.is_null());
        assert_eq!(rpodlib_device_caps_supports_sparse_artwork(12, sysinfo), 1);
        // SAFETY: sysinfo was just parsed.
        unsafe { rpodlib_sysinfo_free(sysinfo) };
    }

    #[test]
    fn mhsd5_playlist_accessors_use_private_list() {
        let db = ItunesDb {
            version: 1,
            tracks: vec![],
            playlists: vec![Playlist {
                id: 1,
                name: "Normal".into(),
                is_master: false,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            }],
            mhsd5_playlists: vec![Playlist {
                id: 2,
                name: "Private".into(),
                is_master: false,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![42],
                is_spl: true,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: Some(7),
            }],
            ..Default::default()
        };
        let db = itunesdb_into_ptr(db);

        assert_eq!(rpodlib_itunesdb_playlist_count(db), 1);
        assert_eq!(rpodlib_itunesdb_mhsd5_playlist_count(db), 1);
        assert!(rpodlib_itunesdb_mhsd5_playlist_at(db, 1).is_null());

        let normal = rpodlib_itunesdb_playlist_at(db, 0);
        assert_eq!(rpodlib_playlist_mhsd5_type(normal), -1);

        let private = rpodlib_itunesdb_mhsd5_playlist_at(db, 0);
        assert!(!private.is_null());
        assert_eq!(rpodlib_playlist_id(private), 2);
        assert_eq!(rpodlib_playlist_mhsd5_type(private), 7);
        assert_eq!(rpodlib_playlist_track_count(private), 1);
        assert_eq!(rpodlib_playlist_track_id_at(private, 0), 42);

        // SAFETY: db was produced by itunesdb_into_ptr above.
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_type_predicates_and_setters() {
        use crate::itunesdb::{ItunesDb, Playlist};

        let db_inner = ItunesDb {
            playlists: vec![
                Playlist {
                    id: 1,
                    is_master: true,
                    ..Playlist::new("Master", false)
                },
                Playlist {
                    id: 2,
                    is_podcast: true,
                    ..Playlist::new("Podcasts", false)
                },
                Playlist {
                    id: 3,
                    ..Playlist::new("Normal", false)
                },
            ],
            ..Default::default()
        };
        let db = itunesdb_into_ptr(db_inner);

        let master = rpodlib_itunesdb_playlist_at(db, 0);
        let pods = rpodlib_itunesdb_playlist_at(db, 1);
        let normal = rpodlib_itunesdb_playlist_at(db, 2);

        assert_eq!(rpodlib_playlist_is_mpl(master), 1);
        assert_eq!(rpodlib_playlist_is_mpl(pods), 0);
        assert_eq!(rpodlib_playlist_is_podcasts(pods), 1);
        assert_eq!(rpodlib_playlist_is_podcasts(normal), 0);

        assert_eq!(rpodlib_playlist_is_mpl(std::ptr::null()), 0);
        assert_eq!(rpodlib_playlist_is_podcasts(std::ptr::null()), 0);

        // set_mpl via DB
        // SAFETY: db was produced by itunesdb_into_ptr above.
        assert_eq!(unsafe { rpodlib_itunesdb_set_playlist_mpl(db, 3) }, 1);
        let now_master = rpodlib_itunesdb_playlist_at(db, 2);
        assert_eq!(rpodlib_playlist_is_mpl(now_master), 1);

        // set_podcasts via DB
        // SAFETY: db was produced by itunesdb_into_ptr above.
        assert_eq!(unsafe { rpodlib_itunesdb_set_playlist_podcasts(db, 3) }, 1);
        let now_pods = rpodlib_itunesdb_playlist_at(db, 2);
        assert_eq!(rpodlib_playlist_is_podcasts(now_pods), 1);

        // missing ID returns 0
        assert_eq!(unsafe { rpodlib_itunesdb_set_playlist_mpl(db, 999) }, 0);

        // SAFETY: db was produced by itunesdb_into_ptr above.
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn remove_and_move_playlist_ffi() {
        use crate::itunesdb::{ItunesDb, Playlist};

        let db_inner = ItunesDb {
            playlists: vec![
                Playlist {
                    id: 10,
                    ..Playlist::new("A", false)
                },
                Playlist {
                    id: 20,
                    ..Playlist::new("B", false)
                },
                Playlist {
                    id: 30,
                    ..Playlist::new("C", false)
                },
            ],
            ..Default::default()
        };
        let db = itunesdb_into_ptr(db_inner);

        // move playlist 30 to position 0
        // SAFETY: db was produced by itunesdb_into_ptr above.
        assert_eq!(unsafe { rpodlib_itunesdb_move_playlist(db, 30, 0) }, 1);
        let first = rpodlib_itunesdb_playlist_at(db, 0);
        assert_eq!(rpodlib_playlist_id(first), 30);

        // move missing ID returns 0
        assert_eq!(unsafe { rpodlib_itunesdb_move_playlist(db, 999, 0) }, 0);

        // remove playlist 20
        // SAFETY: db was produced by itunesdb_into_ptr above.
        assert_eq!(unsafe { rpodlib_itunesdb_remove_playlist(db, 20) }, 1);
        assert_eq!(rpodlib_itunesdb_playlist_count(db), 2);

        // remove missing ID returns 0
        assert_eq!(unsafe { rpodlib_itunesdb_remove_playlist(db, 999) }, 0);

        // null db returns 0 for all mutation functions
        assert_eq!(
            unsafe { rpodlib_itunesdb_remove_playlist(std::ptr::null_mut(), 10) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_move_playlist(std::ptr::null_mut(), 10, 0) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_set_playlist_mpl(std::ptr::null_mut(), 10) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_set_playlist_podcasts(std::ptr::null_mut(), 10) },
            0
        );

        // SAFETY: db was produced by itunesdb_into_ptr above.
        unsafe { rpodlib_itunesdb_free(db) };
    }
}

// ---------------------------------------------------------------------------
// Time conversion helpers — mirrors itdb_time_* in itdb_itunesdb.c
// ---------------------------------------------------------------------------

/// Return the current time as a Unix timestamp (seconds since 1970-01-01).
///
/// Mirrors `itdb_time_get_mac_time()` in `itdb_itunesdb.c`.  The "mac time"
/// and "host time" representations have been identical (plain Unix seconds)
/// since libgpod 0.6; this function is equivalent to `time(NULL)`.
#[no_mangle]
pub extern "C" fn rpodlib_time_get_mac_time() -> i64 {
    catching(0, crate::itunesdb::time_get_mac_time)
}

/// Convert a libgpod timestamp to a host timestamp.  Identity no-op.
///
/// Mirrors `itdb_time_mac_to_host()`.  Deprecated in libgpod since both
/// representations are plain Unix seconds; kept for API completeness.
#[no_mangle]
pub extern "C" fn rpodlib_time_mac_to_host(t: i64) -> i64 {
    catching(t, || crate::itunesdb::time_mac_to_host(t))
}

/// Convert a host timestamp to a libgpod timestamp.  Identity no-op.
///
/// Mirrors `itdb_time_host_to_mac()`.  Deprecated in libgpod since both
/// representations are plain Unix seconds; kept for API completeness.
#[no_mangle]
pub extern "C" fn rpodlib_time_host_to_mac(t: i64) -> i64 {
    catching(t, || crate::itunesdb::time_host_to_mac(t))
}

// ---------------------------------------------------------------------------
// ItunesDb mountpoint + musicdirs + duplicate
// ---------------------------------------------------------------------------

/// Set the host-filesystem mountpoint on `db` and reset the cached music-dir
/// count.
///
/// Mirrors `itdb_set_mountpoint()` in `itdb_itunesdb.c`.  Passing `NULL` for
/// `mountpoint` clears the stored path (same as calling with an empty string
/// in libgpod, but cleaner for C callers).
///
/// # Safety
/// `db` must be null or a valid handle not yet freed.  `mountpoint` must be
/// null or a valid NUL-terminated UTF-8 C string for the lifetime of this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_set_mountpoint(
    db: *mut RpodlibItunesDb,
    mountpoint: *const c_char,
) {
    catching((), || {
        if db.is_null() {
            return;
        }
        // SAFETY: `db` is non-null and from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { &mut *db.cast::<ItunesDb>() };
        let mp = if mountpoint.is_null() {
            None
        } else {
            // SAFETY: caller guarantees valid NUL-terminated C string.
            let s = unsafe { std::ffi::CStr::from_ptr(mountpoint) };
            s.to_str().ok().map(std::path::PathBuf::from)
        };
        db_ref.set_mountpoint(mp);
    });
}

/// Return the current mountpoint of `db`, or NULL when none is set.
///
/// The returned string is a fresh copy; free with `rpodlib_string_free`.
/// Mirrors `itdb_get_mountpoint()` in `itdb_itunesdb.c`.
///
/// # Safety
/// `db` must be null or a valid handle not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_get_mountpoint(
    db: *const RpodlibItunesDb,
) -> *mut c_char {
    catching(std::ptr::null_mut(), || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) };
        opt_str_to_ptr(
            db.and_then(|db| db.get_mountpoint())
                .and_then(|p| p.to_str()),
        )
    })
}

/// Return the number of `Fnn` music directories under the iPod mountpoint.
///
/// Mirrors `itdb_musicdirs_number()` in `itdb_itunesdb.c`.  Returns `0` on
/// NULL input or when no mountpoint is set.
///
/// # Safety
/// `db` must be null or a valid handle not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_musicdirs_number(db: *const RpodlibItunesDb) -> i32 {
    catching(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) };
        db.map_or(0, |db| db.musicdirs_number() as i32)
    })
}

/// Return a deep clone of `db` as a new heap-allocated handle.
///
/// Mirrors `itdb_duplicate()` in `itdb_itunesdb.c` (which is a stub
/// returning NULL in C).  Free the returned handle with
/// `rpodlib_itunesdb_free`.  Returns NULL on NULL input.
///
/// # Safety
/// `db` must be null or a valid handle not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_duplicate(
    db: *const RpodlibItunesDb,
) -> *mut RpodlibItunesDb {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        Some(itunesdb_into_ptr(db.duplicate()))
    })
}

// ---------------------------------------------------------------------------
// FlatSysInfo FFI — mirrors itdb_device_read/write/get/set_sysinfo,
//                   itdb_device_get_uuid, itdb_device_get_hex_uuid
// ---------------------------------------------------------------------------

/// Create a new empty `FlatSysInfo` store.
///
/// The caller owns the returned pointer and must free it with
/// [`rpodlib_flat_sysinfo_free`].
#[no_mangle]
pub extern "C" fn rpodlib_flat_sysinfo_new() -> *mut RpodlibFlatSysInfo {
    flat_sysinfo_into_ptr(FlatSysInfo::default())
}

/// Read `SysInfo` from the given mountpoint and return a populated store.
///
/// Mirrors `itdb_device_read_sysinfo` + `itdb_device_read_sysinfo_extended`
/// in `itdb_device.c`.  Returns NULL on failure (missing device dir or
/// `SysInfo` file).  The caller owns the returned pointer and must free it
/// with [`rpodlib_flat_sysinfo_free`].
///
/// # Safety
/// `mountpoint` must be a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_read(
    mountpoint: *const c_char,
) -> *mut RpodlibFlatSysInfo {
    catching_opt(std::ptr::null_mut(), || {
        if mountpoint.is_null() {
            return None;
        }
        let mp = unsafe { CStr::from_ptr(mountpoint) }.to_str().ok()?;
        let info = FlatSysInfo::read(mp)?;
        Some(flat_sysinfo_into_ptr(info))
    })
}

/// Write the `SysInfo` file to the device directory under `mountpoint`.
///
/// Mirrors `itdb_device_write_sysinfo` in `itdb_device.c`.
/// Returns `1` on success, `0` on failure.
///
/// # Safety
/// `info` and `mountpoint` must be valid non-NULL pointers.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_write(
    info: *const RpodlibFlatSysInfo,
    mountpoint: *const c_char,
) -> i32 {
    catching_opt(0, || {
        let info = unsafe { ptr_to_flat_sysinfo(info) }?;
        if mountpoint.is_null() {
            return None;
        }
        let mp = unsafe { CStr::from_ptr(mountpoint) }.to_str().ok()?;
        info.write(mp).ok()?;
        Some(1)
    })
}

/// Free a `RpodlibFlatSysInfo` handle.
///
/// # Safety
/// `info` must be NULL or a pointer from [`rpodlib_flat_sysinfo_new`] or
/// [`rpodlib_flat_sysinfo_read`] that has not yet been freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_free(info: *mut RpodlibFlatSysInfo) {
    if !info.is_null() {
        // SAFETY: info is non-null and from flat_sysinfo_into_ptr (Box raw ptr).
        drop(unsafe { Box::from_raw(info.cast::<FlatSysInfo>()) });
    }
}

/// Retrieve the value for `field` from the store.
///
/// Returns a freshly allocated C string (free with `rpodlib_string_free`) or
/// NULL when the field is absent.  Mirrors `itdb_device_get_sysinfo`.
///
/// # Safety
/// `info` and `field` must be valid non-NULL pointers.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_get(
    info: *const RpodlibFlatSysInfo,
    field: *const c_char,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        let info = unsafe { ptr_to_flat_sysinfo(info) }?;
        if field.is_null() {
            return None;
        }
        let field = unsafe { CStr::from_ptr(field) }.to_str().ok()?;
        let value = info.get(field)?;
        CString::new(value).ok().map(CString::into_raw)
    })
}

/// Insert or remove a field.  Passing NULL for `value` removes the field.
///
/// Mirrors `itdb_device_set_sysinfo` in `itdb_device.c`.
///
/// # Safety
/// `info` must be non-NULL; `field` must be a valid NUL-terminated C string;
/// `value` may be NULL to remove the field.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_set(
    info: *mut RpodlibFlatSysInfo,
    field: *const c_char,
    value: *const c_char,
) {
    catching_opt((), || {
        let info = unsafe { ptr_to_flat_sysinfo_mut(info) }?;
        if field.is_null() {
            return None;
        }
        let field = unsafe { CStr::from_ptr(field) }.to_str().ok()?;
        let value = if value.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(value) }.to_str().ok()?)
        };
        info.set(field, value);
        Some(())
    });
}

/// Return the `FirewireGuid` string from the store, or NULL when absent.
///
/// The returned string is freshly allocated; free with `rpodlib_string_free`.
/// Mirrors `itdb_device_get_uuid` in `itdb_device.c`.
///
/// # Safety
/// `info` must be NULL or a valid handle not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_get_uuid(
    info: *const RpodlibFlatSysInfo,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        let info = unsafe { ptr_to_flat_sysinfo(info) }?;
        let uuid = info.get_uuid()?;
        CString::new(uuid).ok().map(CString::into_raw)
    })
}

/// Decode `FirewireGuid` as a 20-byte binary array into `out_uuid20`.
///
/// Returns `1` on success, `0` when the field is absent or the hex is invalid.
/// Mirrors `itdb_device_get_hex_uuid` in `itdb_device.c`.
///
/// # Safety
/// `info` must be NULL or a valid handle; `out_uuid20` must point to at least
/// 20 bytes of writable memory.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_flat_sysinfo_get_hex_uuid(
    info: *const RpodlibFlatSysInfo,
    out_uuid20: *mut u8,
) -> i32 {
    catching_opt(0, || {
        if out_uuid20.is_null() {
            return None;
        }
        let info = unsafe { ptr_to_flat_sysinfo(info) }?;
        let uuid = info.get_hex_uuid()?;
        // SAFETY: caller guarantees out_uuid20 points to ≥20 bytes.
        unsafe { std::ptr::copy_nonoverlapping(uuid.as_ptr(), out_uuid20, 20) };
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// ChapterData FFI — mirrors itdb_chapterdata.c
// ---------------------------------------------------------------------------

/// Create a new empty `ChapterData`.
///
/// Mirrors `itdb_chapterdata_new()`.  The caller owns the returned pointer and
/// must free it with [`rpodlib_chapterdata_free`], unless ownership is
/// transferred via [`rpodlib_owned_track_set_chapterdata`].
#[no_mangle]
pub extern "C" fn rpodlib_chapterdata_new() -> *mut RpodlibChapterData {
    catching_opt(std::ptr::null_mut(), || {
        Some(chapterdata_into_ptr(crate::chapterdata::ChapterData::new()))
    })
}

/// Free an owned `ChapterData` previously created by [`rpodlib_chapterdata_new`].
///
/// Mirrors `itdb_chapterdata_free()`.  Passing NULL is a no-op.  Do **not**
/// free borrowed pointers returned by [`rpodlib_track_chapterdata`].
///
/// # Safety
/// `cd` must be null or an owned pointer created by `rpodlib_chapterdata_new`
/// that has not yet been freed or transferred.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_free(cd: *mut RpodlibChapterData) {
    if cd.is_null() {
        return;
    }
    // SAFETY: `cd` was produced by `chapterdata_into_ptr` (Box::into_raw).
    drop(unsafe { Box::from_raw(cd.cast::<crate::chapterdata::ChapterData>()) });
}

/// Return the number of chapters in `cd`.  Returns 0 on NULL input.
///
/// Mirrors `g_list_length(chapterdata->chapters)`.
///
/// # Safety
/// `cd` must be null or a valid `RpodlibChapterData` pointer (owned or borrowed).
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_chapter_count(cd: *const RpodlibChapterData) -> u32 {
    catching_opt(0, || {
        // SAFETY: `cd` is null or a valid pointer per caller contract.
        let cd = unsafe { ptr_to_chapterdata(cd) }?;
        Some(cd.chapters.len() as u32)
    })
}

/// Return the start position (ms) of chapter `idx`.  Returns 0 on NULL or
/// out-of-bounds input.
///
/// # Safety
/// `cd` must be null or a valid `RpodlibChapterData` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_chapter_startpos(
    cd: *const RpodlibChapterData,
    idx: u32,
) -> u32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let cd = unsafe { ptr_to_chapterdata(cd) }?;
        cd.chapters.get(idx as usize).map(|ch| ch.startpos)
    })
}

/// Return the title of chapter `idx` as a newly allocated C string that the
/// caller must free with [`rpodlib_string_free`].  Returns NULL when `cd` is
/// NULL, `idx` is out of bounds, or the chapter has no title.
///
/// # Safety
/// `cd` must be null or a valid `RpodlibChapterData` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_chapter_title(
    cd: *const RpodlibChapterData,
    idx: u32,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: per caller contract.
        let cd = unsafe { ptr_to_chapterdata(cd) }?;
        let ch = cd.chapters.get(idx as usize)?;
        opt_str_to_ptr(ch.chaptertitle.as_deref()).into()
    })
}

/// Append a chapter with `startpos` (ms) and NUL-terminated `title` to `cd`.
///
/// Mirrors `itdb_chapterdata_add_chapter()`.  NULL `cd` or NULL `title` is a
/// no-op.
///
/// # Safety
/// `cd` must be null or an owned `RpodlibChapterData` pointer not yet freed.
/// `title` must be null or a valid NUL-terminated C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_add_chapter(
    cd: *mut RpodlibChapterData,
    startpos: u32,
    title: *const c_char,
) {
    catching((), || {
        // SAFETY: per caller contract.
        if let (Some(cd), Some(title_str)) = (unsafe { ptr_to_chapterdata_mut(cd) }, unsafe {
            cstr_to_str(title)
        }) {
            cd.add_chapter(startpos, title_str);
        }
    });
}

/// Owned standalone chapter. C callers only see an opaque pointer.
pub struct RpodlibChapter(crate::Chapter);

/// Allocate an empty chapter (zero start time and no title).
#[no_mangle]
pub extern "C" fn rpodlib_chapter_new() -> *mut RpodlibChapter {
    catching(std::ptr::null_mut(), || {
        Box::into_raw(Box::new(RpodlibChapter(crate::Chapter::default())))
    })
}

/// Detach a chapter by index. The caller owns the returned chapter.
///
/// # Safety
/// `cd` must be null or a live, exclusively owned chapter collection.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_unlink_chapter(
    cd: *mut RpodlibChapterData,
    idx: u32,
) -> *mut RpodlibChapter {
    catching_opt(std::ptr::null_mut(), || {
        let cd = unsafe { ptr_to_chapterdata_mut(cd) }?;
        let chapter = cd.unlink_chapter(idx as usize)?;
        Some(Box::into_raw(Box::new(RpodlibChapter(chapter))))
    })
}

/// Duplicate a chapter and its title.
///
/// # Safety
/// `chapter` must be null or a live chapter handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapter_duplicate(
    chapter: *const RpodlibChapter,
) -> *mut RpodlibChapter {
    catching_opt(std::ptr::null_mut(), || {
        let chapter = unsafe { chapter.as_ref() }?;
        Some(Box::into_raw(Box::new(RpodlibChapter(chapter.0.clone()))))
    })
}

/// Return the start time in milliseconds, or zero for null.
///
/// # Safety
/// `chapter` must be null or a live chapter handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapter_startpos(chapter: *const RpodlibChapter) -> u32 {
    catching_opt(0, || Some(unsafe { chapter.as_ref() }?.0.startpos))
}

/// Copy the title for the caller to free with rpodlib_string_free.
///
/// # Safety
/// `chapter` must be null or a live chapter handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapter_title(chapter: *const RpodlibChapter) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        let chapter = unsafe { chapter.as_ref() }?;
        Some(opt_str_to_ptr(chapter.0.chaptertitle.as_deref()))
    })
}

/// Release an owned chapter.
///
/// # Safety
/// `chapter` must be null or a live, exclusively owned handle returned by
/// chapter_new, chapter_duplicate or chapterdata_unlink_chapter.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapter_free(chapter: *mut RpodlibChapter) {
    catching((), || {
        if !chapter.is_null() {
            unsafe { drop(Box::from_raw(chapter)) };
        }
    });
}

/// Remove the chapter at zero-based `idx` from `cd`.
///
/// Mirrors `itdb_chapterdata_remove_chapter()` (by index).  NULL `cd` or
/// out-of-bounds `idx` is a no-op.
///
/// # Safety
/// `cd` must be null or an owned `RpodlibChapterData` pointer not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_remove_chapter(cd: *mut RpodlibChapterData, idx: u32) {
    catching((), || {
        // SAFETY: per caller contract.
        if let Some(cd) = unsafe { ptr_to_chapterdata_mut(cd) } {
            cd.remove_chapter(idx as usize);
        }
    });
}

/// Remove all chapters from `cd`.
///
/// Mirrors `itdb_chapterdata_remove_chapters()`.  NULL `cd` is a no-op.
///
/// # Safety
/// `cd` must be null or an owned `RpodlibChapterData` pointer not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_remove_all(cd: *mut RpodlibChapterData) {
    catching((), || {
        // SAFETY: per caller contract.
        if let Some(cd) = unsafe { ptr_to_chapterdata_mut(cd) } {
            cd.chapters.clear();
        }
    });
}

/// Return a **borrowed** pointer to the chapter data of `track`, or NULL when
/// the track has no chapter data.
///
/// The returned pointer is valid only while the owning `RpodlibItunesDb` is
/// alive.  Do **not** free it.
///
/// # Safety
/// `track` must be null or a valid borrowed `RpodlibTrack` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_track_chapterdata(
    track: *const RpodlibTrack,
) -> *const RpodlibChapterData {
    catching_opt(std::ptr::null(), || {
        // SAFETY: per caller contract.
        let track = unsafe { ptr_to_track(track) }?;
        track.chapterdata.as_ref().map(chapterdata_to_ptr)
    })
}

/// Set the chapter data on an owned (not-yet-added) track, transferring
/// ownership of `cd` to the track.
///
/// Passing NULL for `cd` clears the track's chapter data.  After this call
/// the `cd` pointer is no longer valid — do **not** free it.
///
/// Mirrors the C pattern `track->chapterdata = chapterdata`.
///
/// # Safety
/// `track` must be null or an owned `RpodlibOwnedTrack` pointer not yet added
/// or freed.  `cd` must be null or an owned `RpodlibChapterData` pointer not
/// yet freed or transferred.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_owned_track_set_chapterdata(
    track: *mut RpodlibOwnedTrack,
    cd: *mut RpodlibChapterData,
) {
    catching((), || {
        // SAFETY: per caller contract.
        if let Some(track) = unsafe { ptr_to_owned_track_mut(track) } {
            if cd.is_null() {
                track.chapterdata = None;
            } else {
                // SAFETY: `cd` is an owned pointer from `chapterdata_into_ptr`.
                let owned = unsafe { Box::from_raw(cd.cast::<crate::chapterdata::ChapterData>()) };
                track.chapterdata = Some(*owned);
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Playlist track count FFI
// ---------------------------------------------------------------------------

/// Return the number of tracks in `playlist`.  Returns 0 on NULL input.
///
/// Mirrors `itdb_playlist_tracks_number()` in `itdb_playlist.c`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_tracks_number(playlist: *const RpodlibPlaylist) -> u32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.tracks_number() as u32)
    })
}

// ---------------------------------------------------------------------------
// Track removal FFI — mirrors itdb_track_remove
// ---------------------------------------------------------------------------

/// Remove the track with the given `track_id` from the database and drop it.
///
/// Mirrors `itdb_track_remove()` in `itdb_track.c`: removes from the tracks
/// list and frees the track.  Does **not** remove the track from playlists —
/// callers are responsible for playlist cleanup.  Returns 1 on success, 0 on
/// NULL input or missing track.
///
/// # Safety
/// `db` must be null or a valid `RpodlibItunesDb` handle not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_remove_track(
    db: *mut RpodlibItunesDb,
    track_id: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        db.remove_track(track_id)?;
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// Enum → C integer helpers (libgpod ABI values)
// ---------------------------------------------------------------------------

fn spl_field_type_to_c(ft: SplFieldType) -> i32 {
    match ft {
        SplFieldType::String => 1,
        SplFieldType::Int => 2,
        SplFieldType::Boolean => 3,
        SplFieldType::Date => 4,
        SplFieldType::Playlist => 5,
        SplFieldType::Unknown => 6,
        SplFieldType::BinaryAnd => 7,
    }
}

fn spl_action_type_to_c(at: SplActionType) -> i32 {
    match at {
        SplActionType::String => 1,
        SplActionType::Int => 2,
        SplActionType::Date => 3,
        SplActionType::RangeInt => 4,
        SplActionType::RangeDate => 5,
        SplActionType::InTheLast => 6,
        SplActionType::Playlist => 7,
        SplActionType::None => 8,
        SplActionType::Invalid => 9,
        SplActionType::Unknown => 10,
        SplActionType::BinaryAnd => 11,
    }
}

// ---------------------------------------------------------------------------
// Smart playlist evaluation FFI — mirrors itdb_spl_update()
// ---------------------------------------------------------------------------

/// Evaluate the smart playlist with `playlist_id` against all tracks in `db`,
/// returning a new owned `RpodlibTrackList` containing the matching tracks in
/// the order determined by the playlist's limit-sort preference.
///
/// Returns NULL when `db` or `playlist_id` is NULL, the playlist is not found,
/// or the playlist is not a smart playlist.  Free the returned list with
/// [`rpodlib_track_list_free`]; track pointers inside it are borrowed from `db`.
///
/// Mirrors `itdb_spl_update()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a valid `RpodlibItunesDb` handle not yet freed.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_spl_update(
    db: *const RpodlibItunesDb,
    playlist_id: u64,
) -> *mut RpodlibTrackList {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: per caller contract.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        let pl = db.playlist_by_id(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let matched: Vec<*const Track> = db
            .spl_update(pl)
            .into_iter()
            .map(|t| t as *const Track)
            .collect();
        Some(track_list_into_ptr(matched))
    })
}

/// Re-evaluate all smart playlists in `db`, updating each playlist's track
/// membership in-place.  Returns the number of smart playlists updated, or
/// `0` when `db` is NULL.
///
/// Mirrors `itdb_spl_update_all()` in `itdb_playlist.c`, which mutates every
/// smart playlist's `members` list.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`, not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_spl_update_all(db: *mut RpodlibItunesDb) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) };
        match db_ref {
            Some(d) => d.spl_update_all_inplace(),
            None => 0,
        }
    })
}

/// Re-evaluate all smart playlists that have the `live_update` flag set,
/// updating each matching playlist's track membership in-place.  Returns the
/// number of playlists updated, or `0` when `db` is NULL.
///
/// Mirrors `itdb_spl_update_live()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`, not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_spl_update_live(db: *mut RpodlibItunesDb) -> usize {
    catching(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) };
        match db_ref {
            Some(d) => d.spl_update_live_inplace(),
            None => 0,
        }
    })
}

// ---------------------------------------------------------------------------
// Playlist randomize FFI — mirrors itdb_playlist_randomize()
// ---------------------------------------------------------------------------

/// Shuffle the playlist's track-id list in-place using Fisher-Yates.
///
/// Returns 1 on success, 0 on NULL input or missing playlist.
///
/// Mirrors `itdb_playlist_randomize()` in `itdb_playlist.c`.
///
/// # Safety
/// `db` must be null or a valid `RpodlibItunesDb` handle not yet freed.
#[no_mangle]
pub extern "C" fn rpodlib_itunesdb_playlist_randomize(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db.playlist_by_id_mut(playlist_id)?;
        pl.shuffle();
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// ChapterData duplicate FFI — mirrors itdb_chapterdata_duplicate()
// ---------------------------------------------------------------------------

/// Deep-copy a `RpodlibChapterData`.
///
/// Returns a new owned pointer that the caller must free with
/// [`rpodlib_chapterdata_free`].  Returns NULL on NULL input.
///
/// Mirrors `itdb_chapterdata_duplicate()` in `itdb_chapterdata.c`.
///
/// # Safety
/// `cd` must be null, an owned pointer from [`rpodlib_chapterdata_new`], or a
/// borrowed pointer from [`rpodlib_track_chapterdata`].
#[no_mangle]
pub unsafe extern "C" fn rpodlib_chapterdata_duplicate(
    cd: *const RpodlibChapterData,
) -> *mut RpodlibChapterData {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: per caller contract.
        let cd = unsafe { ptr_to_chapterdata(cd) }?;
        Some(chapterdata_into_ptr(cd.clone()))
    })
}

// ---------------------------------------------------------------------------
// Smart playlist predicate and preference accessors
// ---------------------------------------------------------------------------

/// Return 1 if the playlist is a smart playlist, 0 if not.  Returns 0 on NULL.
///
/// Mirrors the `is_spl` field on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_is_spl(playlist: *const RpodlibPlaylist) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.is_spl as i32)
    })
}

/// Return 1 if the smart playlist has `live_update` set, 0 if not or if the
/// playlist has no SPL preferences.  Returns 0 on NULL.
///
/// Mirrors `spl_pref->live_update` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_live_update(playlist: *const RpodlibPlaylist) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.spl_pref.as_ref().map_or(0, |p| p.live_update as i32))
    })
}

/// Return 1 if the smart playlist has `check_rules` set, 0 otherwise.
/// Returns 0 on NULL or absent SPL prefs.
///
/// Mirrors `spl_pref->check_rules` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_check_rules(playlist: *const RpodlibPlaylist) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.spl_pref.as_ref().map_or(0, |p| p.check_rules as i32))
    })
}

/// Return 1 if the smart playlist has `check_limits` set, 0 otherwise.
/// Returns 0 on NULL or absent SPL prefs.
///
/// Mirrors `spl_pref->check_limits` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_check_limits(
    playlist: *const RpodlibPlaylist,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.spl_pref.as_ref().map_or(0, |p| p.check_limits as i32))
    })
}

/// Return the `limit_type` code (`RPODLIB_LIMITTYPE_*`).
/// Returns -1 on NULL or absent SPL prefs.
///
/// Mirrors `spl_pref->limit_type` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_limit_type(playlist: *const RpodlibPlaylist) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(
            pl.spl_pref
                .as_ref()
                .map_or(-1, |p| p.limit_type.as_u8() as i32),
        )
    })
}

/// Return the `limit_sort` raw value (`RPODLIB_LIMITSORT_*`).
/// "Opposite" variants carry the high bit (0x80000000) matching libgpod's
/// `limitsort_opposite` encoding.
/// Returns -1 on NULL or absent SPL prefs.
///
/// Mirrors `spl_pref->limitsort` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_limit_sort(playlist: *const RpodlibPlaylist) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(
            pl.spl_pref
                .as_ref()
                .map_or(-1, |p| p.limit_sort.as_u32() as i32),
        )
    })
}

/// Return the `limit_value` (track/minute/MB count) for the playlist's limit.
/// Returns 0 on NULL or absent SPL prefs.
///
/// Mirrors `spl_pref->limitvalue` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_limit_value(playlist: *const RpodlibPlaylist) -> u32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.spl_pref.as_ref().map_or(0, |p| p.limit_value))
    })
}

/// Return 1 if `match_checked_only` is set, 0 otherwise.
/// Returns 0 on NULL or absent SPL prefs.
///
/// Mirrors `spl_pref->matchcheckedonly` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_match_checked_only(
    playlist: *const RpodlibPlaylist,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(
            pl.spl_pref
                .as_ref()
                .map_or(0, |p| p.match_checked_only as i32),
        )
    })
}

/// Return the match operator: 0 = AND (`RPODLIB_SPLMATCH_AND`), 1 = OR
/// (`RPODLIB_SPLMATCH_OR`).  Returns -1 on NULL or absent SPL rules.
///
/// Mirrors `spl_rules->match_operator` on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_match_operator(
    playlist: *const RpodlibPlaylist,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(
            pl.spl_rules
                .as_ref()
                .map_or(-1, |r| r.match_operator.as_u32() as i32),
        )
    })
}

// ---------------------------------------------------------------------------
// Smart playlist rule accessors
// ---------------------------------------------------------------------------

/// Return the number of rules in the smart playlist.  Returns 0 on NULL or
/// absent SPL rules.
///
/// Mirrors `spl_rules->rules` (length) on `Itdb_Playlist`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_count(playlist: *const RpodlibPlaylist) -> u32 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        Some(pl.spl_rules.as_ref().map_or(0, |r| r.rules.len() as u32))
    })
}

/// Return the raw field code (`ITDB_SPLFIELD_*`) for rule at `idx`.
/// Returns -1 on NULL, absent rules, or out-of-bounds `idx`.
///
/// Mirrors `Itdb_SPLRule::field`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_field(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        Some(rule.field.0 as i32)
    })
}

/// Return the raw action code (`ITDB_SPLACTION_*`) for rule at `idx`.
/// Returns -1 on NULL, absent rules, or out-of-bounds `idx`.
///
/// Mirrors `Itdb_SPLRule::action`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_action(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        Some(rule.action.0 as i32)
    })
}

/// Return the `ItdbSPLFieldType` value (`RPODLIB_SPLFT_*`) for rule `idx`.
/// Returns -1 on NULL, absent rules, or out-of-bounds `idx`.
///
/// Mirrors `itdb_splr_get_field_type()` in `itdb_playlist.c`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_field_type(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        Some(spl_field_type_to_c(rule.field.field_type()))
    })
}

/// Return the `ItdbSPLActionType` value (`RPODLIB_SPLAT_*`) for rule `idx`.
/// Returns -1 on NULL, absent rules, or out-of-bounds `idx`.
///
/// Mirrors `itdb_splr_get_action_type()` in `itdb_playlist.c`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_action_type(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        Some(spl_action_type_to_c(rule.action_type()))
    })
}

/// Return the `fromvalue` for a Numeric rule at `idx`.  Returns 0 on NULL,
/// absent rules, out-of-bounds `idx`, or String-type rules.
///
/// Mirrors `Itdb_SPLRule::fromvalue`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_fromvalue(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> u64 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::Numeric { fromvalue, .. } => Some(*fromvalue),
            SplRuleValue::String(_) => None,
        }
    })
}

/// Return the `tovalue` for a Numeric rule at `idx`.  Returns 0 on NULL,
/// absent rules, out-of-bounds `idx`, or String-type rules.
///
/// Mirrors `Itdb_SPLRule::tovalue`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_tovalue(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> u64 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::Numeric { tovalue, .. } => Some(*tovalue),
            SplRuleValue::String(_) => None,
        }
    })
}

/// Return the `fromdate` (Unix timestamp) for a Numeric rule at `idx`.
/// Returns 0 on NULL, absent rules, out-of-bounds `idx`, or String-type rules.
///
/// Mirrors `Itdb_SPLRule::fromdate`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_fromdate(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> i64 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::Numeric { fromdate, .. } => Some(*fromdate),
            SplRuleValue::String(_) => None,
        }
    })
}

/// Return the `todate` (Unix timestamp) for a Numeric rule at `idx`.
/// Returns 0 on NULL, absent rules, out-of-bounds `idx`, or String-type rules.
///
/// Mirrors `Itdb_SPLRule::todate`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_todate(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> i64 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::Numeric { todate, .. } => Some(*todate),
            SplRuleValue::String(_) => None,
        }
    })
}

/// Return the `fromunits` for a Numeric rule at `idx`.  Returns 0 on NULL,
/// absent rules, out-of-bounds `idx`, or String-type rules.
///
/// Mirrors `Itdb_SPLRule::fromunits`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_fromunits(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> u64 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::Numeric { fromunits, .. } => Some(*fromunits),
            SplRuleValue::String(_) => None,
        }
    })
}

/// Return the `tounits` for a Numeric rule at `idx`.  Returns 0 on NULL,
/// absent rules, out-of-bounds `idx`, or String-type rules.
///
/// Mirrors `Itdb_SPLRule::tounits`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_tounits(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> u64 {
    catching_opt(0, || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::Numeric { tounits, .. } => Some(*tounits),
            SplRuleValue::String(_) => None,
        }
    })
}

/// Return the string value for a String-type rule at `idx` as a newly-allocated
/// C string.  Caller must free with [`rpodlib_string_free`].  Returns NULL on
/// NULL input, absent rules, out-of-bounds `idx`, or Numeric-type rules.
///
/// Mirrors `Itdb_SPLRule::string`.
///
/// # Safety
/// `playlist` must be null or a valid borrowed `RpodlibPlaylist` pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_playlist_spl_rule_string(
    playlist: *const RpodlibPlaylist,
    idx: u32,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: per caller contract.
        let pl = unsafe { ptr_to_playlist(playlist) }?;
        let rule = pl.spl_rules.as_ref()?.rules.get(idx as usize)?;
        match &rule.value {
            SplRuleValue::String(s) => CString::new(s.as_str()).ok().map(CString::into_raw),
            SplRuleValue::Numeric { .. } => None,
        }
    })
}

// ---------------------------------------------------------------------------
// SPL rule field setters (slice 42) — build rules from C without round-tripping
// ---------------------------------------------------------------------------

/// Set the field code of rule `rule_idx` in playlist `playlist_id`.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::field`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_field(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    field: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        rule.field = SplField(field);
        Some(1i32)
    })
}

/// Set the action code of rule `rule_idx`.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::action`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_action(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    action: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        rule.action = SplAction(action);
        Some(1i32)
    })
}

/// Set the string value of rule `rule_idx`, switching to String-type if needed.
/// Pass NULL to set an empty string.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::string`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
/// `value` must be null or a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_string(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: *const c_char,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        // SAFETY: `value` is null or valid NUL-terminated UTF-8.
        let s = unsafe { cstr_to_str(value) }.unwrap_or("").to_owned();
        rule.value = SplRuleValue::String(s);
        Some(1i32)
    })
}

/// Set `fromvalue` for rule `rule_idx`, switching to Numeric-type if needed.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::fromvalue`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_fromvalue(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        match &mut rule.value {
            SplRuleValue::Numeric { fromvalue, .. } => *fromvalue = value,
            v @ SplRuleValue::String(_) => {
                *v = SplRuleValue::Numeric {
                    fromvalue: value,
                    fromdate: 0,
                    fromunits: 0,
                    tovalue: 0,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                };
            }
        }
        Some(1i32)
    })
}

/// Set `tovalue` for rule `rule_idx`, switching to Numeric-type if needed.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::tovalue`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_tovalue(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        match &mut rule.value {
            SplRuleValue::Numeric { tovalue, .. } => *tovalue = value,
            v @ SplRuleValue::String(_) => {
                *v = SplRuleValue::Numeric {
                    fromvalue: 0,
                    fromdate: 0,
                    fromunits: 0,
                    tovalue: value,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                };
            }
        }
        Some(1i32)
    })
}

/// Set `fromdate` for rule `rule_idx`, switching to Numeric-type if needed.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::fromdate`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_fromdate(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: i64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        match &mut rule.value {
            SplRuleValue::Numeric { fromdate, .. } => *fromdate = value,
            v @ SplRuleValue::String(_) => {
                *v = SplRuleValue::Numeric {
                    fromvalue: 0,
                    fromdate: value,
                    fromunits: 0,
                    tovalue: 0,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                };
            }
        }
        Some(1i32)
    })
}

/// Set `todate` for rule `rule_idx`, switching to Numeric-type if needed.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::todate`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_todate(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: i64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        match &mut rule.value {
            SplRuleValue::Numeric { todate, .. } => *todate = value,
            v @ SplRuleValue::String(_) => {
                *v = SplRuleValue::Numeric {
                    fromvalue: 0,
                    fromdate: 0,
                    fromunits: 0,
                    tovalue: 0,
                    todate: value,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                };
            }
        }
        Some(1i32)
    })
}

/// Set `fromunits` for rule `rule_idx`, switching to Numeric-type if needed.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::fromunits`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_fromunits(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        match &mut rule.value {
            SplRuleValue::Numeric { fromunits, .. } => *fromunits = value,
            v @ SplRuleValue::String(_) => {
                *v = SplRuleValue::Numeric {
                    fromvalue: 0,
                    fromdate: 0,
                    fromunits: value,
                    tovalue: 0,
                    todate: 0,
                    tounits: 0,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                };
            }
        }
        Some(1i32)
    })
}

/// Set `tounits` for rule `rule_idx`, switching to Numeric-type if needed.
/// Returns 1 on success, 0 on NULL/missing/non-SPL or out-of-range rule.
/// Mirrors writing `Itdb_SPLRule::tounits`.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_playlist_spl_rule_set_tounits(
    db: *mut RpodlibItunesDb,
    playlist_id: u64,
    rule_idx: u32,
    value: u64,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: `db` is null or from itunesdb_into_ptr, not yet freed.
        let db_ref = unsafe { ptr_to_itunesdb_mut(db) }?;
        let pl = db_ref.playlist_by_id_mut(playlist_id)?;
        if !pl.is_spl {
            return None;
        }
        let rule = pl.spl_rules.as_mut()?.rules.get_mut(rule_idx as usize)?;
        match &mut rule.value {
            SplRuleValue::Numeric { tounits, .. } => *tounits = value,
            v @ SplRuleValue::String(_) => {
                *v = SplRuleValue::Numeric {
                    fromvalue: 0,
                    fromdate: 0,
                    fromunits: 0,
                    tovalue: 0,
                    todate: 0,
                    tounits: value,
                    unk052: 0,
                    unk056: 0,
                    unk060: 0,
                    unk064: 0,
                    unk068: 0,
                };
            }
        }
        Some(1i32)
    })
}

#[cfg(test)]
mod tests_spl_ffi {
    use super::*;
    use crate::itunesdb::{
        LimitSort as LS, LimitType as LT, SplField, SplMatch, SplPref, SplRule, SplRules,
    };

    fn make_playlist(id: u64, name: &str, is_master: bool, track_ids: Vec<u32>) -> Playlist {
        Playlist {
            id,
            name: name.into(),
            is_master,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids,
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        }
    }

    fn make_spl_db() -> *mut RpodlibItunesDb {
        let db = ItunesDb {
            tracks: vec![
                crate::itunesdb::Track {
                    id: 1,
                    title: Some("Alpha".into()),
                    artist: Some("Artist A".into()),
                    checked: true,
                    transferred: true,
                    ..Default::default()
                },
                crate::itunesdb::Track {
                    id: 2,
                    title: Some("Beta".into()),
                    artist: Some("Artist B".into()),
                    checked: true,
                    transferred: true,
                    ..Default::default()
                },
                crate::itunesdb::Track {
                    id: 3,
                    title: Some("Gamma".into()),
                    artist: Some("Other".into()),
                    checked: false,
                    transferred: true,
                    ..Default::default()
                },
            ],
            playlists: vec![
                // Normal master playlist
                make_playlist(10, "Normal", true, vec![1, 2, 3]),
                // SPL: Artist contains "Artist"
                Playlist {
                    id: 20,
                    name: "Smart".into(),
                    is_master: false,
                    is_podcast: false,
                    sort_order: 0,
                    timestamp: 0,
                    track_ids: vec![],
                    is_spl: true,
                    spl_pref: Some(SplPref {
                        live_update: true,
                        check_rules: true,
                        check_limits: false,
                        limit_type: LT::Songs,
                        limit_sort: LS::SongName,
                        limit_value: 10,
                        match_checked_only: false,
                    }),
                    spl_rules: Some(SplRules {
                        unk004: 0,
                        match_operator: SplMatch::And,
                        rules: vec![SplRule {
                            field: SplField(0x04),         // ITDB_SPLFIELD_ARTIST
                            action: SplAction(0x01000002), // ACTION_CONTAINS
                            value: SplRuleValue::String("Artist".into()),
                        }],
                    }),
                    mhsd5_type: None,
                },
            ],
            ..Default::default()
        };
        itunesdb_into_ptr(db)
    }

    #[test]
    fn spl_update_returns_matching_tracks() {
        let db = make_spl_db();
        let list = rpodlib_itunesdb_spl_update(db, 20);
        assert!(!list.is_null());
        assert_eq!(rpodlib_track_list_count(list), 2);
        unsafe { rpodlib_track_list_free(list) };
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_update_null_and_non_spl_return_null() {
        let db = make_spl_db();
        // non-SPL playlist
        assert!(rpodlib_itunesdb_spl_update(db, 10).is_null());
        // unknown playlist
        assert!(rpodlib_itunesdb_spl_update(db, 99).is_null());
        // null db
        assert!(rpodlib_itunesdb_spl_update(std::ptr::null(), 20).is_null());
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_update_all_populates_track_ids() {
        let db = make_spl_db();
        // SPL playlist starts with empty track_ids.
        {
            let db_ref = unsafe { ptr_to_itunesdb(db) }.unwrap();
            assert_eq!(db_ref.playlist_by_id(20).unwrap().track_ids.len(), 0);
        }
        let updated = unsafe { rpodlib_itunesdb_spl_update_all(db) };
        assert_eq!(updated, 1); // one smart playlist
                                // After update the SPL should contain the two matching tracks (ids 1 and 2).
        {
            let db_ref = unsafe { ptr_to_itunesdb(db) }.unwrap();
            let ids = &db_ref.playlist_by_id(20).unwrap().track_ids;
            assert_eq!(ids.len(), 2);
            assert!(ids.contains(&1));
            assert!(ids.contains(&2));
        }
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_update_all_null_returns_zero() {
        assert_eq!(
            unsafe { rpodlib_itunesdb_spl_update_all(std::ptr::null_mut()) },
            0
        );
    }

    #[test]
    fn spl_update_live_populates_track_ids_for_live_playlists() {
        let db = make_spl_db();
        // The SPL in make_spl_db has live_update = true.
        let updated = unsafe { rpodlib_itunesdb_spl_update_live(db) };
        assert_eq!(updated, 1);
        {
            let db_ref = unsafe { ptr_to_itunesdb(db) }.unwrap();
            let ids = &db_ref.playlist_by_id(20).unwrap().track_ids;
            assert_eq!(ids.len(), 2);
        }
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_update_live_null_returns_zero() {
        assert_eq!(
            unsafe { rpodlib_itunesdb_spl_update_live(std::ptr::null_mut()) },
            0
        );
    }

    #[test]
    fn playlist_randomize_reorders_track_ids() {
        let db = make_spl_db();
        let before: Vec<u32> = {
            let db_ref = unsafe { ptr_to_itunesdb(db) }.unwrap();
            db_ref.playlist_by_id(10).unwrap().track_ids.clone()
        };
        // The Fisher-Yates LCG may happen to leave a short list in the same
        // order; with 3 elements the probability is 1/6, so we just verify the
        // API returns success and the IDs are still the same set.
        assert_eq!(rpodlib_itunesdb_playlist_randomize(db, 10), 1);
        let after: Vec<u32> = {
            let db_ref = unsafe { ptr_to_itunesdb(db) }.unwrap();
            db_ref.playlist_by_id(10).unwrap().track_ids.clone()
        };
        let mut before_sorted = before.clone();
        let mut after_sorted = after.clone();
        before_sorted.sort_unstable();
        after_sorted.sort_unstable();
        assert_eq!(before_sorted, after_sorted);
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_randomize_null_and_missing_return_zero() {
        let db = make_spl_db();
        assert_eq!(
            rpodlib_itunesdb_playlist_randomize(std::ptr::null_mut(), 10),
            0
        );
        assert_eq!(rpodlib_itunesdb_playlist_randomize(db, 999), 0);
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn chapterdata_duplicate_deep_copies() {
        let cd = rpodlib_chapterdata_new();
        let title = std::ffi::CString::new("Intro").unwrap();
        unsafe { rpodlib_chapterdata_add_chapter(cd, 100, title.as_ptr()) };
        let dup = unsafe { rpodlib_chapterdata_duplicate(cd) };
        assert!(!dup.is_null());
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(dup) }, 1);
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_startpos(dup, 0) }, 100);
        // Modify original; duplicate must remain independent.
        let title2 = std::ffi::CString::new("Ch2").unwrap();
        unsafe { rpodlib_chapterdata_add_chapter(cd, 200, title2.as_ptr()) };
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd) }, 2);
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(dup) }, 1);
        unsafe { rpodlib_chapterdata_free(cd) };
        unsafe { rpodlib_chapterdata_free(dup) };
    }

    #[test]
    fn chapterdata_duplicate_null_returns_null() {
        assert!(unsafe { rpodlib_chapterdata_duplicate(std::ptr::null()) }.is_null());
    }

    #[test]
    fn spl_pref_accessors() {
        let db = make_spl_db();
        let pl = rpodlib_itunesdb_playlist_by_id(db, 20);
        assert!(!pl.is_null());
        assert_eq!(unsafe { rpodlib_playlist_is_spl(pl) }, 1);
        assert_eq!(unsafe { rpodlib_playlist_spl_live_update(pl) }, 1);
        assert_eq!(unsafe { rpodlib_playlist_spl_check_rules(pl) }, 1);
        assert_eq!(unsafe { rpodlib_playlist_spl_check_limits(pl) }, 0);
        // LimitType::Songs = 0x03
        assert_eq!(unsafe { rpodlib_playlist_spl_limit_type(pl) }, 3);
        // LimitSort::SongName = 0x03
        assert_eq!(unsafe { rpodlib_playlist_spl_limit_sort(pl) }, 3);
        assert_eq!(unsafe { rpodlib_playlist_spl_limit_value(pl) }, 10);
        assert_eq!(unsafe { rpodlib_playlist_spl_match_checked_only(pl) }, 0);
        // And = 0
        assert_eq!(unsafe { rpodlib_playlist_spl_match_operator(pl) }, 0);
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_pref_accessors_on_non_spl_playlist() {
        let db = make_spl_db();
        let pl = rpodlib_itunesdb_playlist_by_id(db, 10);
        assert_eq!(unsafe { rpodlib_playlist_is_spl(pl) }, 0);
        assert_eq!(unsafe { rpodlib_playlist_spl_live_update(pl) }, 0);
        assert_eq!(unsafe { rpodlib_playlist_spl_limit_type(pl) }, -1);
        assert_eq!(unsafe { rpodlib_playlist_spl_limit_sort(pl) }, -1);
        assert_eq!(unsafe { rpodlib_playlist_spl_match_operator(pl) }, -1);
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_rule_accessors() {
        let db = make_spl_db();
        let pl = rpodlib_itunesdb_playlist_by_id(db, 20);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_count(pl) }, 1);
        // field = ITDB_SPLFIELD_ARTIST = 0x04
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_field(pl, 0) }, 0x04);
        // action = ACTION_CONTAINS = 0x01000002
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_action(pl, 0) },
            0x01000002u32 as i32
        );
        // field_type = ITDB_SPLFT_STRING = 1
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_field_type(pl, 0) }, 1);
        // action_type = ITDB_SPLAT_STRING = 1
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_action_type(pl, 0) }, 1);
        // string value
        let s = unsafe { rpodlib_playlist_spl_rule_string(pl, 0) };
        assert!(!s.is_null());
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(s).to_str().unwrap() },
            "Artist"
        );
        unsafe { rpodlib_string_free(s) };
        // numeric fields should return 0 for a String rule
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_fromvalue(pl, 0) }, 0);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_tovalue(pl, 0) }, 0);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_fromdate(pl, 0) }, 0);
        // out-of-bounds
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_field(pl, 99) }, -1);
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_string(pl, 99) },
            std::ptr::null_mut()
        );
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_rule_accessors_null_returns_sentinel() {
        let pl: *const RpodlibPlaylist = std::ptr::null();
        assert_eq!(unsafe { rpodlib_playlist_is_spl(pl) }, 0);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_count(pl) }, 0);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_field(pl, 0) }, -1);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_action(pl, 0) }, -1);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_field_type(pl, 0) }, -1);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_action_type(pl, 0) }, -1);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_fromvalue(pl, 0) }, 0);
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_string(pl, 0) },
            std::ptr::null_mut()
        );
    }
}

#[cfg(test)]
mod tests_time_mountpoint {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rpodlib-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn master_playlist() -> Playlist {
        Playlist {
            id: 1,
            name: "iPod".into(),
            is_master: true,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids: vec![],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        }
    }

    #[test]
    fn time_get_mac_time_nonzero() {
        let t = rpodlib_time_get_mac_time();
        assert!(t > 0, "expected positive Unix timestamp, got {t}");
    }

    #[test]
    fn time_mac_to_host_identity() {
        assert_eq!(rpodlib_time_mac_to_host(12345), 12345);
        assert_eq!(rpodlib_time_mac_to_host(-1), -1);
        assert_eq!(rpodlib_time_mac_to_host(0), 0);
    }

    #[test]
    fn time_host_to_mac_identity() {
        assert_eq!(rpodlib_time_host_to_mac(99999), 99999);
        assert_eq!(rpodlib_time_host_to_mac(-999), -999);
    }

    #[test]
    fn set_get_mountpoint_roundtrip() {
        let db = rpodlib_itunesdb_new();
        let mp = std::ffi::CString::new("/mnt/ipod").unwrap();
        // SAFETY: db is non-null, mp is a valid C string.
        unsafe { rpodlib_itunesdb_set_mountpoint(db, mp.as_ptr()) };
        let got = unsafe { rpodlib_itunesdb_get_mountpoint(db as *const _) };
        assert!(!got.is_null());
        let got_str = unsafe { std::ffi::CStr::from_ptr(got).to_str().unwrap() };
        assert_eq!(got_str, "/mnt/ipod");
        unsafe { rpodlib_string_free(got) };
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn set_mountpoint_null_clears() {
        let db = rpodlib_itunesdb_new();
        let mp = std::ffi::CString::new("/mnt/ipod").unwrap();
        unsafe { rpodlib_itunesdb_set_mountpoint(db, mp.as_ptr()) };
        unsafe { rpodlib_itunesdb_set_mountpoint(db, std::ptr::null()) };
        let got = unsafe { rpodlib_itunesdb_get_mountpoint(db as *const _) };
        assert!(got.is_null());
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn musicdirs_number_no_mountpoint_returns_zero() {
        let db = rpodlib_itunesdb_new();
        let n = unsafe { rpodlib_itunesdb_musicdirs_number(db) };
        assert_eq!(n, 0);
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn duplicate_produces_independent_clone() {
        let orig = rpodlib_itunesdb_new();
        let dup = unsafe { rpodlib_itunesdb_duplicate(orig as *const _) };
        assert!(!dup.is_null());
        // Mutate the duplicate's mountpoint; original must be unaffected.
        let mp = std::ffi::CString::new("/dup").unwrap();
        unsafe { rpodlib_itunesdb_set_mountpoint(dup, mp.as_ptr()) };
        let orig_mp = unsafe { rpodlib_itunesdb_get_mountpoint(orig as *const _) };
        assert!(
            orig_mp.is_null(),
            "original mountpoint should still be None"
        );
        unsafe { rpodlib_itunesdb_free(orig) };
        unsafe { rpodlib_itunesdb_free(dup) };
    }

    #[test]
    fn duplicate_null_returns_null() {
        let p = unsafe { rpodlib_itunesdb_duplicate(std::ptr::null()) };
        assert!(p.is_null());
    }

    #[test]
    fn parse_from_mountpoint_ffi_sets_mountpoint() {
        let root = temp_root("ffi-parse-mountpoint");
        let itunes_dir = root.join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();

        let mut db = ItunesDb::new();
        db.add_playlist(master_playlist(), None);
        db.write_file(&itunes_dir.join("iTunesDB")).unwrap();

        let mp = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let parsed = unsafe { rpodlib_itunesdb_parse_from_mountpoint(mp.as_ptr()) };
        assert!(!parsed.is_null());
        assert_eq!(rpodlib_itunesdb_playlist_count(parsed), 1);
        let got = unsafe { rpodlib_itunesdb_get_mountpoint(parsed) };
        assert!(!got.is_null());
        assert_eq!(
            unsafe { std::ffi::CStr::from_ptr(got).to_str().unwrap() },
            root.to_str().unwrap()
        );
        unsafe { rpodlib_string_free(got) };
        unsafe { rpodlib_itunesdb_free(parsed) };

        assert!(unsafe { rpodlib_itunesdb_parse_from_mountpoint(std::ptr::null()) }.is_null());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn write_to_mountpoint_ffi_writes_db_and_renames_playcounts() {
        let root = temp_root("ffi-write-mountpoint");
        let itunes_dir = root.join("iPod_Control").join("iTunes");
        std::fs::create_dir_all(&itunes_dir).unwrap();
        let play_counts = itunes_dir.join("Play Counts");
        std::fs::write(&play_counts, b"pending").unwrap();

        let mut db = ItunesDb::new();
        db.mountpoint = Some(root.clone());
        db.add_playlist(master_playlist(), None);
        let handle = itunesdb_into_ptr(db);

        assert_eq!(unsafe { rpodlib_itunesdb_write_to_mountpoint(handle) }, 1);
        assert!(itunes_dir.join("iTunesDB").exists());
        assert!(!play_counts.exists());
        assert!(itunes_dir.join("Play Counts.bak").exists());
        assert_eq!(
            ItunesDb::parse_file(&itunes_dir.join("iTunesDB"))
                .unwrap()
                .playlists
                .len(),
            1
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_write_to_mountpoint(std::ptr::null()) },
            0
        );

        unsafe { rpodlib_itunesdb_free(handle) };
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cp_track_to_ipod_ffi_copies_and_finalizes() {
        let root = temp_root("ffi-cp-track");
        let music_f00 = root.join("iPod_Control").join("Music").join("F00");
        std::fs::create_dir_all(&music_f00).unwrap();
        let source = root.join("song.MP3");
        std::fs::write(&source, b"audio bytes").unwrap();

        let db = itunesdb_into_ptr(ItunesDb {
            mountpoint: Some(root.clone()),
            tracks: vec![Track {
                id: 7,
                title: Some("Track".into()),
                transferred: false,
                ..Default::default()
            }],
            ..Default::default()
        });
        let source_c = std::ffi::CString::new(source.to_str().unwrap()).unwrap();

        assert_eq!(
            unsafe { rpodlib_itunesdb_cp_track_to_ipod(db, 7, source_c.as_ptr()) },
            1
        );
        {
            let db_ref = unsafe { ptr_to_itunesdb(db) }.unwrap();
            let track = db_ref.track_by_id(7).unwrap();
            assert!(track.transferred);
            assert_eq!(track.size, 11);
            assert_eq!(track.filetype_marker, 0x4d50_3320); // "MP3 "
            assert!(track.ipod_path.as_deref().unwrap().ends_with(".mp3"));
        }
        assert_eq!(
            unsafe { rpodlib_itunesdb_cp_track_to_ipod(db, 99, source_c.as_ptr()) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_cp_track_to_ipod(db, 7, std::ptr::null()) },
            0
        );
        assert_eq!(
            unsafe {
                rpodlib_itunesdb_cp_track_to_ipod(std::ptr::null_mut(), 7, source_c.as_ptr())
            },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn null_db_guards() {
        assert_eq!(
            unsafe { rpodlib_itunesdb_musicdirs_number(std::ptr::null_mut()) },
            0
        );
        assert!(unsafe { rpodlib_itunesdb_get_mountpoint(std::ptr::null()) }.is_null());
    }

    // ---- Owned track lifecycle and field setters (itdb_track_new / itdb_track_add) ----

    #[test]
    fn track_new_and_free_roundtrip() {
        let t = rpodlib_track_new();
        assert!(!t.is_null());
        // SAFETY: `t` was just created by rpodlib_track_new.
        unsafe { rpodlib_track_free(t) };
    }

    #[test]
    fn track_new_null_safety() {
        // rpodlib_track_free(NULL) is a no-op.
        unsafe { rpodlib_track_free(std::ptr::null_mut()) };
    }

    #[test]
    fn owned_track_setters_and_add_track() {
        let db = rpodlib_itunesdb_new();
        let t = rpodlib_track_new();
        assert!(!t.is_null());

        let title = std::ffi::CString::new("Test Song").unwrap();
        let artist = std::ffi::CString::new("Test Artist").unwrap();
        let album = std::ffi::CString::new("Test Album").unwrap();
        let genre = std::ffi::CString::new("Rock").unwrap();
        let filetype = std::ffi::CString::new("MPEG audio file").unwrap();
        let ipod_path =
            std::ffi::CString::new(":iPod_Control:Music:F00:libgpod000001.mp3").unwrap();

        unsafe {
            rpodlib_owned_track_set_title(t, title.as_ptr());
            rpodlib_owned_track_set_artist(t, artist.as_ptr());
            rpodlib_owned_track_set_album(t, album.as_ptr());
            rpodlib_owned_track_set_genre(t, genre.as_ptr());
            rpodlib_owned_track_set_filetype(t, filetype.as_ptr());
            rpodlib_owned_track_set_ipod_path(t, ipod_path.as_ptr());
            rpodlib_owned_track_set_duration_ms(t, 240_000);
            rpodlib_owned_track_set_track_number(t, 3);
            rpodlib_owned_track_set_year(t, 2024);
            rpodlib_owned_track_set_bitrate(t, 192);
            rpodlib_owned_track_set_sample_rate(t, 44100);
            rpodlib_owned_track_set_rating(t, 80);
            rpodlib_owned_track_set_compilation(t, 0);
            rpodlib_owned_track_set_checked(t, 1);
            rpodlib_owned_track_set_visible(t, 1);
        }

        // Add to DB; returns the assigned id (>0).
        let id = unsafe { rpodlib_itunesdb_add_track(db, t, 0, -1) };
        assert!(id > 0, "add_track should return a positive id");
        assert_eq!(rpodlib_itunesdb_track_count(db), 1);

        // Verify fields via getters on the borrowed track.
        let bt = rpodlib_itunesdb_track_at(db, 0);
        assert!(!bt.is_null());
        assert_eq!(rpodlib_track_duration_ms(bt), 240_000);
        assert_eq!(rpodlib_track_track_number(bt), 3);
        assert_eq!(rpodlib_track_year(bt), 2024);
        assert_eq!(rpodlib_track_bitrate(bt), 192);
        assert_eq!(rpodlib_track_rating(bt), 80);

        let got_title = rpodlib_track_title(bt);
        let title_str = unsafe { std::ffi::CStr::from_ptr(got_title).to_str().unwrap() };
        assert_eq!(title_str, "Test Song");
        unsafe { rpodlib_string_free(got_title) };

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn add_track_null_guards() {
        assert_eq!(
            unsafe {
                rpodlib_itunesdb_add_track(std::ptr::null_mut(), std::ptr::null_mut(), 0, -1)
            },
            0
        );
        let db = rpodlib_itunesdb_new();
        assert_eq!(
            unsafe { rpodlib_itunesdb_add_track(db, std::ptr::null_mut(), 0, -1) },
            0
        );
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_add_track_roundtrip() {
        // Build a DB inline with one playlist.
        let pl_id: u64 = 42;
        let db_inner = ItunesDb {
            tracks: vec![],
            playlists: vec![Playlist {
                id: pl_id,
                name: "My Playlist".into(),
                is_master: false,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            }],
            ..Default::default()
        };
        let db = itunesdb_into_ptr(db_inner);

        // Add a track.
        let t = rpodlib_track_new();
        let tid = unsafe { rpodlib_itunesdb_add_track(db, t, 0, -1) };
        assert!(tid > 0);

        // Add track to the playlist.
        let result = unsafe { rpodlib_itunesdb_playlist_add_track(db, pl_id, tid, -1) };
        assert_eq!(result, 1);

        // Verify playlist has one member.
        let pl_handle = rpodlib_itunesdb_playlist_by_id(db, pl_id);
        assert!(!pl_handle.is_null());
        assert_eq!(rpodlib_playlist_track_count(pl_handle), 1);
        assert_eq!(rpodlib_playlist_track_id_at(pl_handle, 0), tid);

        // Missing playlist ID returns 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_add_track(db, 9999, tid, -1) },
            0
        );
        // Missing track ID returns 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_add_track(db, pl_id, 9999, -1) },
            0
        );
        // NULL db returns 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_add_track(std::ptr::null_mut(), pl_id, tid, -1) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }
}

#[cfg(test)]
mod tests_chapterdata_ffi {
    use super::*;
    use std::ffi::CString;

    fn make_owned_track() -> *mut RpodlibOwnedTrack {
        rpodlib_track_new()
    }

    #[test]
    fn chapterdata_lifecycle() {
        let cd = rpodlib_chapterdata_new();
        assert!(!cd.is_null());
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd) }, 0);
        unsafe { rpodlib_chapterdata_free(cd) };
    }

    #[test]
    fn chapterdata_null_guards() {
        assert_eq!(
            unsafe { rpodlib_chapterdata_chapter_count(std::ptr::null()) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_chapterdata_chapter_startpos(std::ptr::null(), 0) },
            0
        );
        assert!(unsafe { rpodlib_chapterdata_chapter_title(std::ptr::null(), 0) }.is_null());
        unsafe { rpodlib_chapterdata_add_chapter(std::ptr::null_mut(), 1000, std::ptr::null()) };
        unsafe { rpodlib_chapterdata_remove_chapter(std::ptr::null_mut(), 0) };
        unsafe { rpodlib_chapterdata_remove_all(std::ptr::null_mut()) };
        unsafe { rpodlib_owned_track_set_chapterdata(std::ptr::null_mut(), std::ptr::null_mut()) };
        assert!(unsafe { rpodlib_track_chapterdata(std::ptr::null()) }.is_null());
    }

    #[test]
    fn detached_chapter_and_copy_have_independent_lifetimes() {
        unsafe {
            let empty = rpodlib_chapter_new();
            assert!(!empty.is_null());
            assert_eq!(rpodlib_chapter_startpos(empty), 0);
            assert!(rpodlib_chapter_title(empty).is_null());
            rpodlib_chapter_free(empty);

            let cd = rpodlib_chapterdata_new();
            rpodlib_chapterdata_add_chapter(cd, 0, c"Résumé".as_ptr());
            assert!(rpodlib_chapterdata_unlink_chapter(cd, 1).is_null());
            let chapter = rpodlib_chapterdata_unlink_chapter(cd, 0);
            assert_eq!(rpodlib_chapterdata_chapter_count(cd), 0);
            rpodlib_chapterdata_free(cd);
            let copy = rpodlib_chapter_duplicate(chapter);
            rpodlib_chapter_free(chapter);
            assert_eq!(rpodlib_chapter_startpos(copy), 1);
            let title = rpodlib_chapter_title(copy);
            rpodlib_chapter_free(copy);
            assert!(!title.is_null());
            assert_eq!(CStr::from_ptr(title), c"Résumé");
            rpodlib_string_free(title);
            assert!(rpodlib_chapter_duplicate(std::ptr::null()).is_null());
            assert!(rpodlib_chapterdata_unlink_chapter(std::ptr::null_mut(), 0).is_null());
            rpodlib_chapter_free(std::ptr::null_mut());
        }
    }

    #[test]
    fn add_and_read_chapters() {
        let cd = rpodlib_chapterdata_new();
        let t1 = CString::new("Intro").unwrap();
        let t2 = CString::new("Chapter 1").unwrap();

        unsafe { rpodlib_chapterdata_add_chapter(cd, 0, t1.as_ptr()) };
        unsafe { rpodlib_chapterdata_add_chapter(cd, 60_000, t2.as_ptr()) };

        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd) }, 2);
        // startpos=0 is coerced to 1 by ChapterData::add_chapter.
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_startpos(cd, 0) }, 1);
        assert_eq!(
            unsafe { rpodlib_chapterdata_chapter_startpos(cd, 1) },
            60_000
        );

        let p1 = unsafe { rpodlib_chapterdata_chapter_title(cd, 0) };
        assert_eq!(unsafe { CStr::from_ptr(p1) }.to_str().unwrap(), "Intro");
        unsafe { rpodlib_string_free(p1) };

        let p2 = unsafe { rpodlib_chapterdata_chapter_title(cd, 1) };
        assert_eq!(unsafe { CStr::from_ptr(p2) }.to_str().unwrap(), "Chapter 1");
        unsafe { rpodlib_string_free(p2) };

        unsafe { rpodlib_chapterdata_free(cd) };
    }

    #[test]
    fn remove_chapter_and_remove_all() {
        let cd = rpodlib_chapterdata_new();
        let title = CString::new("X").unwrap();
        unsafe { rpodlib_chapterdata_add_chapter(cd, 1000, title.as_ptr()) };
        unsafe { rpodlib_chapterdata_add_chapter(cd, 2000, title.as_ptr()) };
        unsafe { rpodlib_chapterdata_add_chapter(cd, 3000, title.as_ptr()) };
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd) }, 3);

        unsafe { rpodlib_chapterdata_remove_chapter(cd, 1) };
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd) }, 2);
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_startpos(cd, 0) }, 1000);
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_startpos(cd, 1) }, 3000);

        unsafe { rpodlib_chapterdata_remove_all(cd) };
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd) }, 0);
        unsafe { rpodlib_chapterdata_free(cd) };
    }

    #[test]
    fn set_chapterdata_on_owned_track_and_read_back() {
        let track = make_owned_track();
        let cd = rpodlib_chapterdata_new();
        let title = CString::new("Intro").unwrap();
        unsafe { rpodlib_chapterdata_add_chapter(cd, 500, title.as_ptr()) };
        unsafe { rpodlib_owned_track_set_chapterdata(track, cd) };

        let db = rpodlib_itunesdb_new();
        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        assert!(tid > 0);

        let t_handle = rpodlib_itunesdb_track_by_id(db, tid);
        let cd_borrowed = unsafe { rpodlib_track_chapterdata(t_handle) };
        assert!(!cd_borrowed.is_null());
        assert_eq!(unsafe { rpodlib_chapterdata_chapter_count(cd_borrowed) }, 1);
        assert_eq!(
            unsafe { rpodlib_chapterdata_chapter_startpos(cd_borrowed, 0) },
            500
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn set_chapterdata_null_clears() {
        let track = make_owned_track();
        let cd = rpodlib_chapterdata_new();
        let title = CString::new("Ch").unwrap();
        unsafe { rpodlib_chapterdata_add_chapter(cd, 1, title.as_ptr()) };
        unsafe { rpodlib_owned_track_set_chapterdata(track, cd) };
        unsafe { rpodlib_owned_track_set_chapterdata(track, std::ptr::null_mut()) };

        let db = rpodlib_itunesdb_new();
        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        let t_handle = rpodlib_itunesdb_track_by_id(db, tid);
        assert!(unsafe { rpodlib_track_chapterdata(t_handle) }.is_null());
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn track_chapterdata_absent_returns_null() {
        let db = rpodlib_itunesdb_new();
        let track = make_owned_track();
        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        let t_handle = rpodlib_itunesdb_track_by_id(db, tid);
        assert!(unsafe { rpodlib_track_chapterdata(t_handle) }.is_null());
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_tracks_number_ffi() {
        let db_inner = ItunesDb {
            playlists: vec![Playlist {
                id: 1,
                name: "PL".into(),
                is_master: false,
                is_podcast: false,
                sort_order: 0,
                timestamp: 0,
                track_ids: vec![10, 20, 30],
                is_spl: false,
                spl_pref: None,
                spl_rules: None,
                mhsd5_type: None,
            }],
            ..Default::default()
        };
        let db = itunesdb_into_ptr(db_inner);
        let pl = rpodlib_itunesdb_playlist_by_id(db, 1);
        assert_eq!(unsafe { rpodlib_playlist_tracks_number(pl) }, 3);
        assert_eq!(
            unsafe { rpodlib_playlist_tracks_number(std::ptr::null()) },
            0
        );
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn remove_track_ffi() {
        let db = rpodlib_itunesdb_new();
        let track = make_owned_track();
        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        assert!(tid > 0);

        assert_eq!(unsafe { rpodlib_itunesdb_remove_track(db, tid) }, 1);
        assert_eq!(unsafe { rpodlib_itunesdb_remove_track(db, tid) }, 0);
        assert_eq!(
            unsafe { rpodlib_itunesdb_remove_track(std::ptr::null_mut(), tid) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // (slice 42 tests live in tests_playlist_ffi below)
}

#[cfg(test)]
mod tests_playlist_ffi {
    use super::*;
    use std::ffi::{CStr, CString};

    fn cstr(s: &str) -> CString {
        CString::new(s).unwrap()
    }

    fn take_c_string(ptr: *mut c_char) -> String {
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { rpodlib_string_free(ptr) };
        s
    }

    fn make_owned_track() -> *mut RpodlibOwnedTrack {
        rpodlib_track_new()
    }

    // -------------------------------------------------------------------------
    // Owned-playlist lifecycle (slice 42)
    // -------------------------------------------------------------------------

    #[test]
    fn playlist_new_free_without_adding() {
        let title = cstr("My Playlist");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 0) };
        assert!(!pl.is_null());
        unsafe { rpodlib_playlist_free(pl) };
        // NULL is a no-op
        unsafe { rpodlib_playlist_free(std::ptr::null_mut()) };
    }

    #[test]
    fn playlist_new_null_title_returns_null() {
        assert!(unsafe { rpodlib_playlist_new(std::ptr::null(), 0) }.is_null());
    }

    #[test]
    fn playlist_new_add_returns_assigned_id_and_exists() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Playlist A");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 0) };
        let id = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };
        assert!(id != 0, "assigned ID must be non-zero");

        assert_eq!(unsafe { rpodlib_itunesdb_playlist_exists(db, id) }, 1);
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_exists(db, 9999) }, 0);
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_exists(std::ptr::null(), id) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_add_null_guards() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("X");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 0) };
        // NULL db → 0
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_add(std::ptr::null_mut(), pl, -1) },
            0
        );
        // Clean up the playlist we never added
        unsafe { rpodlib_playlist_free(pl) };
        // NULL pl → 0
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_add(db, std::ptr::null_mut(), -1) },
            0
        );
        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_duplicate_deep_clones_and_resets_id() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Original");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 0) };
        let orig_id = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };
        assert!(orig_id != 0);

        let dup = unsafe { rpodlib_playlist_duplicate(db, orig_id) };
        assert!(!dup.is_null());

        // Add the duplicate to DB — it must get a fresh, different ID.
        let dup_id = unsafe { rpodlib_itunesdb_playlist_add(db, dup, -1) };
        assert!(dup_id != 0);
        assert_ne!(dup_id, orig_id);

        // Both playlists now in DB.
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_exists(db, orig_id) }, 1);
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_exists(db, dup_id) }, 1);

        // Unknown ID returns null.
        assert!(unsafe { rpodlib_playlist_duplicate(db, 9999) }.is_null());

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_remove_track_ffi() {
        let db = rpodlib_itunesdb_new();
        let track = make_owned_track();
        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };

        let title = cstr("PL");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 0) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };
        unsafe { rpodlib_itunesdb_playlist_add_track(db, plid, tid, -1) };

        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_remove_track(db, plid, tid) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_remove_track(db, plid, tid) },
            0,
            "second removal should return 0"
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_remove_track(std::ptr::null_mut(), plid, tid) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_unlink_returns_owned_handle() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Temp");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 0) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };

        // Playlist is in DB.
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_exists(db, plid) }, 1);

        // Unlink removes from DB and returns owned handle.
        let owned = unsafe { rpodlib_itunesdb_playlist_unlink(db, plid) };
        assert!(!owned.is_null());
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_exists(db, plid) }, 0);

        // Re-add the unlinked playlist.
        let new_id = unsafe { rpodlib_itunesdb_playlist_add(db, owned, -1) };
        assert!(new_id != 0);

        // Missing ID returns null.
        assert!(unsafe { rpodlib_itunesdb_playlist_unlink(db, 9999) }.is_null());

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // playlist_move, set_mpl, set_podcasts (slice 54)
    // -------------------------------------------------------------------------

    #[test]
    fn playlist_move_changes_position() {
        let db = rpodlib_itunesdb_new();
        let t0 = cstr("A");
        let t1 = cstr("B");
        let p0 = unsafe { rpodlib_playlist_new(t0.as_ptr(), 0) };
        let p1 = unsafe { rpodlib_playlist_new(t1.as_ptr(), 0) };
        let id0 = unsafe { rpodlib_itunesdb_playlist_add(db, p0, -1) };
        let id1 = unsafe { rpodlib_itunesdb_playlist_add(db, p1, -1) };

        // Move p0 to the end (after p1).
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_move(db, id0, -1) }, 1);
        // p1 should now be at index 0, p0 at index 1.
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_count(db) }, 2);
        let at0 = rpodlib_itunesdb_playlist_at(db, 0);
        let at1 = rpodlib_itunesdb_playlist_at(db, 1);
        assert_eq!(unsafe { rpodlib_playlist_id(at0) }, id1);
        assert_eq!(unsafe { rpodlib_playlist_id(at1) }, id0);

        // Missing ID returns 0.
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_move(db, 9999, 0) }, 0);
        // Null db returns 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_move(std::ptr::null_mut(), id0, 0) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn playlist_set_mpl_and_set_podcasts() {
        let db = rpodlib_itunesdb_new();
        let tm = cstr("Master");
        let tp = cstr("Pods");
        let pm = unsafe { rpodlib_playlist_new(tm.as_ptr(), 0) };
        let pp = unsafe { rpodlib_playlist_new(tp.as_ptr(), 0) };
        let mid = unsafe { rpodlib_itunesdb_playlist_add(db, pm, -1) };
        let pid = unsafe { rpodlib_itunesdb_playlist_add(db, pp, -1) };

        assert_eq!(unsafe { rpodlib_itunesdb_playlist_set_mpl(db, mid) }, 1);
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_set_podcasts(db, pid) },
            1
        );

        let mpl = rpodlib_itunesdb_playlist_at(db, 0);
        let pods = rpodlib_itunesdb_playlist_at(db, 1);
        assert_eq!(unsafe { rpodlib_playlist_is_mpl(mpl) }, 1);
        assert_eq!(unsafe { rpodlib_playlist_is_podcasts(pods) }, 1);

        // Missing ID returns 0.
        assert_eq!(unsafe { rpodlib_itunesdb_playlist_set_mpl(db, 9999) }, 0);
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_set_podcasts(db, 9999) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // SPL rule write (slice 42)
    // -------------------------------------------------------------------------

    #[test]
    fn spl_add_and_remove_rule_ffi() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Smart");
        // smart=1 → created with 1 default rule
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 1) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };

        // Add another default rule → returns index 1
        let idx = unsafe { rpodlib_itunesdb_playlist_spl_add_rule(db, plid, -1) };
        assert_eq!(idx, 1);

        // Now 2 rules; count via existing borrowed accessor
        let pl_handle = rpodlib_itunesdb_playlist_by_id(db, plid);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_count(pl_handle) }, 2);

        // Remove rule 0 → 1 rule left
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_remove_rule(db, plid, 0) },
            1
        );
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_count(pl_handle) }, 1);

        // Out-of-range remove → 0
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_remove_rule(db, plid, 99) },
            0
        );

        // Non-smart playlist → -1 from add
        let title2 = cstr("Normal");
        let pl2 = unsafe { rpodlib_playlist_new(title2.as_ptr(), 0) };
        let plid2 = unsafe { rpodlib_itunesdb_playlist_add(db, pl2, -1) };
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_add_rule(db, plid2, -1) },
            -1
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_copy_rules_ffi() {
        let db = rpodlib_itunesdb_new();
        let t1 = cstr("Src");
        let t2 = cstr("Dest");
        let src = unsafe { rpodlib_playlist_new(t1.as_ptr(), 1) };
        let dst = unsafe { rpodlib_playlist_new(t2.as_ptr(), 1) };
        let src_id = unsafe { rpodlib_itunesdb_playlist_add(db, src, -1) };
        let dst_id = unsafe { rpodlib_itunesdb_playlist_add(db, dst, -1) };

        // Add a second rule to source → src now has 2 rules
        unsafe { rpodlib_itunesdb_playlist_spl_add_rule(db, src_id, -1) };

        let dst_handle = rpodlib_itunesdb_playlist_by_id(db, dst_id);
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_count(dst_handle) }, 1);

        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_copy_rules(db, dst_id, src_id) },
            1
        );
        assert_eq!(unsafe { rpodlib_playlist_spl_rule_count(dst_handle) }, 2);

        // Non-smart dest or src → 0
        let nt = cstr("N");
        let normal_pl = unsafe { rpodlib_playlist_new(nt.as_ptr(), 0) };
        let nid = unsafe { rpodlib_itunesdb_playlist_add(db, normal_pl, -1) };
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_copy_rules(db, nid, src_id) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_copy_rules(db, dst_id, nid) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_validate_rule_ffi() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Smart");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 1) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };

        // Default rule (Artist Contains "") → action type String → validate returns 1
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_validate_rule(db, plid, 0) },
            1
        );

        // Out-of-range idx → 0
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_validate_rule(db, plid, 99) },
            0
        );

        // NULL db → 0
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_validate_rule(std::ptr::null_mut(), plid, 0) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // Track duplicate (slice 42)
    // -------------------------------------------------------------------------

    #[test]
    fn track_duplicate_ffi() {
        let db = rpodlib_itunesdb_new();
        let track = make_owned_track();
        // Give the track a title so we can verify it is copied into the duplicate.
        let title_str = cstr("Ode to Joy");
        unsafe { rpodlib_owned_track_set_title(track, title_str.as_ptr()) };
        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };

        let orig_handle = rpodlib_itunesdb_track_by_id(db, tid);
        let orig_title = take_c_string(rpodlib_track_title(orig_handle));
        assert_eq!(orig_title, "Ode to Joy");

        let dup = unsafe { rpodlib_track_duplicate(db, tid) };
        assert!(!dup.is_null());

        // Add the duplicate to the DB; it gets its own ID.
        let dup_id = unsafe { rpodlib_itunesdb_add_track(db, dup, 0, -1) };
        assert!(dup_id != 0);
        let dup_handle = rpodlib_itunesdb_track_by_id(db, dup_id);
        assert!(!dup_handle.is_null());

        let dup_title = take_c_string(rpodlib_track_title(dup_handle));
        assert_eq!(orig_title, dup_title);

        // Unknown track_id → null
        assert!(unsafe { rpodlib_track_duplicate(db, 9999) }.is_null());
        // NULL db → null
        assert!(unsafe { rpodlib_track_duplicate(std::ptr::null(), tid) }.is_null());

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // Track field getter symmetry (slice 42)
    // -------------------------------------------------------------------------

    #[test]
    fn track_field_getters_round_trip() {
        let db = rpodlib_itunesdb_new();
        let track = make_owned_track();

        // Set all fields that now have getters.
        unsafe {
            rpodlib_owned_track_set_track_count(track, 12);
            rpodlib_owned_track_set_disc_number(track, 2);
            rpodlib_owned_track_set_disc_count(track, 3);
            rpodlib_owned_track_set_sample_rate(track, 44100);
            rpodlib_owned_track_set_size(track, 1_234_567);
            rpodlib_owned_track_set_bpm(track, 128);
            rpodlib_owned_track_set_media_type(track, 1);
            rpodlib_owned_track_set_volume(track, -10);
            rpodlib_owned_track_set_time_modified(track, 1_700_000_000);
            rpodlib_owned_track_set_dbid(track, 0xDEAD_BEEF_0000_0001);
            rpodlib_owned_track_set_compilation(track, 1);
            rpodlib_owned_track_set_visible(track, 1);
            rpodlib_owned_track_set_checked(track, 1);
        }
        let filetype_str = cstr("M4A ");
        let comment_str = cstr("great song");
        unsafe {
            rpodlib_owned_track_set_filetype(track, filetype_str.as_ptr());
            rpodlib_owned_track_set_comment(track, comment_str.as_ptr());
        }

        let tid = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        let h = rpodlib_itunesdb_track_by_id(db, tid);
        assert!(!h.is_null());

        assert_eq!(rpodlib_track_track_count(h), 12);
        assert_eq!(rpodlib_track_disc_number(h), 2);
        assert_eq!(rpodlib_track_disc_count(h), 3);
        assert_eq!(rpodlib_track_sample_rate(h), 44100);
        assert_eq!(rpodlib_track_size(h), 1_234_567);
        assert_eq!(rpodlib_track_bpm(h), 128);
        assert_eq!(rpodlib_track_media_type(h), 1);
        assert_eq!(rpodlib_track_volume(h), -10);
        assert_eq!(rpodlib_track_time_modified(h), 1_700_000_000);
        assert_eq!(rpodlib_track_dbid(h), 0xDEAD_BEEF_0000_0001);
        assert_eq!(rpodlib_track_compilation(h), 1);
        assert_eq!(rpodlib_track_visible(h), 1);
        assert_eq!(rpodlib_track_checked(h), 1);

        let filetype = take_c_string(rpodlib_track_filetype(h));
        assert_eq!(filetype, "M4A ");
        let comment = take_c_string(rpodlib_track_comment(h));
        assert_eq!(comment, "great song");

        // NULL track → all return 0 / null
        assert_eq!(rpodlib_track_track_count(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_disc_number(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_disc_count(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_sample_rate(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_size(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_bpm(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_media_type(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_volume(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_time_modified(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_dbid(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_compilation(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_visible(std::ptr::null()), 0);
        assert_eq!(rpodlib_track_checked(std::ptr::null()), 0);
        assert!(rpodlib_track_filetype(std::ptr::null()).is_null());
        assert!(rpodlib_track_comment(std::ptr::null()).is_null());

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // playlist_contains_track (slice 42)
    // -------------------------------------------------------------------------

    #[test]
    fn playlist_contains_track_ffi() {
        let db = rpodlib_itunesdb_new();

        // Add two tracks.
        let t1 = make_owned_track();
        let t2 = make_owned_track();
        let tid1 = unsafe { rpodlib_itunesdb_add_track(db, t1, 0, -1) };
        let tid2 = unsafe { rpodlib_itunesdb_add_track(db, t2, 0, -1) };

        // Add track 1 to a playlist.
        let pl_title = cstr("My Playlist");
        let pl = unsafe { rpodlib_playlist_new(pl_title.as_ptr(), 0) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_add_track(db, plid, tid1, -1) },
            1
        );

        // tid1 is in the playlist, tid2 is not.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_contains_track(db, plid, tid1) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_contains_track(db, plid, tid2) },
            0
        );

        // Missing playlist → 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_contains_track(db, 9999, tid1) },
            0
        );

        // NULL db → 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_contains_track(std::ptr::null(), plid, tid1) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // SPL rule field setters (slice 42)
    // -------------------------------------------------------------------------

    #[test]
    fn spl_rule_set_field_and_action() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Smart");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 1) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };

        // Default rule is Artist (0x04) Contains (0x01000002).
        let pl_handle = rpodlib_itunesdb_playlist_by_id(db, plid);
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_field(pl_handle, 0) },
            0x04
        );

        // Change field to Album (0x03).
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_field(db, plid, 0, 0x03) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_field(pl_handle, 0) },
            0x03
        );

        // Change action to IS_STRING (0x01000001).
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_action(db, plid, 0, 0x01000001) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_action(pl_handle, 0) },
            0x01000001u32 as i32
        );

        // Out-of-range rule_idx → 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_field(db, plid, 99, 0x03) },
            0
        );

        // Non-smart playlist → 0.
        let nt = cstr("Normal");
        let npl = unsafe { rpodlib_playlist_new(nt.as_ptr(), 0) };
        let nid = unsafe { rpodlib_itunesdb_playlist_add(db, npl, -1) };
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_field(db, nid, 0, 0x03) },
            0
        );

        // NULL db → 0.
        assert_eq!(
            unsafe {
                rpodlib_itunesdb_playlist_spl_rule_set_field(std::ptr::null_mut(), plid, 0, 0x03)
            },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_rule_set_string_value() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Smart");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 1) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };
        let pl_handle = rpodlib_itunesdb_playlist_by_id(db, plid);

        // Default string value is "".
        let s0 = take_c_string(unsafe { rpodlib_playlist_spl_rule_string(pl_handle, 0) });
        assert_eq!(s0, "");

        // Set a new string value.
        let val = cstr("Rock");
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_string(db, plid, 0, val.as_ptr()) },
            1
        );
        let s1 = take_c_string(unsafe { rpodlib_playlist_spl_rule_string(pl_handle, 0) });
        assert_eq!(s1, "Rock");

        // NULL value → empty string.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_string(db, plid, 0, std::ptr::null()) },
            1
        );
        let s2 = take_c_string(unsafe { rpodlib_playlist_spl_rule_string(pl_handle, 0) });
        assert_eq!(s2, "");

        unsafe { rpodlib_itunesdb_free(db) };
    }

    #[test]
    fn spl_rule_set_numeric_values() {
        let db = rpodlib_itunesdb_new();
        let title = cstr("Smart");
        let pl = unsafe { rpodlib_playlist_new(title.as_ptr(), 1) };
        let plid = unsafe { rpodlib_itunesdb_playlist_add(db, pl, -1) };
        let pl_handle = rpodlib_itunesdb_playlist_by_id(db, plid);

        // Default rule is String-type (Artist Contains "").
        // Switch to numeric by setting fromvalue; the value becomes Numeric.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_fromvalue(db, plid, 0, 100) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_fromvalue(pl_handle, 0) },
            100
        );
        // Other numeric fields default to 0.
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_tovalue(pl_handle, 0) },
            0
        );

        // Now set tovalue on the already-Numeric rule.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_tovalue(db, plid, 0, 200) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_tovalue(pl_handle, 0) },
            200
        );
        // fromvalue preserved.
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_fromvalue(pl_handle, 0) },
            100
        );

        // fromdate / todate.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_fromdate(db, plid, 0, -7) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_fromdate(pl_handle, 0) },
            -7
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_todate(db, plid, 0, -1) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_todate(pl_handle, 0) },
            -1
        );

        // fromunits / tounits.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_fromunits(db, plid, 0, 86400) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_fromunits(pl_handle, 0) },
            86400
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_tounits(db, plid, 0, 3600) },
            1
        );
        assert_eq!(
            unsafe { rpodlib_playlist_spl_rule_tounits(pl_handle, 0) },
            3600
        );

        // Out-of-range → 0.
        assert_eq!(
            unsafe { rpodlib_itunesdb_playlist_spl_rule_set_fromvalue(db, plid, 99, 0) },
            0
        );

        unsafe { rpodlib_itunesdb_free(db) };
    }

    // -------------------------------------------------------------------------
    // playlist_by_nr (slice 55)
    // -------------------------------------------------------------------------

    #[test]
    fn playlist_by_nr_roundtrip() {
        let db = Box::into_raw(Box::new(ItunesDb::new())).cast::<RpodlibItunesDb>();
        // Add two playlists.
        let pl0 = unsafe { rpodlib_playlist_new(cstr("Alpha").as_ptr(), 0) };
        let pl1 = unsafe { rpodlib_playlist_new(cstr("Beta").as_ptr(), 0) };
        unsafe { rpodlib_itunesdb_playlist_add(db, pl0, -1) };
        unsafe { rpodlib_itunesdb_playlist_add(db, pl1, -1) };

        let p0 = unsafe { rpodlib_itunesdb_playlist_by_nr(db, 0) };
        let p1 = unsafe { rpodlib_itunesdb_playlist_by_nr(db, 1) };
        assert!(!p0.is_null());
        assert!(!p1.is_null());
        // Index 0 is "Alpha".
        let name0 = take_c_string(unsafe { rpodlib_playlist_name(p0) });
        let name1 = take_c_string(unsafe { rpodlib_playlist_name(p1) });
        assert_eq!(name0, "Alpha");
        assert_eq!(name1, "Beta");

        // Out-of-bounds → NULL.
        assert!(unsafe { rpodlib_itunesdb_playlist_by_nr(db, 99) }.is_null());
        // NULL db → NULL.
        assert!(unsafe { rpodlib_itunesdb_playlist_by_nr(std::ptr::null(), 0) }.is_null());

        unsafe { rpodlib_itunesdb_free(db) };
    }
}

// ---------------------------------------------------------------------------
// Slice 43 tests: SysInfo property accessor FFI
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests_sysinfo_property_ffi {
    use super::*;
    use std::ffi::CStr;

    const SYSINFO_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
 "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>SerialNumber</key>
  <string>4H123ABCDEF</string>
  <key>FireWireGUID</key>
  <string>0x000A27001234ABCD</string>
  <key>VisibleBuildID</key>
  <string>1.2.3</string>
  <key>FamilyID</key>
  <integer>112</integer>
  <key>DBVersion</key>
  <integer>4</integer>
  <key>ShadowDBVersion</key>
  <integer>2</integer>
</dict>
</plist>"#;

    unsafe fn make_sysinfo() -> *mut RpodlibSysInfo {
        let bytes = SYSINFO_XML.as_bytes();
        unsafe { rpodlib_sysinfo_parse(bytes.as_ptr().cast(), bytes.len()) }
    }

    #[test]
    fn serial_number_round_trip() {
        let si = unsafe { make_sysinfo() };
        assert!(!si.is_null());
        let ptr = unsafe { rpodlib_sysinfo_serial_number(si) };
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr).to_str().unwrap() };
        assert_eq!(s, "4H123ABCDEF");
        unsafe { rpodlib_string_free(ptr) };
        unsafe { rpodlib_sysinfo_free(si) };
    }

    #[test]
    fn serial_number_null_guard() {
        assert!(unsafe { rpodlib_sysinfo_serial_number(std::ptr::null()) }.is_null());
    }

    #[test]
    fn firewire_id_round_trip() {
        let si = unsafe { make_sysinfo() };
        let ptr = unsafe { rpodlib_sysinfo_firewire_id(si) };
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr).to_str().unwrap() };
        assert_eq!(s, "0x000A27001234ABCD");
        unsafe { rpodlib_string_free(ptr) };
        unsafe { rpodlib_sysinfo_free(si) };
    }

    #[test]
    fn firewire_id_null_guard() {
        assert!(unsafe { rpodlib_sysinfo_firewire_id(std::ptr::null()) }.is_null());
    }

    #[test]
    fn firmware_version_round_trip() {
        let si = unsafe { make_sysinfo() };
        let ptr = unsafe { rpodlib_sysinfo_firmware_version(si) };
        assert!(!ptr.is_null());
        let s = unsafe { CStr::from_ptr(ptr).to_str().unwrap() };
        assert_eq!(s, "1.2.3");
        unsafe { rpodlib_string_free(ptr) };
        unsafe { rpodlib_sysinfo_free(si) };
    }

    #[test]
    fn firmware_version_null_guard() {
        assert!(unsafe { rpodlib_sysinfo_firmware_version(std::ptr::null()) }.is_null());
    }

    #[test]
    fn family_id_round_trip() {
        let si = unsafe { make_sysinfo() };
        assert_eq!(unsafe { rpodlib_sysinfo_family_id(si) }, 112);
        unsafe { rpodlib_sysinfo_free(si) };
    }

    #[test]
    fn family_id_null_guard() {
        assert_eq!(unsafe { rpodlib_sysinfo_family_id(std::ptr::null()) }, 0);
    }

    #[test]
    fn db_version_round_trip() {
        let si = unsafe { make_sysinfo() };
        assert_eq!(unsafe { rpodlib_sysinfo_db_version(si) }, 4);
        unsafe { rpodlib_sysinfo_free(si) };
    }

    #[test]
    fn db_version_null_guard() {
        assert_eq!(unsafe { rpodlib_sysinfo_db_version(std::ptr::null()) }, 0);
    }

    #[test]
    fn shadow_db_version_round_trip() {
        let si = unsafe { make_sysinfo() };
        assert_eq!(unsafe { rpodlib_sysinfo_shadow_db_version(si) }, 2);
        unsafe { rpodlib_sysinfo_free(si) };
    }

    #[test]
    fn shadow_db_version_null_guard() {
        assert_eq!(
            unsafe { rpodlib_sysinfo_shadow_db_version(std::ptr::null()) },
            0
        );
    }

    #[test]
    fn absent_optional_fields_return_null() {
        // Minimal sysinfo with only an integer key — string getters return NULL.
        let xml = r#"<?xml version="1.0"?>
<plist version="1.0"><dict>
  <key>FamilyID</key><integer>5</integer>
</dict></plist>"#;
        let bytes = xml.as_bytes();
        let si = unsafe { rpodlib_sysinfo_parse(bytes.as_ptr().cast(), bytes.len()) };
        assert!(!si.is_null());
        assert!(unsafe { rpodlib_sysinfo_serial_number(si) }.is_null());
        assert!(unsafe { rpodlib_sysinfo_firewire_id(si) }.is_null());
        assert!(unsafe { rpodlib_sysinfo_firmware_version(si) }.is_null());
        assert_eq!(unsafe { rpodlib_sysinfo_family_id(si) }, 5);
        assert_eq!(unsafe { rpodlib_sysinfo_db_version(si) }, 0);
        assert_eq!(unsafe { rpodlib_sysinfo_shadow_db_version(si) }, 0);
        unsafe { rpodlib_sysinfo_free(si) };
    }
}

// ---------------------------------------------------------------------------
// Slice 47: Artwork metadata — itdb_artwork.c
// ---------------------------------------------------------------------------

use crate::artwork::Artwork;

/// Opaque handle for an owned [`Artwork`] record.
///
/// Created by [`rpodlib_artwork_new`] or [`rpodlib_artwork_duplicate`];
/// freed by [`rpodlib_artwork_free`].
#[repr(C)]
pub struct RpodlibArtwork {
    _opaque: [u8; 0],
}

fn artwork_into_ptr(a: Artwork) -> *mut RpodlibArtwork {
    Box::into_raw(Box::new(a)).cast()
}

/// # Safety
/// `ptr` must be null or produced by `artwork_into_ptr` and not yet freed.
unsafe fn ptr_to_artwork<'a>(ptr: *const RpodlibArtwork) -> Option<&'a Artwork> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: every non-null RpodlibArtwork pointer originates from
    // `artwork_into_ptr`, which stores a `Box<Artwork>` raw pointer.
    Some(unsafe { &*ptr.cast::<Artwork>() })
}

/// # Safety
/// `ptr` must be null or produced by `artwork_into_ptr` and not yet freed.
unsafe fn ptr_to_artwork_mut<'a>(ptr: *mut RpodlibArtwork) -> Option<&'a mut Artwork> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { &mut *ptr.cast::<Artwork>() })
}

/// Create a new zero-initialised artwork record.
///
/// Returns an owned handle. Free with [`rpodlib_artwork_free`].
/// Mirrors `itdb_artwork_new()`.
#[no_mangle]
pub extern "C" fn rpodlib_artwork_new() -> *mut RpodlibArtwork {
    catching(std::ptr::null_mut(), || artwork_into_ptr(Artwork::new()))
}

/// Free an artwork handle created by [`rpodlib_artwork_new`] or
/// [`rpodlib_artwork_duplicate`].  NULL is a no-op.
///
/// Mirrors `itdb_artwork_free()`.
///
/// # Safety
/// `artwork` must be null or a valid owned handle not previously freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_free(artwork: *mut RpodlibArtwork) {
    if artwork.is_null() {
        return;
    }
    catching((), || {
        // SAFETY: pointer comes from `artwork_into_ptr` (Box::into_raw).
        drop(unsafe { Box::from_raw(artwork.cast::<Artwork>()) });
    });
}

/// Deep-clone an artwork record.  Returns a new owned handle or NULL on NULL
/// input.  Free with [`rpodlib_artwork_free`].
///
/// Mirrors `itdb_artwork_duplicate()`.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_duplicate(
    artwork: *const RpodlibArtwork,
) -> *mut RpodlibArtwork {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `artwork` is null or from `artwork_into_ptr`, not yet freed.
        let a = unsafe { ptr_to_artwork(artwork) }?;
        Some(artwork_into_ptr(a.clone()))
    })
}

/// Remove the thumbnail from an artwork record, resetting `artwork_size` and
/// `id` to zero.  NULL is a no-op.
///
/// Mirrors `itdb_artwork_remove_thumbnails()`.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_remove_thumbnails(artwork: *mut RpodlibArtwork) {
    catching((), || {
        if let Some(a) = unsafe { ptr_to_artwork_mut(artwork) } {
            a.remove_thumbnails();
        }
    });
}

/// Return the ArtworkDB item ID.  Returns 0 on NULL.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_id(artwork: *const RpodlibArtwork) -> u32 {
    catching(0, || unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| a.id))
}

/// Return the associated track `dbid`.  Returns 0 on NULL.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_dbid(artwork: *const RpodlibArtwork) -> u64 {
    catching(0, || {
        unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| a.dbid)
    })
}

/// Return the size in bytes of the original source image.  Returns 0 on NULL.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_artwork_size(artwork: *const RpodlibArtwork) -> u32 {
    catching(0, || {
        unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| a.artwork_size)
    })
}

/// Return the stored PhotoDB creation date, including provisional values for
/// pending photos. Returns 0 on NULL.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_creation_date(artwork: *const RpodlibArtwork) -> i64 {
    catching(0, || {
        unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| a.creation_date)
    })
}

/// Return the stored PhotoDB digitized date. Returns 0 on NULL.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_digitized_date(artwork: *const RpodlibArtwork) -> i64 {
    catching(0, || {
        unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| a.digitized_date)
    })
}

/// Return the iPhoto rating (× 20).  Returns 0 on NULL.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_rating(artwork: *const RpodlibArtwork) -> u32 {
    catching(0, || {
        unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| a.rating)
    })
}

/// Return 1 if the artwork has a thumbnail, 0 if not or on NULL input.
///
/// # Safety
/// `artwork` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_has_thumbnail(artwork: *const RpodlibArtwork) -> i32 {
    catching(0, || {
        unsafe { ptr_to_artwork(artwork) }.map_or(0, |a| i32::from(a.thumbnail.is_some()))
    })
}

#[cfg(test)]
mod tests_artwork_ffi {
    use super::*;
    use crate::artwork::{IpodThumbItem, Thumb};

    #[test]
    fn artwork_ffi_new_and_free() {
        let a = rpodlib_artwork_new();
        assert!(!a.is_null());
        assert_eq!(unsafe { rpodlib_artwork_id(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_dbid(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_artwork_size(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_creation_date(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_digitized_date(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_rating(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 0);
        unsafe { rpodlib_artwork_free(a) };
    }

    #[test]
    fn artwork_ffi_null_guards() {
        assert_eq!(unsafe { rpodlib_artwork_id(std::ptr::null()) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_dbid(std::ptr::null()) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_artwork_size(std::ptr::null()) }, 0);
        assert_eq!(
            unsafe { rpodlib_artwork_creation_date(std::ptr::null()) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_artwork_digitized_date(std::ptr::null()) },
            0
        );
        assert_eq!(unsafe { rpodlib_artwork_rating(std::ptr::null()) }, 0);
        assert_eq!(
            unsafe { rpodlib_artwork_has_thumbnail(std::ptr::null()) },
            0
        );
        unsafe { rpodlib_artwork_free(std::ptr::null_mut()) }; // must not panic
        let dup = unsafe { rpodlib_artwork_duplicate(std::ptr::null()) };
        assert!(dup.is_null());
    }

    #[test]
    fn artwork_ffi_field_roundtrip() {
        let a = rpodlib_artwork_new();
        let inner = unsafe { &mut *a.cast::<Artwork>() };
        inner.id = 0x40;
        inner.dbid = 0xDEAD_BEEF;
        inner.artwork_size = 8192;
        inner.creation_date = 1_700_000_000;
        inner.digitized_date = 1_600_000_000;
        inner.rating = 80;
        inner.thumbnail = Some(Thumb::Memory {
            data: vec![0xff; 16],
            rotation: 0,
        });

        assert_eq!(unsafe { rpodlib_artwork_id(a) }, 0x40);
        assert_eq!(unsafe { rpodlib_artwork_dbid(a) }, 0xDEAD_BEEF);
        assert_eq!(unsafe { rpodlib_artwork_artwork_size(a) }, 8192);
        assert_eq!(unsafe { rpodlib_artwork_creation_date(a) }, 1_700_000_000);
        assert_eq!(unsafe { rpodlib_artwork_digitized_date(a) }, 1_600_000_000);
        assert_eq!(unsafe { rpodlib_artwork_rating(a) }, 80);
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 1);

        unsafe { rpodlib_artwork_free(a) };
    }

    #[test]
    fn artwork_ffi_remove_thumbnails_resets_fields() {
        let a = rpodlib_artwork_new();
        let inner = unsafe { &mut *a.cast::<Artwork>() };
        inner.id = 0x42;
        inner.artwork_size = 4096;
        inner.thumbnail = Some(Thumb::File {
            filename: "/tmp/cover.jpg".into(),
            rotation: 0,
        });

        unsafe { rpodlib_artwork_remove_thumbnails(a) };

        assert_eq!(unsafe { rpodlib_artwork_id(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_artwork_size(a) }, 0);
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 0);

        unsafe { rpodlib_artwork_free(a) };
    }

    #[test]
    fn artwork_ffi_duplicate_deep_copies() {
        let a = rpodlib_artwork_new();
        let inner = unsafe { &mut *a.cast::<Artwork>() };
        inner.id = 7;
        inner.dbid = 0xABCD;
        inner.thumbnail = Some(Thumb::Ipod {
            items: vec![IpodThumbItem {
                filename: "ArtworkDB".into(),
                format_id: 1,
                size: 256,
                ..IpodThumbItem::default()
            }],
            rotation: 0,
        });

        let dup = unsafe { rpodlib_artwork_duplicate(a) };
        assert!(!dup.is_null());

        // Mutate the duplicate's id; original must be unchanged.
        let dup_inner = unsafe { &mut *dup.cast::<Artwork>() };
        dup_inner.id = 99;
        if let Some(Thumb::Ipod { items, .. }) = dup_inner.thumbnail.as_mut() {
            items[0].filename = "PhotoDB".into();
        }

        assert_eq!(unsafe { rpodlib_artwork_id(a) }, 7);
        let orig_inner = unsafe { &*a.cast::<Artwork>() };
        if let Some(Thumb::Ipod { items, .. }) = orig_inner.thumbnail.as_ref() {
            assert_eq!(items[0].filename, "ArtworkDB");
        } else {
            panic!("original thumb should still be Ipod");
        }

        unsafe { rpodlib_artwork_free(a) };
        unsafe { rpodlib_artwork_free(dup) };
    }
}

#[cfg(test)]
mod tests_image_hash_ffi {
    use super::*;
    use std::ffi::CString;

    fn push_u32_le(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn push_i16_le(out: &mut Vec<u8>, value: i16) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn mhni(format_id: u32) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"mhni");
        push_u32_le(&mut out, 36);
        push_u32_le(&mut out, 36);
        push_u32_le(&mut out, 0);
        push_u32_le(&mut out, format_id);
        push_u32_le(&mut out, 0x1020_3040);
        push_u32_le(&mut out, 4096);
        push_i16_le(&mut out, 3);
        push_i16_le(&mut out, 5);
        push_i16_le(&mut out, 56);
        push_i16_le(&mut out, 56);
        out
    }

    fn synthetic_mhbd(len: usize) -> Vec<u8> {
        let mut data = vec![0u8; len];
        data[..4].copy_from_slice(b"mhbd");
        data[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        data[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        data[0x18..0x20].copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        for (idx, byte) in data[0x32..0x32 + 20].iter_mut().enumerate() {
            *byte = 0xa0 + idx as u8;
        }
        for (idx, byte) in data[0x58..0x58 + 20].iter_mut().enumerate() {
            *byte = 0xc0 + idx as u8;
        }
        for (idx, byte) in data[0x72..0x72 + 46].iter_mut().enumerate() {
            *byte = 0x20 + idx as u8;
        }
        for (idx, byte) in data[0xab..0xab + 57].iter_mut().enumerate() {
            *byte = 0x60 + idx as u8;
        }
        data
    }

    #[test]
    fn thumb_format_helpers_return_libgpod_values() {
        assert_eq!(rpodlib_thumb_format_byte_order(4), 1234);
        assert_eq!(rpodlib_thumb_format_byte_order(7), 4321);
        assert_eq!(rpodlib_thumb_format_byte_order(99), -1);
        assert_eq!(rpodlib_thumb_format_is_rotated(17), 1);
        assert_eq!(rpodlib_thumb_format_is_rotated(16), 0);
        assert_eq!(rpodlib_thumb_format_is_rotated(99), 0);
    }

    #[test]
    fn ipod_image_from_mhni_ffi_fills_item() {
        let data = mhni(1017);
        let mut item = RpodlibIpodImageItem::default();

        let rc = unsafe {
            rpodlib_ipod_image_from_mhni(
                5,
                std::ptr::null(),
                data.as_ptr(),
                data.len(),
                1234,
                &mut item,
            )
        };

        assert_eq!(rc, 1);
        assert_eq!(item.format_id, 1017);
        assert_eq!(item.offset, 0x1020_3040);
        assert_eq!(item.size, 4096);
        assert_eq!(item.width, 56);
        assert_eq!(item.height, 56);
        assert_eq!(item.horizontal_padding, 5);
        assert_eq!(item.vertical_padding, 3);
    }

    #[test]
    fn ipod_image_from_mhni_ffi_distinguishes_unknown_and_errors() {
        let data = mhni(9999);
        let mut item = RpodlibIpodImageItem::default();
        let unknown = unsafe {
            rpodlib_ipod_image_from_mhni(
                5,
                std::ptr::null(),
                data.as_ptr(),
                data.len(),
                1234,
                &mut item,
            )
        };
        assert_eq!(unknown, 0);

        let invalid = unsafe {
            rpodlib_ipod_image_from_mhni(
                5,
                std::ptr::null(),
                data.as_ptr(),
                data.len(),
                777,
                &mut item,
            )
        };
        assert_eq!(invalid, -1);
    }

    #[test]
    fn hash58_checksum_ffi_writes_digest() {
        let guid = CString::new("0x000A27001234ABCD").unwrap();
        let data = b"hello world";
        let mut digest = [0u8; 20];

        let rc = unsafe {
            rpodlib_hash58_checksum(
                guid.as_ptr(),
                data.as_ptr(),
                data.len(),
                digest.as_mut_ptr(),
            )
        };

        assert_eq!(rc, 1);
        assert_eq!(
            digest,
            [
                0x47, 0x75, 0x6e, 0x04, 0xba, 0x12, 0x36, 0x97, 0x6b, 0xcc, 0xd4, 0xcf, 0xbc, 0x43,
                0x74, 0xeb, 0x47, 0x5f, 0xb8, 0x4d,
            ]
        );
    }

    #[test]
    fn write_hash58_ffi_mutates_header_and_returns_digest() {
        let guid = CString::new("0x000A27001234ABCD").unwrap();
        let mut data = synthetic_mhbd(0xf4);
        let original_db_id = data[0x18..0x20].to_vec();
        let original_unk = data[0x32..0x32 + 20].to_vec();
        let mut digest = [0u8; 20];

        let rc = unsafe {
            rpodlib_write_hash58(
                data.as_mut_ptr(),
                data.len(),
                guid.as_ptr(),
                digest.as_mut_ptr(),
            )
        };

        assert_eq!(rc, 1);
        assert_eq!(&data[0x30..0x32], &1u16.to_le_bytes());
        assert_eq!(&data[0x18..0x20], original_db_id.as_slice());
        assert_eq!(&data[0x32..0x32 + 20], original_unk.as_slice());
        assert_eq!(&data[0x58..0x58 + 20], &digest);
    }

    #[test]
    fn hash72_and_hashab_ffi_write_distinct_digests() {
        let data = synthetic_mhbd(0xf4);
        let mut hash72 = [0u8; 20];
        let mut hashab = [0u8; 20];

        let rc72 =
            unsafe { rpodlib_hash72_itunesdb_sha1(data.as_ptr(), data.len(), hash72.as_mut_ptr()) };
        let rcab =
            unsafe { rpodlib_hashab_itunesdb_sha1(data.as_ptr(), data.len(), hashab.as_mut_ptr()) };

        assert_eq!(rc72, 1);
        assert_eq!(rcab, 1);
        assert_ne!(hash72, hashab);
        assert_eq!(
            unsafe {
                rpodlib_hash72_itunesdb_sha1(data.as_ptr(), data.len(), std::ptr::null_mut())
            },
            0
        );
    }

    #[test]
    fn hash_ab_random_bytes_ffi_matches_decompiled_permutation() {
        let signature = core::array::from_fn::<_, 57, _>(|idx| idx as u8);
        let mut random_bytes = [0u8; 23];

        let rc =
            unsafe { rpodlib_hash_ab_random_bytes(signature.as_ptr(), random_bytes.as_mut_ptr()) };

        assert_eq!(rc, 1);
        assert_eq!(
            random_bytes,
            [
                0x17, 0x0d, 0x1d, 0x0c, 0x25, 0x08, 0x04, 0x06, 0x0a, 0x29, 0x35, 0x1b, 0x05, 0x2b,
                0x1c, 0x2d, 0x10, 0x2e, 0x22, 0x09, 0x13, 0x02, 0x38,
            ]
        );
        assert_eq!(
            unsafe { rpodlib_hash_ab_random_bytes(signature.as_ptr(), std::ptr::null_mut()) },
            0
        );
    }

    #[test]
    fn hash_ab_write_hash_ffi_mutates_header_and_returns_signature() {
        let uuid = hex_uuid_from_str("0x000A27001234ABCD").unwrap();
        let mut data = synthetic_mhbd(0xf4);
        let mut sig = [0u8; 57];

        let rc = unsafe {
            rpodlib_hash_ab_write_hash(
                data.as_mut_ptr(),
                data.len(),
                uuid.as_ptr(),
                sig.as_mut_ptr(),
            )
        };

        assert_eq!(rc, 1);
        assert_eq!(&data[0x30..0x32], &3u16.to_le_bytes());
        assert_eq!(&data[0xab..0xab + 57], &sig);
        assert_eq!(
            unsafe {
                rpodlib_hash_ab_write_hash(
                    data.as_mut_ptr(),
                    data.len(),
                    std::ptr::null(),
                    sig.as_mut_ptr(),
                )
            },
            0
        );
    }
}

// ---------------------------------------------------------------------------
// Slice 48: Thumb lifecycle helpers — itdb_thumb.c (non-pixbuf API)
// ---------------------------------------------------------------------------

use crate::artwork::Thumb;

/// Opaque handle for an owned [`Thumb`] value.
///
/// Created by [`rpodlib_thumb_new_from_file`], [`rpodlib_thumb_new_from_data`],
/// [`rpodlib_thumb_ipod_new`], or [`rpodlib_thumb_duplicate`]; freed by
/// [`rpodlib_thumb_free`].
#[repr(C)]
pub struct RpodlibThumb {
    _opaque: [u8; 0],
}

fn thumb_into_ptr(t: Thumb) -> *mut RpodlibThumb {
    Box::into_raw(Box::new(t)).cast()
}

/// # Safety
/// `ptr` must be null or produced by `thumb_into_ptr` and not yet freed.
unsafe fn ptr_to_thumb<'a>(ptr: *const RpodlibThumb) -> Option<&'a Thumb> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null pointers originate from `thumb_into_ptr` (Box::into_raw).
    Some(unsafe { &*ptr.cast::<Thumb>() })
}

/// # Safety
/// `ptr` must be null or produced by `thumb_into_ptr` and not yet freed.
unsafe fn ptr_to_thumb_mut<'a>(ptr: *mut RpodlibThumb) -> Option<&'a mut Thumb> {
    if ptr.is_null() {
        return None;
    }
    Some(unsafe { &mut *ptr.cast::<Thumb>() })
}

/// Create a file-backed thumbnail.  Returns an owned handle to free with
/// [`rpodlib_thumb_free`], or NULL on error.
///
/// Mirrors `itdb_thumb_new_from_file()`.
///
/// # Safety
/// `filename` must be a valid, non-null UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_new_from_file(filename: *const c_char) -> *mut RpodlibThumb {
    catching(std::ptr::null_mut(), || {
        if filename.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: caller guarantees a valid C string.
        let s = unsafe { std::ffi::CStr::from_ptr(filename) }.to_string_lossy();
        thumb_into_ptr(Thumb::new_from_file(s.as_ref()))
    })
}

/// Create a memory-backed thumbnail from `len` bytes at `data`.  Returns an
/// owned handle or NULL on error / NULL input.
///
/// Mirrors `itdb_thumb_new_from_data()`.
///
/// # Safety
/// `data` must point to at least `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_new_from_data(
    data: *const u8,
    len: usize,
) -> *mut RpodlibThumb {
    catching(std::ptr::null_mut(), || {
        if data.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: caller guarantees `data` is valid for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        thumb_into_ptr(Thumb::new_from_data(bytes))
    })
}

/// Snapshot a borrowed GdkPixbuf into an owned thumbnail handle.
///
/// # Safety
/// `pixbuf` must be null or a live 8-bit RGB or RGBA GdkPixbuf from the
/// configured library pair. Its pixels must remain stable during this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_new_from_pixbuf(
    pixbuf: *const std::ffi::c_void,
) -> *mut RpodlibThumb {
    catching_opt(std::ptr::null_mut(), || {
        let pixbuf = std::ptr::NonNull::new(pixbuf.cast_mut())?;
        let processor = crate::image::GdkThumbnailProcessor::from_environment().ok()?;
        // SAFETY: the C caller supplies a matching GdkPixbuf with stable pixels.
        let thumb = unsafe { processor.snapshot_pixbuf(pixbuf) }.ok()?;
        Some(thumb_into_ptr(thumb))
    })
}

/// Create an empty on-iPod thumbnail container.  Returns an owned handle or
/// NULL on error.
///
/// Mirrors `itdb_thumb_ipod_new()`.
#[no_mangle]
pub extern "C" fn rpodlib_thumb_ipod_new() -> *mut RpodlibThumb {
    catching(std::ptr::null_mut(), || thumb_into_ptr(Thumb::ipod_new()))
}

/// Free a thumb handle.  NULL is a no-op.
///
/// Mirrors `itdb_thumb_free()`.
///
/// # Safety
/// `thumb` must be null or a valid owned handle not previously freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_free(thumb: *mut RpodlibThumb) {
    if thumb.is_null() {
        return;
    }
    catching((), || {
        // SAFETY: pointer comes from `thumb_into_ptr` (Box::into_raw).
        drop(unsafe { Box::from_raw(thumb.cast::<Thumb>()) });
    });
}

/// Deep-clone a thumb.  Returns a new owned handle or NULL on NULL input.
/// Free with [`rpodlib_thumb_free`].
///
/// Mirrors `itdb_thumb_duplicate()`.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_duplicate(thumb: *const RpodlibThumb) -> *mut RpodlibThumb {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: `thumb` is null or from `thumb_into_ptr`, not yet freed.
        let t = unsafe { ptr_to_thumb(thumb) }?;
        Some(thumb_into_ptr(t.clone()))
    })
}

/// Return the rotation angle stored on a thumb.  Returns 0 on NULL.
///
/// Mirrors `itdb_thumb_get_rotation()`.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_rotation(thumb: *const RpodlibThumb) -> u32 {
    catching(0, || {
        unsafe { ptr_to_thumb(thumb) }.map_or(0, |t| t.rotation())
    })
}

/// Set the rotation angle on a thumb.  NULL is a no-op.
///
/// Mirrors `itdb_thumb_set_rotation()`.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_set_rotation(thumb: *mut RpodlibThumb, rotation: u32) {
    catching((), || {
        if let Some(t) = unsafe { ptr_to_thumb_mut(thumb) } {
            t.set_rotation(rotation);
        }
    });
}

/// Return the number of on-iPod thumbnail items.  Returns 0 on NULL or on a
/// non-`Ipod` thumb.
///
/// Mirrors the length of `itdb_thumb_ipod_get_thumbs()`.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_items_count(thumb: *const RpodlibThumb) -> usize {
    catching(0, || {
        unsafe { ptr_to_thumb(thumb) }.map_or(0, |t| t.ipod_items().len())
    })
}

/// Copy a thumbnail independently of its owning artwork or photo database.
///
/// # Safety
/// `artwork` must be null or a live artwork pointer.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_duplicate_thumb(
    artwork: *const RpodlibArtwork,
) -> *mut RpodlibThumb {
    catching_opt(std::ptr::null_mut(), || {
        let artwork = unsafe { ptr_to_artwork(artwork) }?;
        Some(thumb_into_ptr(artwork.thumbnail.clone()?))
    })
}

/// Select a source and calculate the preview size without reading pixels.
///
/// # Safety
/// `thumb` must be null or a live handle. A non-null `out` must point to
/// writable, aligned storage disjoint from the handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_size_plan(
    thumb: *const RpodlibThumb,
    width: i32,
    height: i32,
    out: *mut crate::IpodThumbnailPlan,
) -> i32 {
    catching_opt(0, || {
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        let plan = thumb.ipod_size_plan(width, height)?;
        if out.is_null() {
            return None;
        }
        unsafe { out.write(plan) };
        Some(1)
    })
}

/// Tightly packed RGB bytes and visible dimensions. Release with rpodlib_rgb_free.
#[repr(C)]
pub struct RpodlibRgb {
    pub pixels: *mut u8,
    pub width: usize,
    pub height: usize,
}

/// Owned, tightly packed 8-bit RGB or RGBA preview pixels.
#[repr(C)]
pub struct RpodlibEncodedPreview {
    pub pixels: *mut u8,
    pub width: usize,
    pub height: usize,
    pub channels: usize,
}

/// Owned list of full-size preview pixels.
pub struct RpodlibPixbufList {
    previews: Vec<Arc<crate::image::OwnedThumbnailPixels>>,
}

// Resolve only the resources used by the selected thumbnail storage form.
// SAFETY: for an iPod thumbnail, mountpoint and sysinfo must be null or live
// C string and SysInfo handles, respectively.
unsafe fn with_thumb_preview_context<T>(
    thumb: &Thumb,
    mountpoint: *const c_char,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    size: (i32, i32),
    operation: impl FnOnce(crate::ThumbnailPreviewContext<'_>) -> crate::Result<T>,
) -> Option<T> {
    use crate::{image::GdkThumbnailProcessor, ThumbnailPreviewContext};

    if matches!(thumb, Thumb::Ipod { .. }) {
        // SAFETY: the C caller supplies a valid mountpoint string and optional
        // live SysInfo handle.
        let mountpoint = std::path::Path::new(unsafe { cstr_to_str(mountpoint) }?);
        let generation = IpodGeneration::from_libgpod_value(generation)?;
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(info) => DeviceCapabilities::with_sysinfo(generation, info),
            None => DeviceCapabilities::new(generation),
        };
        return operation(ThumbnailPreviewContext {
            device: Some((mountpoint, &caps)),
            processor: None,
        })
        .ok();
    }

    let processor = match thumb {
        Thumb::File { .. } | Thumb::Memory { .. } => {
            Some(GdkThumbnailProcessor::from_environment().ok()?)
        }
        Thumb::Pixbuf { .. } if size.0 > 0 && size.1 > 0 => {
            Some(GdkThumbnailProcessor::from_environment().ok()?)
        }
        _ => None,
    };
    operation(ThumbnailPreviewContext {
        device: None,
        processor: processor.as_ref(),
    })
    .ok()
}

/// Read a sized preview of any supported thumbnail storage form.
///
/// # Safety
/// Handles must be null or live. A required mountpoint must be a valid C
/// string. Non-null out must point to separate writable result storage.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_to_pixbuf_at_size(
    thumb: *const RpodlibThumb,
    mountpoint: *const c_char,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    width: i32,
    height: i32,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the C caller supplies a live handle or null.
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        // SAFETY: the C caller supplies the device resources required by thumb.
        let pixels = unsafe {
            with_thumb_preview_context(
                thumb,
                mountpoint,
                generation,
                sysinfo,
                (width, height),
                |context| thumb.to_pixbuf_at_size(context, width, height),
            )
        }?;
        // SAFETY: out is non-null and the caller provides separate storage.
        unsafe { out.write(owned_encoded_preview(Arc::unwrap_or_clone(pixels))) };
        Some(1)
    })
}

/// Read artwork through the unified thumbnail preview API. Returns 1 on
/// success, 0 for absent artwork, and -1 for an invalid request or error.
///
/// # Safety
/// Handles must be null or live. A required mountpoint must be a valid C
/// string. Non-null out must point to separate writable result storage.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_get_pixbuf(
    artwork: *const RpodlibArtwork,
    mountpoint: *const c_char,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    width: i32,
    height: i32,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(-1, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the C caller supplies a live artwork handle or null.
        let artwork = unsafe { ptr_to_artwork(artwork) }?;
        let Some(thumb) = artwork.thumbnail.as_ref() else {
            return Some(0);
        };
        // SAFETY: the C caller supplies the device resources required by thumb.
        let pixels = unsafe {
            with_thumb_preview_context(
                thumb,
                mountpoint,
                generation,
                sysinfo,
                (width, height),
                |context| artwork.get_pixbuf(context, width, height),
            )
        }??;
        // SAFETY: out is non-null and the caller provides separate storage.
        unsafe { out.write(owned_encoded_preview(Arc::unwrap_or_clone(pixels))) };
        Some(1)
    })
}

/// Read all full-size previews of a thumbnail. Free the resulting list with
/// `rpodlib_pixbuf_list_free`.
///
/// # Safety
/// Handles must be null or live. A required mountpoint must be a valid C
/// string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_to_pixbufs(
    thumb: *const RpodlibThumb,
    mountpoint: *const c_char,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
) -> *mut RpodlibPixbufList {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: the C caller supplies a live handle or null.
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        // SAFETY: the C caller supplies the device resources required by thumb.
        let previews = unsafe {
            with_thumb_preview_context(
                thumb,
                mountpoint,
                generation,
                sysinfo,
                (-1, -1),
                |context| thumb.to_pixbufs(context),
            )
        }?;
        Some(Box::into_raw(Box::new(RpodlibPixbufList { previews })))
    })
}

/// Return the number of images in the list.
///
/// # Safety
/// list must be null or a live list handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_pixbuf_list_count(list: *const RpodlibPixbufList) -> usize {
    catching(0, || {
        // SAFETY: the caller supplies a live list handle or null.
        unsafe { list.as_ref() }.map_or(0, |list| list.previews.len())
    })
}

/// Copy the selected list entry into independent owned pixel storage.
///
/// # Safety
/// list must be null or live. Non-null out must point to separate writable
/// result storage. Release successful results before reusing it.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_pixbuf_list_at(
    list: *const RpodlibPixbufList,
    index: usize,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live list handle or null.
        let pixels = unsafe { list.as_ref() }?.previews.get(index)?;
        // SAFETY: the caller supplies separate writable storage.
        unsafe { out.write(owned_encoded_preview(pixels.as_ref().clone())) };
        Some(1)
    })
}

/// Release a full-size preview list and its pixel references.
///
/// # Safety
/// list must be null or a uniquely owned list returned by
/// `rpodlib_thumb_to_pixbufs`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_pixbuf_list_free(list: *mut RpodlibPixbufList) {
    catching((), || {
        if !list.is_null() {
            // SAFETY: the caller transfers the unique list allocation.
            unsafe { drop(Box::from_raw(list)) };
        }
    })
}

/// Read a full-size preview of a file, memory, or pixbuf-backed thumbnail.
///
/// # Safety
/// `thumb` must be null or a live thumbnail handle. Non-null `out` must point
/// to separate writable storage. Release successful results before reusing it.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_encoded_preview(
    thumb: *const RpodlibThumb,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live handle or null.
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        let preview = if let Some(pixels) = thumb.pixbuf_preview() {
            pixels.as_ref().clone()
        } else {
            let processor = crate::image::GdkThumbnailProcessor::from_environment().ok()?;
            thumb.encoded_preview(&processor).ok()?
        };
        // SAFETY: the caller provides separate writable storage.
        unsafe { out.write(owned_encoded_preview(preview)) };
        Some(1)
    })
}

/// Read a sized preview of a file- or memory-backed thumbnail.
///
/// # Safety
/// `thumb` must be null or a live thumbnail handle. Non-null `out` must point
/// to separate writable storage. Release successful results before reusing it.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_encoded_preview_at_size(
    thumb: *const RpodlibThumb,
    width: i32,
    height: i32,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live handle or null.
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        let processor = crate::image::GdkThumbnailProcessor::from_environment().ok()?;
        let pixels = thumb.encoded_preview_at_size(&processor, width, height).ok()?;
        // SAFETY: the caller provides separate writable storage.
        unsafe { out.write(owned_encoded_preview(pixels)) };
        Some(1)
    })
}

/// Read a pixbuf-backed preview, optionally scaling it to an exact size.
///
/// # Safety
/// `thumb` must be null or a live thumbnail handle. Non-null `out` must point
/// to separate writable storage. Release successful results before reusing it.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_pixbuf_preview_at_size(
    thumb: *const RpodlibThumb,
    width: i32,
    height: i32,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live handle or null.
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        let pixels = thumb
            .pixbuf_preview_at_size_with(width, height, |pixels, width, height| {
                let processor = crate::image::GdkThumbnailProcessor::from_environment()?;
                processor.scale_pixbuf(pixels, width, height)
            })
            .ok()?;
        // SAFETY: the caller provides separate writable storage.
        unsafe { out.write(owned_encoded_preview(Arc::unwrap_or_clone(pixels))) };
        Some(1)
    })
}

fn owned_encoded_preview(preview: crate::image::OwnedThumbnailPixels) -> RpodlibEncodedPreview {
    let channels = match preview.layout {
        crate::image::PixelLayout::Rgb => 3,
        crate::image::PixelLayout::Rgba => 4,
    };
    RpodlibEncodedPreview {
        pixels: Box::into_raw(preview.pixels.into_boxed_slice()).cast(),
        width: preview.width,
        height: preview.height,
        channels,
    }
}

/// Release an encoded preview's pixels and clear its fields.
///
/// # Safety
/// `preview` must be null or point to a uniquely owned, unmodified result of
/// a thumbnail preview function returning `RpodlibEncodedPreview`, or a
/// cleared result.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_encoded_preview_free(preview: *mut RpodlibEncodedPreview) {
    catching((), || {
        // SAFETY: the caller provides unique access to the result or null.
        if let Some(preview) = unsafe { preview.as_mut() } {
            if !preview.pixels.is_null() {
                let len = preview.width * preview.height * preview.channels;
                let pixels = std::ptr::slice_from_raw_parts_mut(preview.pixels, len);
                // SAFETY: the decoder boxed exactly this number of bytes.
                unsafe { drop(Box::from_raw(pixels)) };
                preview.pixels = std::ptr::null_mut();
                preview.width = 0;
                preview.height = 0;
                preview.channels = 0;
            }
        }
    })
}

fn owned_rgb(rgb: crate::image::OwnedThumbnailPixels) -> RpodlibRgb {
    assert_eq!(rgb.layout, crate::image::PixelLayout::Rgb);
    assert_eq!(rgb.pixels.len(), rgb.width * rgb.height * 3);
    RpodlibRgb {
        pixels: Box::into_raw(rgb.pixels.into_boxed_slice()).cast(),
        width: rgb.width,
        height: rgb.height,
    }
}

/// Decode an indexed on-device thumbnail from a complete ithmb buffer.
///
/// # Safety
/// Handles must be null or live. The buffer must be readable for `len` bytes.
/// A non-null `out` must point to separate writable storage for one result.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_decode_ithmb(
    thumb: *const RpodlibThumb,
    index: usize,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    data: *const u8,
    len: usize,
    out: *mut RpodlibRgb,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() || len > isize::MAX as usize {
            return None;
        }
        let item = unsafe { ptr_to_thumb(thumb) }?.ipod_items().get(index)?;
        let generation = IpodGeneration::from_libgpod_value(generation)?;
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(info) => DeviceCapabilities::with_sysinfo(generation, info),
            None => DeviceCapabilities::new(generation),
        };
        let format = crate::image_format_from_id(&caps, item.format_id)?;
        let file = unsafe { bytes_from_raw(data, len) }?;
        let rgb = item.image_item(&format).ok()?.decode_ithmb(file).ok()?;
        unsafe { out.write(owned_rgb(rgb)) };
        Some(1)
    })
}

/// Read and resize the selected thumbnail from a mounted device.
///
/// # Safety
/// Handles must be null or live, and mountpoint must be null or a valid C
/// string. A non-null out must point to separate writable result storage.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_preview(
    thumb: *const RpodlibThumb,
    mountpoint: *const c_char,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    width: i32,
    height: i32,
    out: *mut RpodlibRgb,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        let root = std::path::Path::new(unsafe { cstr_to_str(mountpoint) }?);
        let generation = IpodGeneration::from_libgpod_value(generation)?;
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(info) => DeviceCapabilities::with_sysinfo(generation, info),
            None => DeviceCapabilities::new(generation),
        };
        let rgb = thumb.ipod_preview(root, &caps, width, height).ok()?;
        unsafe { out.write(owned_rgb(rgb)) };
        Some(1)
    })
}

/// Read an indexed thumbnail at its native cropped size from a mounted device.
///
/// # Safety
/// Handles must be null or live, and mountpoint must be null or a valid C
/// string. A non-null out must point to separate writable result storage.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_preview_at(
    thumb: *const RpodlibThumb,
    index: usize,
    mountpoint: *const c_char,
    generation: i32,
    sysinfo: *const RpodlibSysInfo,
    out: *mut RpodlibRgb,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the C caller supplies live handles and a valid string or null.
        let thumb = unsafe { ptr_to_thumb(thumb) }?;
        let root = std::path::Path::new(unsafe { cstr_to_str(mountpoint) }?);
        let generation = IpodGeneration::from_libgpod_value(generation)?;
        let caps = match unsafe { ptr_to_sysinfo(sysinfo) } {
            Some(info) => DeviceCapabilities::with_sysinfo(generation, info),
            None => DeviceCapabilities::new(generation),
        };
        let rgb = thumb.ipod_preview_at(root, &caps, index).ok()?;
        // SAFETY: out is non-null and the caller provides separate writable storage.
        unsafe { out.write(owned_rgb(rgb)) };
        Some(1)
    })
}

/// Release the decoded pixels and clear the result.
///
/// # Safety
/// `rgb` must be null or point to a uniquely owned, unmodified result of
/// a thumbnail decoder or preview function, or a cleared result.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_rgb_free(rgb: *mut RpodlibRgb) {
    if let Some(rgb) = unsafe { rgb.as_mut() } {
        if !rgb.pixels.is_null() {
            let bytes = std::ptr::slice_from_raw_parts_mut(rgb.pixels, rgb.width * rgb.height * 3);
            // SAFETY: the decoder boxed exactly three bytes per visible pixel.
            unsafe { drop(Box::from_raw(bytes)) };
            rgb.pixels = std::ptr::null_mut();
            rgb.width = 0;
            rgb.height = 0;
        }
    }
}

/// Return the `format_id` of the on-iPod item at `index`, or `-1` on invalid
/// input / out-of-bounds index.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_item_format_id(
    thumb: *const RpodlibThumb,
    index: usize,
) -> i32 {
    catching(-1, || {
        unsafe { ptr_to_thumb(thumb) }
            .and_then(|t| t.ipod_items().get(index))
            .map_or(-1, |item| item.format_id)
    })
}

/// Return the byte offset of the on-iPod item at `index`, or `0` on error.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_item_offset(
    thumb: *const RpodlibThumb,
    index: usize,
) -> u32 {
    catching(0, || {
        unsafe { ptr_to_thumb(thumb) }
            .and_then(|t| t.ipod_items().get(index))
            .map_or(0, |item| item.offset)
    })
}

/// Return the byte size of the on-iPod item at `index`, or `0` on error.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_item_size(
    thumb: *const RpodlibThumb,
    index: usize,
) -> u32 {
    catching(0, || {
        unsafe { ptr_to_thumb(thumb) }
            .and_then(|t| t.ipod_items().get(index))
            .map_or(0, |item| item.size)
    })
}

/// Return the pixel width of the on-iPod item at `index`, or `0` on error.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_item_width(
    thumb: *const RpodlibThumb,
    index: usize,
) -> i16 {
    catching(0, || {
        unsafe { ptr_to_thumb(thumb) }
            .and_then(|t| t.ipod_items().get(index))
            .map_or(0, |item| item.width)
    })
}

/// Return the pixel height of the on-iPod item at `index`, or `0` on error.
///
/// # Safety
/// `thumb` must be null or a valid handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_item_height(
    thumb: *const RpodlibThumb,
    index: usize,
) -> i16 {
    catching(0, || {
        unsafe { ptr_to_thumb(thumb) }
            .and_then(|t| t.ipod_items().get(index))
            .map_or(0, |item| item.height)
    })
}

/// Resolve the filesystem path for the on-iPod item at `index`.  Returns a
/// newly allocated C string that the caller must free with
/// [`rpodlib_free_string`], or NULL if the file is not found or inputs are
/// invalid.
///
/// Mirrors `itdb_thumb_ipod_get_filename()`.
///
/// # Safety
/// `thumb` must be null or a valid handle.  `mountpoint` must be a valid
/// UTF-8 C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_thumb_ipod_get_filename(
    thumb: *const RpodlibThumb,
    mountpoint: *const c_char,
    index: usize,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        if mountpoint.is_null() {
            return None;
        }
        let t = unsafe { ptr_to_thumb(thumb) }?;
        let item = t.ipod_items().get(index)?;
        // SAFETY: caller guarantees a valid C string.
        let mp_str = unsafe { std::ffi::CStr::from_ptr(mountpoint) }.to_string_lossy();
        let path = Thumb::ipod_get_filename(std::path::Path::new(mp_str.as_ref()), item)?;
        let s = path.to_str()?;
        let cs = std::ffi::CString::new(s).ok()?;
        Some(cs.into_raw())
    })
}

/// Set the thumbnail on an artwork record from a file path.  Replaces any
/// existing thumbnail.  Returns 1 on success, 0 on NULL input or error.
///
/// # Safety
/// `artwork` must be null or a valid handle.  `filename` must be a valid
/// UTF-8 C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_set_thumb_from_file(
    artwork: *mut RpodlibArtwork,
    filename: *const c_char,
) -> i32 {
    catching(0, || {
        if filename.is_null() {
            return 0;
        }
        let a = match unsafe { ptr_to_artwork_mut(artwork) } {
            Some(a) => a,
            None => return 0,
        };
        let s = unsafe { std::ffi::CStr::from_ptr(filename) }.to_string_lossy();
        a.thumbnail = Some(Thumb::new_from_file(s.as_ref()));
        1
    })
}

/// Set the thumbnail on an artwork record from raw image bytes.  Replaces any
/// existing thumbnail.  Returns 1 on success, 0 on NULL input or error.
///
/// # Safety
/// `artwork` must be null or a valid handle.  `data` must point to at least
/// `len` readable bytes, or be NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_set_thumb_from_data(
    artwork: *mut RpodlibArtwork,
    data: *const u8,
    len: usize,
) -> i32 {
    catching(0, || {
        if data.is_null() {
            return 0;
        }
        let a = match unsafe { ptr_to_artwork_mut(artwork) } {
            Some(a) => a,
            None => return 0,
        };
        // SAFETY: caller guarantees `data` valid for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) }.to_vec();
        a.thumbnail = Some(Thumb::new_from_data(bytes));
        1
    })
}

/// Set a file-backed thumbnail, recording its size, modification time and rotation.
/// Returns 1 on success or 0 on failure without changing the artwork.
///
/// # Safety
/// `artwork` must be null or a live, uniquely borrowed artwork handle.
/// `filename` must be null or a readable NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_set_thumb_from_file_with_rotation(
    artwork: *mut RpodlibArtwork,
    filename: *const c_char,
    rotation: u32,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: the caller provides a uniquely borrowed handle and a valid C string or null.
        let artwork = unsafe { ptr_to_artwork_mut(artwork) }?;
        // SAFETY: the caller keeps the NUL-terminated string readable during the call.
        let filename = unsafe { cstr_to_str(filename) }?;
        artwork.set_thumbnail_from_file(filename, rotation).ok()?;
        Some(1)
    })
}

/// Copy a memory-backed thumbnail, recording its size, creation time and rotation.
/// Returns 1 on success or 0 on failure without changing the artwork.
///
/// # Safety
/// `artwork` must be null or a live, uniquely borrowed artwork handle.
/// `data` must be null or point to `len` readable bytes in a single allocation.
/// Those bytes must remain stable and must not alias the artwork during the call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_set_thumb_from_data_with_rotation(
    artwork: *mut RpodlibArtwork,
    data: *const u8,
    len: usize,
    rotation: u32,
) -> i32 {
    catching_opt(0, || {
        if data.is_null() || len > isize::MAX as usize || u32::try_from(len).is_err() {
            return None;
        }
        // SAFETY: the caller provides a uniquely borrowed artwork handle or null.
        let artwork = unsafe { ptr_to_artwork_mut(artwork) }?;
        // SAFETY: the caller provides readable bytes in one allocation and the length is bounded.
        let bytes = unsafe { bytes_from_raw(data, len) }?;
        artwork.set_thumbnail_from_data(bytes, rotation).ok()?;
        Some(1)
    })
}

/// Snapshot a borrowed GdkPixbuf and replace the artwork's pending thumbnail,
/// original byte size, creation time, and explicit rotation.
///
/// # Safety
/// artwork must be null or a live, uniquely borrowed artwork handle. pixbuf
/// must be null or a live GObject from the configured GdkPixbuf/GObject pair.
/// Its pixels must remain stable during the copy.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_set_thumb_from_pixbuf(
    artwork: *mut RpodlibArtwork,
    pixbuf: *const std::ffi::c_void,
    rotation: u32,
) -> i32 {
    catching_opt(0, || {
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return None;
        }
        let pixbuf = std::ptr::NonNull::new(pixbuf.cast_mut())?;
        // SAFETY: the caller supplies a uniquely borrowed live artwork handle.
        let artwork = unsafe { ptr_to_artwork_mut(artwork) }?;
        let processor = crate::image::GdkThumbnailProcessor::from_environment().ok()?;
        // SAFETY: the caller supplies a matching live GObject and stable pixels.
        let thumbnail = unsafe { processor.snapshot_pixbuf(pixbuf) }.ok()?;
        artwork.set_thumbnail_from_pixbuf(thumbnail, rotation).ok()?;
        Some(1)
    })
}

/// Transfer ownership of a [`RpodlibThumb`] handle into an artwork record as
/// its thumbnail.  Any previous thumbnail is dropped.  The thumb handle is
/// consumed and must not be used or freed by the caller afterwards.  NULL
/// `thumb` clears the thumbnail.
///
/// # Safety
/// `artwork` must be null or a valid handle.  `thumb` must be null or a valid
/// owned handle not previously freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_artwork_set_thumb(
    artwork: *mut RpodlibArtwork,
    thumb: *mut RpodlibThumb,
) {
    catching((), || {
        let a = match unsafe { ptr_to_artwork_mut(artwork) } {
            Some(a) => a,
            None => {
                // Artwork is null; still consume thumb to avoid a leak.
                if !thumb.is_null() {
                    // SAFETY: thumb comes from thumb_into_ptr, not yet freed.
                    drop(unsafe { Box::from_raw(thumb.cast::<Thumb>()) });
                }
                return;
            }
        };
        if thumb.is_null() {
            a.thumbnail = None;
        } else {
            // SAFETY: thumb comes from thumb_into_ptr, not yet freed.
            let t = *unsafe { Box::from_raw(thumb.cast::<Thumb>()) };
            a.thumbnail = Some(t);
        }
    });
}

#[cfg(test)]
mod tests_thumb_ffi {
    use super::*;
    use crate::artwork::IpodThumbItem;
    use std::ffi::CString;

    #[test]
    fn thumb_new_from_file_and_free() {
        let fname = CString::new("/tmp/cover.jpg").unwrap();
        let t = unsafe { rpodlib_thumb_new_from_file(fname.as_ptr()) };
        assert!(!t.is_null());
        assert_eq!(unsafe { rpodlib_thumb_rotation(t) }, 0);
        unsafe { rpodlib_thumb_free(t) };
    }

    #[test]
    fn thumb_new_from_data_and_free() {
        let data = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let t = unsafe { rpodlib_thumb_new_from_data(data.as_ptr(), data.len()) };
        assert!(!t.is_null());
        assert_eq!(unsafe { rpodlib_thumb_rotation(t) }, 0);
        unsafe { rpodlib_thumb_free(t) };
    }

    #[test]
    fn copied_thumb_can_be_planned_after_artwork_is_freed() {
        let mut artwork = Artwork::new();
        let mut thumb = Thumb::ipod_new();
        thumb.ipod_add_item(IpodThumbItem {
            width: 120,
            height: 60,
            ..Default::default()
        });
        artwork.thumbnail = Some(thumb);
        let source = artwork_into_ptr(artwork);
        unsafe {
            let copy = rpodlib_artwork_duplicate_thumb(source);
            rpodlib_artwork_free(source);
            let mut out = std::mem::MaybeUninit::uninit();
            assert_eq!(
                rpodlib_thumb_ipod_size_plan(copy, 60, 60, out.as_mut_ptr()),
                1
            );
            let mut plan = out.assume_init();
            assert_eq!((plan.index, plan.width, plan.height), (0, 60, 30));
            assert_eq!(rpodlib_thumb_ipod_size_plan(copy, -2, 0, &mut plan), 0);
            assert_eq!(plan.width, 60);
            assert_eq!(
                rpodlib_thumb_ipod_size_plan(copy, 0, 0, std::ptr::null_mut()),
                0
            );
            rpodlib_thumb_free(copy);
            assert!(rpodlib_artwork_duplicate_thumb(std::ptr::null()).is_null());
        }
    }

    #[test]
    fn preview_ffi_loads_selected_file_and_preserves_output_on_failure() {
        let root = std::env::temp_dir().join(format!("rpod-preview-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let photos = root.join("Photos/Thumbs");
        let artwork = root.join("iPod_Control/Artwork");
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::create_dir_all(&artwork).unwrap();
        let mut bytes = vec![0; 8192 + 6160];
        bytes[8192..8194].copy_from_slice(&0xfc00u16.to_le_bytes());
        std::fs::write(photos.join("f3004_1.ithmb"), bytes).unwrap();
        let mut cover = vec![0u8; 56 * 56 * 2];
        cover[..2].copy_from_slice(&0x801fu16.to_le_bytes());
        std::fs::write(artwork.join("F3006_1.ithmb"), cover).unwrap();
        let mut thumb = Thumb::ipod_new();
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3004,
            filename: ":Thumbs:F3004_1.ithmb".into(),
            offset: 8192,
            size: 6160,
            width: 1,
            height: 1,
            ..Default::default()
        });
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3006,
            filename: ":F3006_1.ithmb".into(),
            size: 56 * 56 * 2,
            width: 2,
            height: 2,
            ..Default::default()
        });
        let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
        let context = crate::ThumbnailPreviewContext {
            device: Some((&root, &caps)),
            ..Default::default()
        };
        let mut incomplete = thumb.clone();
        incomplete.ipod_add_item(IpodThumbItem {
            format_id: 3006,
            filename: ":Missing.ithmb".into(),
            size: 56 * 56 * 2,
            width: 3,
            height: 3,
            ..Default::default()
        });
        let all = incomplete.to_pixbufs(context).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].width, all[0].height), (1, 1));
        assert_eq!((all[1].width, all[1].height), (2, 2));
        let selected = thumb.to_pixbuf_at_size(context, 4, 5).unwrap();
        assert_eq!((selected.width, selected.height), (4, 4));
        let artwork = Artwork {
            thumbnail: Some(thumb.clone()),
            ..Default::default()
        };
        assert_eq!(
            *artwork.get_pixbuf(context, 4, 5).unwrap().unwrap(),
            *selected
        );
        let artwork = artwork_into_ptr(artwork);
        let handle = thumb_into_ptr(thumb);
        let path = CString::new(root.to_str().unwrap()).unwrap();
        unsafe {
            let incomplete = thumb_into_ptr(incomplete);
            let generation = IpodGeneration::Touch1.as_libgpod_value();
            let mut artwork_out = std::mem::MaybeUninit::uninit();
            assert_eq!(
                rpodlib_artwork_get_pixbuf(
                    artwork,
                    path.as_ptr(),
                    generation,
                    std::ptr::null(),
                    4,
                    5,
                    artwork_out.as_mut_ptr()
                ),
                1
            );
            let mut artwork_out = artwork_out.assume_init();
            rpodlib_artwork_free(artwork);
            assert_eq!(
                (artwork_out.width, artwork_out.height, artwork_out.channels),
                (4, 4, 3)
            );
            assert_eq!(
                std::slice::from_raw_parts(artwork_out.pixels, selected.pixels.len()),
                selected.pixels
            );
            rpodlib_encoded_preview_free(&mut artwork_out);
            let list =
                rpodlib_thumb_to_pixbufs(incomplete, path.as_ptr(), generation, std::ptr::null());
            rpodlib_thumb_free(incomplete);
            assert!(!list.is_null());
            assert_eq!(rpodlib_pixbuf_list_count(list), 2);
            let mut out = std::mem::MaybeUninit::uninit();
            assert_eq!(rpodlib_pixbuf_list_at(list, 1, out.as_mut_ptr()), 1);
            let mut out = out.assume_init();
            assert_eq!((out.width, out.height, out.channels), (2, 2, 3));
            let saved = out.pixels;
            assert_eq!(rpodlib_pixbuf_list_at(list, 2, &mut out), 0);
            assert_eq!(out.pixels, saved);
            rpodlib_pixbuf_list_free(list);
            assert_eq!(std::slice::from_raw_parts(out.pixels, 12), all[1].pixels);
            rpodlib_encoded_preview_free(&mut out);
            assert_eq!(
                rpodlib_thumb_to_pixbuf_at_size(
                    handle,
                    path.as_ptr(),
                    generation,
                    std::ptr::null(),
                    4,
                    5,
                    &mut out
                ),
                1
            );
            assert_eq!(
                std::slice::from_raw_parts(out.pixels, selected.pixels.len()),
                selected.pixels
            );
            assert_eq!((out.width, out.height, out.channels), (4, 4, 3));
            let saved = out.pixels;
            assert_eq!(
                rpodlib_thumb_to_pixbuf_at_size(
                    handle,
                    std::ptr::null(),
                    generation,
                    std::ptr::null(),
                    4,
                    5,
                    &mut out
                ),
                0
            );
            assert_eq!(out.pixels, saved);
            rpodlib_encoded_preview_free(&mut out);
            let empty = thumb_into_ptr(Thumb::ipod_new());
            let empty_list =
                rpodlib_thumb_to_pixbufs(empty, path.as_ptr(), generation, std::ptr::null());
            assert!(!empty_list.is_null());
            assert_eq!(rpodlib_pixbuf_list_count(empty_list), 0);
            rpodlib_pixbuf_list_free(empty_list);
            rpodlib_thumb_free(empty);
        }
        let preview = |w, h, out| unsafe {
            rpodlib_thumb_ipod_preview(
                handle,
                path.as_ptr(),
                IpodGeneration::Touch1.as_libgpod_value(),
                std::ptr::null(),
                w,
                h,
                out,
            )
        };
        let preview_at = |index, out| unsafe {
            rpodlib_thumb_ipod_preview_at(
                handle,
                index,
                path.as_ptr(),
                IpodGeneration::Touch1.as_libgpod_value(),
                std::ptr::null(),
                out,
            )
        };
        let mut out = std::mem::MaybeUninit::uninit();
        assert_eq!(preview(0, 0, out.as_mut_ptr()), 1);
        let mut rgb = unsafe { out.assume_init() };
        assert_eq!((rgb.width, rgb.height), (1, 1));
        assert_eq!(unsafe { *rgb.pixels }, 248);
        unsafe { rpodlib_rgb_free(&mut rgb) };
        assert_eq!(preview_at(1, &mut rgb), 1);
        assert_eq!((rgb.width, rgb.height), (2, 2));
        assert_eq!(unsafe { *rgb.pixels.add(2) }, 248);
        let indexed_pixels = rgb.pixels;
        assert_eq!(preview_at(2, &mut rgb), 0);
        assert_eq!(rgb.pixels, indexed_pixels);
        unsafe { rpodlib_rgb_free(&mut rgb) };
        assert_eq!(preview(4, 5, &mut rgb), 1);
        assert_eq!((rgb.width, rgb.height), (4, 4));
        assert_eq!(unsafe { *rgb.pixels.add(2) }, 248);
        let original = rgb.pixels;
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(preview(-1, -1, &mut rgb), 0);
        assert_eq!(rgb.pixels, original);
        unsafe {
            rpodlib_rgb_free(&mut rgb);
            rpodlib_thumb_free(handle);
        }
    }

    #[test]
    fn ithmb_ffi_decodes_touch_photo_and_owns_rgb() {
        let mut thumb = Thumb::ipod_new();
        thumb.ipod_add_item(IpodThumbItem {
            format_id: 3004,
            offset: 8192,
            size: 6160,
            width: 1,
            height: 1,
            ..Default::default()
        });
        let handle = thumb_into_ptr(thumb);
        let mut bytes = vec![0u8; 16384];
        bytes[8192..8194].copy_from_slice(&0xfc00u16.to_le_bytes());
        let mut out = std::mem::MaybeUninit::uninit();
        unsafe {
            let mut decode = |len| {
                rpodlib_thumb_ipod_decode_ithmb(
                    handle,
                    0,
                    IpodGeneration::Touch1.as_libgpod_value(),
                    std::ptr::null(),
                    bytes.as_ptr(),
                    len,
                    out.as_mut_ptr(),
                )
            };
            assert_eq!(decode(8192), 0);
            assert_eq!(decode(bytes.len()), 1);
            let mut rgb = out.assume_init();
            rpodlib_thumb_free(handle);
            drop(bytes);
            assert_eq!((rgb.width, rgb.height), (1, 1));
            assert_eq!(std::slice::from_raw_parts(rgb.pixels, 3), [248, 0, 0]);
            rpodlib_rgb_free(&mut rgb);
            assert!(rgb.pixels.is_null());
            rpodlib_rgb_free(&mut rgb);
        }
    }

    #[test]
    fn thumb_ipod_new_and_free() {
        let t = rpodlib_thumb_ipod_new();
        assert!(!t.is_null());
        assert_eq!(unsafe { rpodlib_thumb_ipod_items_count(t) }, 0);
        unsafe { rpodlib_thumb_free(t) };
    }

    #[test]
    fn thumb_null_guards() {
        assert_eq!(unsafe { rpodlib_thumb_rotation(std::ptr::null()) }, 0);
        assert_eq!(
            unsafe { rpodlib_thumb_ipod_items_count(std::ptr::null()) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_thumb_ipod_item_format_id(std::ptr::null(), 0) },
            -1
        );
        unsafe { rpodlib_thumb_free(std::ptr::null_mut()) }; // must not panic
        let dup = unsafe { rpodlib_thumb_duplicate(std::ptr::null()) };
        assert!(dup.is_null());
    }

    #[test]
    fn thumb_rotation_roundtrip() {
        let fname = CString::new("/tmp/a.jpg").unwrap();
        let t = unsafe { rpodlib_thumb_new_from_file(fname.as_ptr()) };
        unsafe { rpodlib_thumb_set_rotation(t, 90) };
        assert_eq!(unsafe { rpodlib_thumb_rotation(t) }, 90);
        unsafe { rpodlib_thumb_free(t) };
    }

    #[test]
    fn thumb_duplicate_deep_copies() {
        let fname = CString::new("/tmp/b.jpg").unwrap();
        let t = unsafe { rpodlib_thumb_new_from_file(fname.as_ptr()) };
        unsafe { rpodlib_thumb_set_rotation(t, 180) };
        let dup = unsafe { rpodlib_thumb_duplicate(t) };
        assert!(!dup.is_null());
        unsafe { rpodlib_thumb_set_rotation(dup, 0) };
        // Original must still have rotation 180.
        assert_eq!(unsafe { rpodlib_thumb_rotation(t) }, 180);
        unsafe { rpodlib_thumb_free(t) };
        unsafe { rpodlib_thumb_free(dup) };
    }

    #[test]
    fn thumb_ipod_item_accessors() {
        let t = rpodlib_thumb_ipod_new();
        // Inject an item directly via the Rust API.
        let inner = unsafe { &mut *t.cast::<Thumb>() };
        inner.ipod_add_item(IpodThumbItem {
            format_id: 5,
            offset: 1024,
            size: 512,
            width: 80,
            height: 60,
            ..IpodThumbItem::default()
        });
        assert_eq!(unsafe { rpodlib_thumb_ipod_items_count(t) }, 1);
        assert_eq!(unsafe { rpodlib_thumb_ipod_item_format_id(t, 0) }, 5);
        assert_eq!(unsafe { rpodlib_thumb_ipod_item_offset(t, 0) }, 1024);
        assert_eq!(unsafe { rpodlib_thumb_ipod_item_size(t, 0) }, 512);
        assert_eq!(unsafe { rpodlib_thumb_ipod_item_width(t, 0) }, 80);
        assert_eq!(unsafe { rpodlib_thumb_ipod_item_height(t, 0) }, 60);
        // Out-of-bounds.
        assert_eq!(unsafe { rpodlib_thumb_ipod_item_format_id(t, 1) }, -1);
        unsafe { rpodlib_thumb_free(t) };
    }

    #[test]
    fn artwork_set_thumb_from_file_roundtrip() {
        let a = rpodlib_artwork_new();
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 0);
        let fname = CString::new("/tmp/cover.jpg").unwrap();
        let rc = unsafe { rpodlib_artwork_set_thumb_from_file(a, fname.as_ptr()) };
        assert_eq!(rc, 1);
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 1);
        unsafe { rpodlib_artwork_free(a) };
    }

    #[test]
    fn artwork_set_thumb_from_data_roundtrip() {
        let a = rpodlib_artwork_new();
        let data = vec![0xAA, 0xBB, 0xCC];
        let rc = unsafe { rpodlib_artwork_set_thumb_from_data(a, data.as_ptr(), data.len()) };
        assert_eq!(rc, 1);
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 1);
        unsafe { rpodlib_artwork_free(a) };
    }

    #[test]
    fn artwork_source_setters_with_rotation_report_metadata_and_errors() {
        let filename = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let file = CString::new(filename).unwrap();
        let size = std::fs::metadata(filename).unwrap().len() as u32;
        let artwork = rpodlib_artwork_new();
        let input = [7u8];

        // SAFETY: artwork and each duplicate are live and uniquely accessed.
        // All non-null input pointers refer to live local buffers.
        unsafe {
            assert_eq!(
                rpodlib_artwork_set_thumb_from_file_with_rotation(artwork, file.as_ptr(), 270),
                1
            );
            assert_eq!(rpodlib_artwork_artwork_size(artwork), size);
            let creation = rpodlib_artwork_creation_date(artwork);
            let thumb = rpodlib_artwork_duplicate_thumb(artwork);
            assert_eq!(rpodlib_thumb_rotation(thumb), 270);
            rpodlib_thumb_free(thumb);

            assert_eq!(
                rpodlib_artwork_set_thumb_from_file_with_rotation(artwork, std::ptr::null(), 0),
                0
            );
            assert_eq!(
                rpodlib_artwork_set_thumb_from_data_with_rotation(artwork, std::ptr::null(), 0, 0),
                0
            );
            assert_eq!(rpodlib_artwork_creation_date(artwork), creation);
            assert_eq!(rpodlib_artwork_artwork_size(artwork), size);

            assert_eq!(
                rpodlib_artwork_set_thumb_from_data_with_rotation(artwork, input.as_ptr(), 0, 90),
                1
            );
            assert_eq!(rpodlib_artwork_artwork_size(artwork), 0);
            let thumb = rpodlib_artwork_duplicate_thumb(artwork);
            assert_eq!(rpodlib_thumb_rotation(thumb), 90);
            rpodlib_thumb_free(thumb);
            rpodlib_artwork_free(artwork);
        }
    }

    #[test]
    fn artwork_set_thumb_transfers_ownership() {
        let a = rpodlib_artwork_new();
        let fname = CString::new("/tmp/img.jpg").unwrap();
        let t = unsafe { rpodlib_thumb_new_from_file(fname.as_ptr()) };
        unsafe { rpodlib_artwork_set_thumb(a, t) }; // consumes t
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 1);
        // Clear by passing NULL.
        unsafe { rpodlib_artwork_set_thumb(a, std::ptr::null_mut()) };
        assert_eq!(unsafe { rpodlib_artwork_has_thumbnail(a) }, 0);
        unsafe { rpodlib_artwork_free(a) };
    }

    #[test]
    fn artwork_set_thumb_null_artwork_consumes_thumb() {
        let fname = CString::new("/tmp/leak.jpg").unwrap();
        let t = unsafe { rpodlib_thumb_new_from_file(fname.as_ptr()) };
        // Must not leak even when artwork is null.
        unsafe { rpodlib_artwork_set_thumb(std::ptr::null_mut(), t) };
    }
}

// ---------------------------------------------------------------------------
// Track thumbnail query helpers  (mirrors itdb_track.c non-pixbuf surface)
// ---------------------------------------------------------------------------

/// Read the iTunesDB artwork flag. Returns 1 for flag 0x01 and 0 otherwise
/// or on NULL input. Use [`rpodlib_itunesdb_track_has_thumbnails`] to check
/// the attached thumbnail source.
///
/// # Safety
/// `track` must be null or a valid borrowed pointer from a live `RpodlibItunesDb`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_track_has_thumbnails(
    track: *const RpodlibTrack,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let t = unsafe { ptr_to_track(track) }?;
        Some(if t.has_thumbnails() { 1 } else { 0 })
    })
}

/// Return 1 for a pending or stored thumbnail source, 0 if absent, or
/// -1 for a null database or ArtworkDB error. This does not read pixels.
///
/// # Safety
/// `db` must be null or a live database with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_has_thumbnails(
    db: *const RpodlibItunesDb,
    track_id: u32,
) -> i32 {
    catching_opt(-1, || {
        // SAFETY: the C caller supplies shared access to a live database.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        Some(i32::from(db.track_has_thumbnails(track_id).ok()?))
    })
}

/// Snapshot of the database-wide thumbnail accounting. Zero limit means
/// disabled; cached bytes still report the bounded LRU's retained cost.
#[repr(C)]
pub struct RpodlibThumbnailMemoryUsage {
    pub limit_bytes: usize,
    // Legacy ABI field: includes native working bytes during retrieval.
    pub active_rgb_bytes: usize,
    pub cached_bytes: usize,
}

/// Configure the database-wide RGB output, native working and retained LRU byte budget.
/// Zero disables the additional budget. Returns 1 on success, 0 on NULL.
///
/// # Safety
/// `db` must be null or a live database with exclusive access. No retrieval,
/// visitor or other access to the database may be active during this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_set_thumbnail_memory_budget(
    db: *mut RpodlibItunesDb,
    limit_bytes: usize,
) -> i32 {
    catching_opt(0, || {
        // SAFETY: caller provides a live exclusively accessible database.
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        db.set_thumbnail_memory_budget(std::num::NonZeroUsize::new(limit_bytes));
        Some(1)
    })
}

/// Sample database-wide thumbnail memory usage. Returns 1 on success, 0
/// on invalid arguments without writing out.
///
/// # Safety
/// `db` must be null or a live database with shared access. A non-null
/// `out` must point to separate writable storage for one result.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_get_thumbnail_memory_usage(
    db: *const RpodlibItunesDb,
    out: *mut RpodlibThumbnailMemoryUsage,
) -> i32 {
    catching_opt(0, || {
        if out.is_null() || !out.is_aligned() {
            return None;
        }
        // SAFETY: caller provides a live shared database handle.
        let usage = unsafe { ptr_to_itunesdb(db) }?.thumbnail_memory_usage();
        // SAFETY: caller provides a separate writable result slot.
        unsafe {
            out.write(RpodlibThumbnailMemoryUsage {
                limit_bytes: usage.limit_bytes.map_or(0, std::num::NonZeroUsize::get),
                active_rgb_bytes: usage.active_rgb_bytes,
                cached_bytes: usage.cached_bytes,
            })
        };
        Some(1)
    })
}

/// Discard the cached ArtworkDB index. Null is a no-op.
///
/// # Safety
/// `db` must be null or a live database with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_clear_artwork_cache(db: *const RpodlibItunesDb) {
    catching((), || {
        if let Some(db) = unsafe { ptr_to_itunesdb(db) } {
            db.clear_artwork_cache();
        }
    });
}

/// Return an owned copy of the active thumbnail source, or null if unavailable.
///
/// # Safety
/// `db` must be null or a live database with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_duplicate_thumb(
    db: *const RpodlibItunesDb,
    track_id: u32,
) -> *mut RpodlibThumb {
    catching_opt(std::ptr::null_mut(), || {
        let db = unsafe { ptr_to_itunesdb(db) }?;
        let source = db.track_thumbnail_source(track_id).ok()??;
        Some(thumb_into_ptr(source.into_owned()))
    })
}

/// Return 1 with an owned RGB preview, 0 for absent artwork or track, or
/// -1 for invalid arguments or errors. Only success writes to `out`.
///
/// # Safety
/// `db` must be null or a live database with shared access. A non-null
/// `out` must point to separate writable storage for one result.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_get_thumbnail(
    db: *const RpodlibItunesDb,
    track_id: u32,
    width: i32,
    height: i32,
    out: *mut RpodlibRgb,
) -> i32 {
    catching_opt(-1, || {
        if out.is_null() || width < -1 || height < -1 {
            return None;
        }
        let db = unsafe { ptr_to_itunesdb(db) }?;
        let Some(rgb) = db.track_thumbnail(track_id, width, height).ok()? else {
            return Some(0);
        };
        unsafe { out.write(owned_rgb(rgb)) };
        Some(1)
    })
}

/// Retrieve the full-color preview associated with a track.
///
/// # Safety
/// db must be null or a live database with shared access. Non-null out must
/// point to separate writable result storage.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_get_thumbnail_pixbuf(
    db: *const RpodlibItunesDb,
    track_id: u32,
    width: i32,
    height: i32,
    out: *mut RpodlibEncodedPreview,
) -> i32 {
    catching_opt(-1, || {
        if out.is_null() {
            return None;
        }
        // SAFETY: the C caller supplies a live database handle or null.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        let Some(pixels) = db.track_get_thumbnail(track_id, width, height).ok()? else {
            return Some(0);
        };
        // SAFETY: out is non-null and the caller provides separate storage.
        unsafe { out.write(owned_encoded_preview(Arc::unwrap_or_clone(pixels))) };
        Some(1)
    })
}

/// One batch result. Status is 1 for an owned RGB buffer, 0 for absent
/// artwork or track, and -1 for an invalid request or retrieval error.
#[repr(C)]
pub struct RpodlibThumbnailResult {
    pub status: i32,
    pub rgb: RpodlibRgb,
}

/// Retrieve an ordered batch of previews with bounded parallelism.
/// Returns 1 after filling all slots, even if individual requests fail,
/// or -1 on invalid batch arguments or unwind, leaving output untouched.
///
/// # Safety
/// `db` must be null or a live database with shared access for the call.
/// For nonzero count, `requests` must be readable for count initialized
/// requests and `out` must point to count writable result slots. The arrays
/// must be disjoint and must not alias the database. Previously owned RGB
/// buffers in output slots must be freed before reuse.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_get_thumbnails(
    db: *const RpodlibItunesDb,
    requests: *const TrackThumbnailRequest,
    count: usize,
    max_workers: usize,
    out: *mut RpodlibThumbnailResult,
) -> i32 {
    catching_opt(-1, || {
        let max_workers = std::num::NonZeroUsize::new(max_workers)?;
        // SAFETY: the caller guarantees a live shared database handle.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        if count == 0 {
            return Some(1);
        }
        if requests.is_null()
            || out.is_null()
            || !requests.is_aligned()
            || !out.is_aligned()
            || count > isize::MAX as usize / std::mem::size_of::<TrackThumbnailRequest>()
            || count > isize::MAX as usize / std::mem::size_of::<RpodlibThumbnailResult>()
        {
            return None;
        }
        // SAFETY: checked null, alignment and byte extent; the caller
        // supplies initialized, readable, nonoverlapping request storage.
        let requests = unsafe { std::slice::from_raw_parts(requests, count) };
        let results = db.track_thumbnails_shared(requests, max_workers);

        // Prepare every owned buffer before transferring any raw pointer.
        // If preparation unwinds, Rust drops all prepared buffers and the
        // caller's result array remains untouched.
        let prepared: Vec<_> = requests
            .iter()
            .zip(results)
            .map(|(request, result)| {
                if request.width < -1 || request.height < -1 {
                    // Preserve the scalar C getter's validation precedence.
                    return (-1, None);
                }
                match result {
                    Ok(Some(pixels)) => {
                        let rgb = Arc::unwrap_or_clone(pixels);
                        assert_eq!(rgb.layout, crate::image::PixelLayout::Rgb);
                        assert_eq!(rgb.pixels.len(), rgb.width * rgb.height * 3);
                        (
                            1,
                            Some((rgb.pixels.into_boxed_slice(), rgb.width, rgb.height)),
                        )
                    }
                    Ok(None) => (0, None),
                    Err(_) => (-1, None),
                }
            })
            .collect();

        for (i, (status, rgb)) in prepared.into_iter().enumerate() {
            let rgb = match rgb {
                Some((pixels, width, height)) => RpodlibRgb {
                    pixels: Box::into_raw(pixels).cast(),
                    width,
                    height,
                },
                None => RpodlibRgb {
                    pixels: std::ptr::null_mut(),
                    width: 0,
                    height: 0,
                },
            };
            // SAFETY: the caller provides count nonoverlapping writable
            // slots, and i is within count. The raw RGB allocation is
            // transferred to this slot for rpodlib_rgb_free.
            unsafe { out.add(i).write(RpodlibThumbnailResult { status, rgb }) };
        }
        Some(1)
    })
}

/// Visitor for one result. RGB bytes are borrowed for this call only.
/// Return zero to stop delivery, nonzero to continue.
pub type RpodlibThumbnailVisitor = unsafe extern "C" fn(
    context: *mut std::ffi::c_void,
    index: usize,
    status: i32,
    pixels: *const u8,
    width: usize,
    height: usize,
) -> i32;

/// Stream results in completion order under a per-call logical RGB budget.
/// Returns 1 if all results were delivered, 0 if stopped early, or -1 on
/// invalid arguments or unwind. Already delivered results cannot be undone.
///
/// # Safety
/// `db` must be null or a live database with shared access for the call.
/// For nonzero count, `requests` must be readable for count initialized
/// requests and remain unchanged. The visitor and context must be valid
/// for the call. The visitor runs on the calling thread, must not unwind,
/// and must not mutate or destroy the database or retain/free borrowed RGB.
/// With a configured database budget it must not synchronously re-enter
/// thumbnail retrieval on the same database.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_stream_track_thumbnails(
    db: *const RpodlibItunesDb,
    requests: *const TrackThumbnailRequest,
    count: usize,
    max_workers: usize,
    max_rgb_bytes: usize,
    visitor: Option<RpodlibThumbnailVisitor>,
    context: *mut std::ffi::c_void,
) -> i32 {
    catching_opt(-1, || {
        let max_workers = std::num::NonZeroUsize::new(max_workers)?;
        let max_rgb_bytes = std::num::NonZeroUsize::new(max_rgb_bytes)?;
        let visitor = visitor?;
        // SAFETY: caller provides a live shared database handle.
        let db = unsafe { ptr_to_itunesdb(db) }?;
        if count == 0 {
            return Some(1);
        }
        if requests.is_null()
            || !requests.is_aligned()
            || count > isize::MAX as usize / std::mem::size_of::<TrackThumbnailRequest>()
        {
            return None;
        }
        // SAFETY: caller provides count initialized, immutable requests; null,
        // alignment and the maximum byte extent have been checked.
        let requests = unsafe { std::slice::from_raw_parts(requests, count) };
        let delivered =
            db.stream_track_thumbnails(requests, max_workers, max_rgb_bytes, |index, result| {
                let request = &requests[index];
                let (status, pixels, width, height) = if request.width < -1 || request.height < -1 {
                    (-1, std::ptr::null(), 0, 0)
                } else {
                    match result {
                        Ok(Some(rgb)) => (1, rgb.pixels.as_ptr(), rgb.width, rgb.height),
                        Ok(None) => (0, std::ptr::null(), 0, 0),
                        Err(_) => (-1, std::ptr::null(), 0, 0),
                    }
                };
                // SAFETY: callback/context are supplied by the caller and invoked
                // synchronously on its thread; the result and budget reservation
                // remain alive for the entire call.
                let keep_going = unsafe { visitor(context, index, status, pixels, width, height) };
                if keep_going == 0 {
                    std::ops::ControlFlow::Break(())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            });
        Some(i32::from(delivered == count))
    })
}

/// Clear artwork thumbnail metadata on the track identified by `track_id`.
///
/// Zeros `artwork_size`, `artwork_count`, `mhii_link`, and sets `has_artwork = 0x02`
/// (no artwork present).
///
/// Mirrors `itdb_track_remove_thumbnails()` in `itdb_track.c`.
/// Returns 1 on success, 0 on NULL db or unknown track_id.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_remove_thumbnails(
    db: *mut RpodlibItunesDb,
    track_id: u32,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        let track = db.tracks.iter_mut().find(|t| t.id == track_id)?;
        track.remove_thumbnails();
        Some(1)
    })
}

/// Associate artwork with the track identified by `track_id` using the local
/// file at `filename`. Stats the file for its size and creation timestamp.
/// Returns 1 on success, 0 on NULL db, unknown track, NULL filename, or
/// invalid source metadata. A source metadata error clears the track artwork.
///
/// Mirrors the track-metadata side of `itdb_track_set_thumbnails()` from
/// `itdb_track.c`.  The source remains available for previews and writes.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.  `filename` must be a valid
/// NUL-terminated C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_set_thumbnails_from_file(
    db: *mut RpodlibItunesDb,
    track_id: u32,
    filename: *const c_char,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if filename.is_null() {
            return Some(0);
        }
        // SAFETY: per caller contract.
        let name = unsafe { cstr_to_str(filename) }?;
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        let track = db.tracks.iter_mut().find(|t| t.id == track_id)?;
        Some(if track.set_thumbnails_from_file(name) {
            1
        } else {
            0
        })
    })
}

/// Associate artwork with the track identified by `track_id` using raw image
/// bytes.  Sets `artwork_size` to `len`, `artwork_count = 1`, `has_artwork =
/// 0x01` and captures the current time. Returns 1 on success, 0 on NULL db,
/// unknown track, NULL data, or invalid source metadata.
///
/// Mirrors the track-metadata side of `itdb_track_set_thumbnails_from_data()`
/// from `itdb_track.c`.  The source remains available for previews and writes.
///
/// # Safety
/// `db` must be null or a live pointer from `rpodlib_itunesdb_parse` /
/// `rpodlib_itunesdb_new` and not yet freed.  `data` must point to at least
/// `len` readable bytes, or be NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_set_thumbnails_from_data(
    db: *mut RpodlibItunesDb,
    track_id: u32,
    data: *const u8,
    len: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if data.is_null() {
            return Some(0);
        }
        // SAFETY: caller guarantees `data` valid for `len` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        let track = db.tracks.iter_mut().find(|t| t.id == track_id)?;
        Some(if track.set_thumbnails_from_data(bytes) {
            1
        } else {
            0
        })
    })
}

/// Associate a snapshot of a borrowed GdkPixbuf with a track for previews and writes.
///
/// # Safety
/// db must be null or a live database with exclusive access. pixbuf must be
/// null or a live 8-bit RGB/RGBA GdkPixbuf with stable pixels during the call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_track_set_thumbnails_from_pixbuf(
    db: *mut RpodlibItunesDb,
    track_id: u32,
    pixbuf: *const std::ffi::c_void,
) -> i32 {
    catching_opt(0, || {
        let pixbuf = std::ptr::NonNull::new(pixbuf.cast_mut())?;
        // SAFETY: the C caller supplies exclusive access to a live database.
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        let track = db.tracks.iter_mut().find(|t| t.id == track_id)?;
        let processor = crate::image::GdkThumbnailProcessor::from_environment().ok()?;
        // SAFETY: the C caller supplies a matching GdkPixbuf with stable pixels.
        let thumb = unsafe { processor.snapshot_pixbuf(pixbuf) }.ok()?;
        track.set_pixbuf_thumbnail(thumb).ok()?;
        Some(1)
    })
}

#[cfg(test)]
mod tests_track_thumbnail {
    use super::*;

    #[test]
    fn track_has_thumbnails_new_track_false() {
        let db = Box::into_raw(Box::new(ItunesDb::new())).cast::<RpodlibItunesDb>();
        let track = Box::into_raw(Box::new(Track::new())).cast::<RpodlibOwnedTrack>();
        let track_id = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        let borrowed = unsafe { rpodlib_itunesdb_track_at(db, 0) };
        // Default Track::new() has has_artwork == 0.
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 0);
        unsafe { drop(Box::from_raw(db.cast::<ItunesDb>())) };
        let _ = track_id;
    }

    #[test]
    fn track_remove_thumbnails_clears_fields() {
        let db = Box::into_raw(Box::new(ItunesDb::new())).cast::<RpodlibItunesDb>();
        // Add a track with has_artwork == 0x01.
        let mut t = Track::new();
        t.has_artwork = 0x01;
        t.artwork_size = 1024;
        t.artwork_count = 2;
        t.mhii_link = 42;
        let raw = Box::into_raw(Box::new(t)).cast::<RpodlibOwnedTrack>();
        let track_id = unsafe { rpodlib_itunesdb_add_track(db, raw, 0, -1) };
        assert!(track_id > 0);

        let borrowed = unsafe { rpodlib_itunesdb_track_at(db, 0) };
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 1);

        let rc = unsafe { rpodlib_itunesdb_track_remove_thumbnails(db, track_id) };
        assert_eq!(rc, 1);
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 0);
        // Verify the individual fields via getters.
        assert_eq!(unsafe { rpodlib_track_size(borrowed) }, 0);

        unsafe { drop(Box::from_raw(db.cast::<ItunesDb>())) };
    }

    #[test]
    fn track_thumbnail_source_outlives_db_and_failure_preserves_output() {
        let mut database = ItunesDb::new();
        let mut track = Track::new();
        track.id = 42;
        track.set_thumbnails_from_data(b"pending");
        database.tracks.push(track);
        let db = itunesdb_into_ptr(database);
        let mut out = RpodlibRgb {
            pixels: std::ptr::null_mut(),
            width: 7,
            height: 8,
        };
        unsafe {
            let copy = rpodlib_itunesdb_track_duplicate_thumb(db, 42);
            assert!(!copy.is_null());
            assert!(rpodlib_itunesdb_track_duplicate_thumb(db, 43).is_null());
            assert_eq!(
                rpodlib_itunesdb_track_get_thumbnail(db, 42, -2, 1, &mut out),
                -1
            );
            assert_eq!(
                rpodlib_itunesdb_track_get_thumbnail(db, 43, 1, 1, &mut out),
                0
            );
            assert_eq!(rpodlib_itunesdb_track_remove_thumbnails(db, 42), 1);
            assert_eq!(
                rpodlib_itunesdb_track_get_thumbnail(db, 42, 1, 1, &mut out),
                0
            );
            assert_eq!((out.width, out.height), (7, 8));
            rpodlib_itunesdb_free(db);
            assert_eq!(
                ptr_to_thumb(copy),
                Some(&Thumb::new_from_data(b"pending".to_vec()))
            );
            rpodlib_thumb_free(copy);
        }
    }

    #[test]
    fn track_thumbnail_batch_and_thumbnail_stream_ffi_database_thumbnail_budget() {
        let root = std::env::temp_dir().join(format!(
            "rpodlib-ffi-thumbnail-batch-{}",
            std::process::id()
        ));
        let dir = root.join("iPod_Control/Artwork");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join("iPod_Control/Device")).unwrap();
        std::fs::write(
            root.join("iPod_Control/Device/SysInfo"),
            b"ModelNumStr: MA623\n",
        )
        .unwrap();
        let mut bytes = vec![0; 56 * 56 * 2];
        bytes[..2].copy_from_slice(&0xfc00u16.to_le_bytes());
        std::fs::write(dir.join("F3006_1.ithmb"), bytes).unwrap();
        let mut source = Thumb::ipod_new();
        source.ipod_add_item(crate::IpodThumbItem {
            format_id: 3006,
            size: 56 * 56 * 2,
            filename: ":F3006_1.ithmb".into(),
            width: 1,
            height: 1,
            ..Default::default()
        });
        let mut database = ItunesDb::new();
        database.set_mountpoint(Some(root.clone()));
        database.tracks.push(Track {
            id: 1,
            pending_artwork: Some(source),
            ..Default::default()
        });
        let db = itunesdb_into_ptr(database);
        let request = |track_id, width, height| TrackThumbnailRequest {
            track_id,
            width,
            height,
        };
        let requests = [
            request(1, 2, 2),
            request(99, 1, 1),
            request(1, -2, 1),
            request(1, 2, 2),
            request(99, -2, 1),
            request(1, 0, 0),
        ];
        let mut out: [_; 6] = std::array::from_fn(|_| RpodlibThumbnailResult {
            status: 99,
            rgb: RpodlibRgb {
                pixels: std::ptr::null_mut(),
                width: 7,
                height: 8,
            },
        });
        // SAFETY: db is owned and live, the request and result arrays are
        // valid and disjoint, and the output buffers have not been allocated.
        unsafe {
            let batch = |count, workers, requests, out| {
                rpodlib_itunesdb_track_get_thumbnails(db, requests, count, workers, out)
            };
            assert_eq!(batch(6, 0, requests.as_ptr(), out.as_mut_ptr()), -1);
            assert_eq!(batch(6, 2, std::ptr::null(), out.as_mut_ptr()), -1);
            assert_eq!(batch(6, 2, requests.as_ptr(), std::ptr::null_mut()), -1);
            assert_eq!(
                batch(usize::MAX, 2, requests.as_ptr(), out.as_mut_ptr()),
                -1
            );
            assert_eq!(batch(0, 2, std::ptr::null(), std::ptr::null_mut()), 1);
            assert!(out.iter().all(|r| r.status == 99 && r.rgb.width == 7));
            assert_eq!(batch(6, 3, requests.as_ptr(), out.as_mut_ptr()), 1);
            assert_eq!(out.each_ref().map(|r| r.status), [1, 0, -1, 1, -1, 1]);
            assert_ne!(out[0].rgb.pixels, out[3].rgb.pixels);
            for i in [1, 2, 4] {
                assert!(out[i].rgb.pixels.is_null());
                assert_eq!((out[i].rgb.width, out[i].rgb.height), (0, 0));
            }
            struct Visit {
                seen: Vec<(usize, i32, usize, usize, u8, std::thread::ThreadId)>,
                stop: bool,
            }
            unsafe extern "C" fn receive(
                context: *mut std::ffi::c_void,
                index: usize,
                status: i32,
                pixels: *const u8,
                width: usize,
                height: usize,
            ) -> i32 {
                // SAFETY: the test passes a live unique Visit and the callback
                // borrows the first byte only for a successful non-null RGB.
                let visit = unsafe { &mut *context.cast::<Visit>() };
                let first = if pixels.is_null() {
                    0
                } else {
                    unsafe { *pixels }
                };
                visit.seen.push((
                    index,
                    status,
                    width,
                    height,
                    first,
                    std::thread::current().id(),
                ));
                i32::from(!visit.stop)
            }
            let mut visit = Visit {
                seen: Vec::new(),
                stop: false,
            };
            let context = (&mut visit as *mut Visit).cast();
            let stream = |count, workers, budget, input, callback| {
                rpodlib_itunesdb_stream_track_thumbnails(
                    db, input, count, workers, budget, callback, context,
                )
            };
            assert_eq!(stream(6, 3, 0, requests.as_ptr(), Some(receive)), -1);
            assert_eq!(stream(6, 0, 12, requests.as_ptr(), Some(receive)), -1);
            assert_eq!(stream(6, 3, 12, requests.as_ptr(), None), -1);
            assert_eq!(stream(6, 3, 12, std::ptr::null(), Some(receive)), -1);
            assert_eq!(stream(0, 3, 12, std::ptr::null(), Some(receive)), 1);
            assert!(visit.seen.is_empty());
            // The warm cache has 12-byte previews; a 3-byte budget must
            // reject those while still delivering the native 3-byte result.
            assert_eq!(stream(6, 3, 3, requests.as_ptr(), Some(receive)), 1);
            visit.seen.sort_unstable_by_key(|r| r.0);
            let caller = std::thread::current().id();
            assert!(visit.seen.iter().all(|r| r.5 == caller));
            assert_eq!(
                visit.seen.iter().map(|r| r.1).collect::<Vec<_>>(),
                [-1, 0, -1, -1, -1, 1]
            );
            assert_eq!(
                (visit.seen[5].2, visit.seen[5].3, visit.seen[5].4),
                (1, 1, 248)
            );
            assert!(visit.seen[..5].iter().all(|r| (r.2, r.3, r.4) == (0, 0, 0)));
            visit.seen.clear();
            visit.stop = true;
            assert_eq!(stream(6, 3, 12, requests.as_ptr(), Some(receive)), 0);
            assert_eq!(visit.seen.len(), 1);
            let mut usage = RpodlibThumbnailMemoryUsage {
                limit_bytes: 99,
                active_rgb_bytes: 99,
                cached_bytes: 99,
            };
            assert_eq!(
                rpodlib_itunesdb_get_thumbnail_memory_usage(std::ptr::null(), &mut usage),
                0
            );
            assert_eq!(usage.limit_bytes, 99);
            assert_eq!(
                rpodlib_itunesdb_set_thumbnail_memory_budget(std::ptr::null_mut(), 3),
                0
            );
            let peak = 56 * 56 * 2 + 3;
            rpodlib_itunesdb_clear_artwork_cache(db);
            assert_eq!(rpodlib_itunesdb_set_thumbnail_memory_budget(db, peak - 1), 1);
            visit.seen.clear();
            visit.stop = false;
            assert_eq!(stream(6, 3, 24, requests.as_ptr(), Some(receive)), 1);
            visit.seen.sort_unstable_by_key(|r| r.0);
            assert_eq!(visit.seen.iter().map(|r| r.1).collect::<Vec<_>>(),
                [-1, 0, -1, -1, -1, -1]);
            assert_eq!(rpodlib_itunesdb_set_thumbnail_memory_budget(db, peak), 1);
            assert_eq!(
                rpodlib_itunesdb_get_thumbnail_memory_usage(db, &mut usage),
                1
            );
            assert_eq!(usage.limit_bytes, peak);
            assert_eq!(usage.active_rgb_bytes, 0);
            assert!(usage.cached_bytes <= peak);
            visit.seen.clear();
            visit.stop = false;
            assert_eq!(stream(6, 3, 3, requests.as_ptr(), Some(receive)), 1);
            visit.seen.sort_unstable_by_key(|r| r.0);
            assert_eq!(
                visit.seen.iter().map(|r| r.1).collect::<Vec<_>>(),
                [-1, 0, -1, -1, -1, 1]
            );
            assert_eq!(rpodlib_itunesdb_set_thumbnail_memory_budget(db, 512), 1);
            visit.seen.clear();
            assert_eq!(stream(6, 3, 3, requests.as_ptr(), Some(receive)), 1);
            visit.seen.sort_unstable_by_key(|r| r.0);
            assert_eq!(
                visit.seen.iter().map(|r| r.1).collect::<Vec<_>>(),
                [-1, 0, -1, -1, -1, 1]
            );
            assert_eq!(rpodlib_itunesdb_set_thumbnail_memory_budget(db, 0), 1);
            assert_eq!(
                rpodlib_itunesdb_get_thumbnail_memory_usage(db, &mut usage),
                1
            );
            assert_eq!(usage.limit_bytes, 0);
            rpodlib_itunesdb_free(db);
            // The buffers are independent of each other and of the database.
            for i in [0, 3] {
                assert_eq!((out[i].rgb.width, out[i].rgb.height), (2, 2));
                assert_eq!(
                    std::slice::from_raw_parts(out[i].rgb.pixels, 12),
                    [248, 0, 0].repeat(4)
                );
            }
            *out[0].rgb.pixels = 0;
            assert_eq!(*out[3].rgb.pixels, 248);
            assert_eq!(
                std::slice::from_raw_parts(out[5].rgb.pixels, 3),
                [248, 0, 0]
            );
            for result in &mut out {
                rpodlib_rgb_free(&mut result.rgb);
                assert!(result.rgb.pixels.is_null());
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn track_thumbnail_null_guards() {
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(std::ptr::null()) }, 0);
        assert_eq!(rpodlib_track_artwork_id(std::ptr::null()), 0);
        assert_eq!(
            unsafe { rpodlib_itunesdb_set_uyvy_logical_size(std::ptr::null_mut(), 1, 3, 3) },
            0
        );
        let db = std::ptr::null_mut::<RpodlibItunesDb>();
        assert_eq!(
            unsafe { rpodlib_itunesdb_track_remove_thumbnails(db, 1) },
            0
        );
    }

    #[test]
    fn track_set_thumbnails_from_data_roundtrip() {
        let db = Box::into_raw(Box::new(ItunesDb::new())).cast::<RpodlibItunesDb>();
        let track = Box::into_raw(Box::new(Track::new())).cast::<RpodlibOwnedTrack>();
        let track_id = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };
        assert!(track_id > 0);

        let borrowed = unsafe { rpodlib_itunesdb_track_at(db, 0) };
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 0);

        let data = vec![0u8; 512];
        let rc = unsafe {
            rpodlib_itunesdb_track_set_thumbnails_from_data(db, track_id, data.as_ptr(), 512)
        };
        assert_eq!(rc, 1);
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 1);
        // artwork_size and artwork_count verified by itunesdb unit tests;
        // verify remove round-trip to confirm mutation happened.
        let remove_rc = unsafe { rpodlib_itunesdb_track_remove_thumbnails(db, track_id) };
        assert_eq!(remove_rc, 1);
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 0);

        unsafe { drop(Box::from_raw(db.cast::<ItunesDb>())) };
    }

    #[test]
    fn track_set_thumbnails_from_file_existing() {
        let path =
            std::env::temp_dir().join(format!("rpodlib-ffi-thumb-test-{}.jpg", std::process::id()));
        std::fs::write(&path, b"imgdata123").unwrap();

        let db = Box::into_raw(Box::new(ItunesDb::new())).cast::<RpodlibItunesDb>();
        let track = Box::into_raw(Box::new(Track::new())).cast::<RpodlibOwnedTrack>();
        let track_id = unsafe { rpodlib_itunesdb_add_track(db, track, 0, -1) };

        let fname = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let rc = unsafe {
            rpodlib_itunesdb_track_set_thumbnails_from_file(db, track_id, fname.as_ptr())
        };
        assert_eq!(rc, 1);

        let borrowed = unsafe { rpodlib_itunesdb_track_at(db, 0) };
        assert_eq!(unsafe { rpodlib_track_has_thumbnails(borrowed) }, 1);

        std::fs::remove_file(&path).unwrap();
        unsafe { drop(Box::from_raw(db.cast::<ItunesDb>())) };
    }

    #[test]
    fn track_set_thumbnails_null_guards() {
        let db = std::ptr::null_mut::<RpodlibItunesDb>();
        let fname = std::ffi::CString::new("/tmp/x").unwrap();
        assert_eq!(
            unsafe { rpodlib_itunesdb_track_set_thumbnails_from_file(db, 1, fname.as_ptr()) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_itunesdb_track_set_thumbnails_from_data(db, 1, [0u8].as_ptr(), 1) },
            0
        );
        // NULL filename
        let db2 = Box::into_raw(Box::new(ItunesDb::new())).cast::<RpodlibItunesDb>();
        assert_eq!(
            unsafe { rpodlib_itunesdb_track_set_thumbnails_from_file(db2, 999, std::ptr::null()) },
            0
        );
        unsafe { drop(Box::from_raw(db2.cast::<ItunesDb>())) };
    }
}

// ---------------------------------------------------------------------------
// PhotoDB opaque handle types and helpers
// ---------------------------------------------------------------------------

/// Opaque handle for a PhotoDB record.
///
/// Owns the [`PhotoDb`] allocation.
/// Created by [`rpodlib_photodb_new`], [`rpodlib_photodb_create`], or
/// [`rpodlib_parse_photo_db`]; freed by [`rpodlib_photodb_free`].
#[repr(C)]
pub struct RpodlibPhotoDb {
    _opaque: [u8; 0],
}

/// Owned snapshot of retained PhotoDB or SysInfo recovery entries.
#[repr(C)]
pub struct RpodlibPhotoDbRecoveryEntries {
    _opaque: [u8; 0],
}

// Keep weak lineage for photos held by detached C ABI albums. PhotoDB writes
// replace Arc snapshots, while libgpod leaves photo identities stable.
struct FfiPhotoDb {
    db: PhotoDb,
    identity: Arc<()>,
    aliases: std::collections::HashMap<usize, (std::sync::Weak<Artwork>, std::sync::Weak<Artwork>)>,
    pending_sysinfo: crate::photodb::PhotoDbSysInfoQueue,
    last_write_error: Option<String>,
}

impl FfiPhotoDb {
    fn write_status(&mut self) -> std::ffi::c_int {
        if self.pending_sysinfo.is_pending() {
            self.last_write_error = None;
            let before = self.db.photos.clone();
            let result = self
                .pending_sysinfo
                .write_to_mountpoint(&mut self.db, &mut []);
            self.record_write(&before);
            return self.device_write_result(result);
        }
        self.last_write_error = None;
        let before = self.db.photos.clone();
        let result = self.db.write_to_mountpoint_with_status();
        // A cleanup error can be returned after the database was installed.
        self.record_write(&before);
        match result {
            Ok(crate::photodb::PhotoDbWriteStatus::Complete) => 1,
            Ok(crate::photodb::PhotoDbWriteStatus::CommittedWithCleanupError(error)) => {
                self.last_write_error = Some(error.to_string());
                2
            }
            Err(error) => {
                self.last_write_error = Some(error.to_string());
                0
            }
        }
    }

    fn write_with_sysinfo_status(&mut self, info: &FlatSysInfo) -> std::ffi::c_int {
        self.last_write_error = None;
        let before = self.db.photos.clone();
        let result = self.db.write_to_mountpoint_with_sysinfo_and_status(info);
        self.record_write(&before);
        self.device_write_result(result)
    }

    fn device_write_result(
        &mut self,
        result: crate::Result<crate::photodb::PhotoDbDeviceWriteStatus>,
    ) -> std::ffi::c_int {
        match result {
            Err(error) => {
                self.last_write_error = Some(error.to_string());
                0
            }
            Ok(status) => {
                let cleanup = match status.database {
                    crate::photodb::PhotoDbWriteStatus::Complete => None,
                    crate::photodb::PhotoDbWriteStatus::CommittedWithCleanupError(error) => {
                        Some(error)
                    }
                };
                let code = match (cleanup.is_some(), status.sysinfo_error.is_some()) {
                    (false, false) => 1,
                    (true, false) => 2,
                    (false, true) => 3,
                    (true, true) => 4,
                };
                let mut messages = Vec::new();
                if let Some(error) = cleanup {
                    messages.push(format!("PhotoDB cleanup: {error}"));
                }
                if let Some(error) = status.sysinfo_error {
                    messages.push(format!("SysInfo: {error}"));
                }
                if !messages.is_empty() {
                    self.last_write_error = Some(messages.join("; "));
                }
                code
            }
        }
    }

    fn record_write(&mut self, before: &[Arc<Artwork>]) {
        if !self.aliases.is_empty() {
            let updates: std::collections::HashMap<usize, std::sync::Weak<Artwork>> = before
                .iter()
                .zip(&self.db.photos)
                .filter(|(old, new)| !Arc::ptr_eq(old, new))
                .map(|(old, new)| (Arc::as_ptr(old) as usize, Arc::downgrade(new)))
                .collect();
            self.aliases.retain(|_, (origin, current)| {
                origin.strong_count() != 0 && current.strong_count() != 0
            });
            for (_, current) in self.aliases.values_mut() {
                if let Some(next) = updates.get(&(current.as_ptr() as usize)) {
                    *current = next.clone();
                }
            }
        }
        for (old, new) in before.iter().zip(&self.db.photos) {
            // `before` itself holds one strong reference. More than one means
            // a detached album or another owner can still hold this snapshot.
            if !Arc::ptr_eq(old, new) && Arc::strong_count(old) > 1 {
                self.aliases.insert(
                    Arc::as_ptr(old) as usize,
                    (Arc::downgrade(old), Arc::downgrade(new)),
                );
            }
        }
    }

    fn resolve_album_member(
        &self,
        member: &Arc<Artwork>,
        live: &std::collections::HashSet<*const Artwork>,
    ) -> Option<Arc<Artwork>> {
        if live.contains(&Arc::as_ptr(member)) {
            return Some(Arc::clone(member));
        }
        let (origin, current) = self.aliases.get(&(Arc::as_ptr(member) as usize))?;
        if origin.as_ptr() != Arc::as_ptr(member) {
            return None;
        }
        let photo = current.upgrade()?;
        live.contains(&Arc::as_ptr(&photo)).then_some(photo)
    }

    fn resolve_album_members(&self, album: &PhotoAlbum) -> Option<Vec<Arc<Artwork>>> {
        if album.members.is_empty() {
            return Some(Vec::new());
        }
        let live: std::collections::HashSet<_> = self.db.photos.iter().map(Arc::as_ptr).collect();
        album
            .members
            .iter()
            .map(|member| self.resolve_album_member(member, &live))
            .collect()
    }
}

fn photodb_into_ptr(db: PhotoDb) -> *mut RpodlibPhotoDb {
    Box::into_raw(Box::new(FfiPhotoDb {
        db,
        identity: Arc::new(()),
        aliases: Default::default(),
        pending_sysinfo: Default::default(),
        last_write_error: None,
    }))
    .cast()
}

/// # Safety
/// `ptr` must be null or have been produced by `photodb_into_ptr` and not yet freed.
unsafe fn ptr_to_photodb<'a>(ptr: *const RpodlibPhotoDb) -> Option<&'a PhotoDb> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null pointers originate from Box::into_raw(Box::new(FfiPhotoDb)).
    Some(&unsafe { &*ptr.cast::<FfiPhotoDb>() }.db)
}

/// # Safety
/// `ptr` must be null or have been produced by `photodb_into_ptr` and not yet freed.
unsafe fn ptr_to_ffi_photodb_mut<'a>(ptr: *mut RpodlibPhotoDb) -> Option<&'a mut FfiPhotoDb> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the caller guarantees exclusive access to a live FfiPhotoDb.
    Some(unsafe { &mut *ptr.cast::<FfiPhotoDb>() })
}

/// # Safety
/// `ptr` must be null or have been produced by `photodb_into_ptr` and not yet freed.
unsafe fn ptr_to_photodb_mut<'a>(ptr: *mut RpodlibPhotoDb) -> Option<&'a mut PhotoDb> {
    // SAFETY: forwarded from this function's caller.
    Some(&mut unsafe { ptr_to_ffi_photodb_mut(ptr) }?.db)
}

/// Opaque borrowed handle for a PhotoAlbum inside a [`RpodlibPhotoDb`].
///
/// The lifetime is bounded by the owning `RpodlibPhotoDb`.  Do **not** free
/// this pointer; it is invalidated when the PhotoDb is mutated or freed.
#[repr(C)]
pub struct RpodlibPhotoAlbum {
    _opaque: [u8; 0],
}

fn album_to_ptr(album: &PhotoAlbum) -> *const RpodlibPhotoAlbum {
    (album as *const PhotoAlbum).cast()
}

/// # Safety
/// `ptr` must be null or a pointer to a `PhotoAlbum` inside a live `RpodlibPhotoDb`.
unsafe fn ptr_to_album<'a>(ptr: *const RpodlibPhotoAlbum) -> Option<&'a PhotoAlbum> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the pointer was produced by `album_to_ptr`, which casts a
    // `&PhotoAlbum` from inside a live `RpodlibPhotoDb`.
    Some(unsafe { &*ptr.cast::<PhotoAlbum>() })
}

// ---------------------------------------------------------------------------
// PhotoDB lifecycle
// ---------------------------------------------------------------------------

/// Create an empty PhotoDB with no mountpoint.
///
/// Mirrors `itdb_photodb_new()`.
/// Free with [`rpodlib_photodb_free`].
#[no_mangle]
pub extern "C" fn rpodlib_photodb_new() -> *mut RpodlibPhotoDb {
    catching_opt(std::ptr::null_mut(), || {
        Some(photodb_into_ptr(PhotoDb::new()))
    })
}

/// Create a PhotoDB pre-populated with a "Photo Library" master album.
///
/// `mountpoint` may be NULL (produces a PhotoDB without a stored path).
///
/// Mirrors `itdb_photodb_create()`.
/// Free with [`rpodlib_photodb_free`].
///
/// # Safety
/// `mountpoint` must be a valid NUL-terminated C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_create(mountpoint: *const c_char) -> *mut RpodlibPhotoDb {
    catching_opt(std::ptr::null_mut(), || {
        let mp = unsafe { cstr_to_str(mountpoint) }.map(PathBuf::from);
        Some(photodb_into_ptr(PhotoDb::create(mp)))
    })
}

/// Attach or clear the mountpoint for an existing PhotoDB. Returns 1 on
/// success, or 0 for an invalid handle or non-UTF-8 path. Existing byte order,
/// detached-album identity, and queued SysInfo are preserved. No files are read.
/// Pending photo source times are converted for the destination on commit.
///
/// # Safety
/// `db` must be null or a valid uniquely borrowed handle; `mountpoint` must be
/// null or a valid NUL-terminated string for the duration of this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_set_mountpoint(
    db: *mut RpodlibPhotoDb,
    mountpoint: *const c_char,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller provides a uniquely borrowed handle or null.
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let path = if mountpoint.is_null() {
            None
        } else {
            // SAFETY: the caller provides a NUL-terminated string.
            Some(PathBuf::from(unsafe { cstr_to_str(mountpoint) }?))
        };
        db.mountpoint = path;
        Some(1)
    })
}

/// Return an owned UTF-8 copy of the mountpoint, or null when unset or invalid.
/// Free a returned string with `rpodlib_string_free`.
///
/// # Safety
/// `db` must be null or a live PhotoDB handle with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_get_mountpoint(db: *const RpodlibPhotoDb) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: the caller provides a live handle or null.
        let db = unsafe { ptr_to_photodb(db) }?;
        CString::new(db.mountpoint.as_ref()?.to_str()?)
            .ok()
            .map(CString::into_raw)
    })
}

/// Free a PhotoDB handle.  NULL is a no-op.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_free(db: *mut RpodlibPhotoDb) {
    if !db.is_null() {
        // SAFETY: `db` was produced by `photodb_into_ptr` (Box::into_raw).
        drop(unsafe { Box::from_raw(db.cast::<FfiPhotoDb>()) });
    }
}

// ---------------------------------------------------------------------------
// PhotoDB binary parse / serialize
// ---------------------------------------------------------------------------

/// Parse a PhotoDB binary blob.
///
/// `data` must point to `len` bytes of a valid PhotoDB binary (starting with
/// the `mhfd` magic).
///
/// Returns a new owned handle on success, NULL on parse error or NULL input.
/// Free with [`rpodlib_photodb_free`].
///
/// Mirrors `itdb_photodb_parse()` for a binary blob; mountpoint discovery is
/// available through [`rpodlib_photodb_parse_from_mountpoint`].
///
/// # Safety
/// `data` must point to at least `len` readable bytes, or be NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_parse_photo_db(
    data: *const u8,
    len: usize,
) -> *mut RpodlibPhotoDb {
    catching_opt(std::ptr::null_mut(), || {
        let bytes = unsafe { bytes_from_raw(data, len) }?;
        parse_photo_db(bytes).ok().map(photodb_into_ptr)
    })
}

/// Parse a PhotoDB from a mounted device. Returns null on failure.
///
/// # Safety
/// `mountpoint` must be null or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_parse_from_mountpoint(
    mountpoint: *const c_char,
) -> *mut RpodlibPhotoDb {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: the caller provides a valid C string or null.
        let path = unsafe { cstr_to_str(mountpoint) }?;
        PhotoDb::parse_from_mountpoint(path)
            .ok()
            .map(photodb_into_ptr)
    })
}

/// Write a PhotoDB with existing on-device thumbnails and refresh its IDs.
/// Returns 1 on success or 0 on invalid input or failure.
///
/// # Safety
/// `db` must be null or a valid uniquely borrowed PhotoDB handle. Borrowed
/// pointers can become invalid even when this returns 0: the database may
/// have committed before a later cleanup error.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_write_to_mountpoint(
    db: *mut RpodlibPhotoDb,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees a valid unique handle or null.
        let handle = unsafe { ptr_to_ffi_photodb_mut(db) }?;
        Some(i32::from(handle.write_status() == 1))
    })
}

/// Write a PhotoDB and report whether cleanup failed after commit.
/// Returns 1 for complete success, 2 for committed with cleanup failure, and
/// 0 for other failures (including an uncertain rollback).
///
/// # Safety
/// `db` must be null or a valid uniquely borrowed PhotoDB handle. Borrowed
/// photo and album pointers may become invalid for any return value.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_write_to_mountpoint_status(
    db: *mut RpodlibPhotoDb,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees a valid unique handle or null.
        let handle = unsafe { ptr_to_ffi_photodb_mut(db) }?;
        Some(handle.write_status())
    })
}

/// Return an owned snapshot of retained recovery entries, or null on error.
/// The snapshot remains valid independently of later PhotoDB writes.
///
/// # Safety
/// `db` must be null or a live PhotoDB handle with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entries(
    db: *const RpodlibPhotoDb,
) -> *mut RpodlibPhotoDbRecoveryEntries {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: the caller provides a live handle or null.
        let db = unsafe { ptr_to_photodb(db) }?;
        let entries = db.pending_recovery_entries().ok()?;
        Some(Box::into_raw(Box::new(entries)).cast())
    })
}

/// Count entries in an owned recovery snapshot. Returns zero for null.
///
/// # Safety
/// `entries` must be null or a live snapshot returned by this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entries_count(
    entries: *const RpodlibPhotoDbRecoveryEntries,
) -> usize {
    catching_opt(0, || {
        if entries.is_null() {
            return None;
        }
        // SAFETY: snapshots are boxed vectors created by the function above.
        let entries = unsafe { &*entries.cast::<Vec<crate::photodb::PhotoDbRecoveryEntry>>() };
        Some(entries.len())
    })
}

/// Return 1 for a PhotoDB entry, 2 for a SysInfo entry, or 0 on error.
///
/// # Safety
/// `entries` must be null or a live snapshot returned by this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entry_kind(
    entries: *const RpodlibPhotoDbRecoveryEntries,
    index: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if entries.is_null() {
            return None;
        }
        // SAFETY: snapshots are boxed vectors created by this library.
        let entries = unsafe { &*entries.cast::<Vec<crate::photodb::PhotoDbRecoveryEntry>>() };
        Some(match entries.get(index)?.kind {
            crate::photodb::PhotoDbRecoveryKind::PhotoDatabase => 1,
            crate::photodb::PhotoDbRecoveryKind::SysInfo => 2,
        })
    })
}

/// Return the file type observed at snapshot time, without following links.
/// Returns 1 for a directory, 2 for a regular file, 3 for a symlink, 4 for
/// another type, or 0 for an invalid argument.
///
/// # Safety
/// `entries` must be null or a live snapshot returned by this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entry_file_type(
    entries: *const RpodlibPhotoDbRecoveryEntries,
    index: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if entries.is_null() {
            return None;
        }
        // SAFETY: snapshots are boxed vectors created by this library.
        let entries = unsafe { &*entries.cast::<Vec<crate::photodb::PhotoDbRecoveryEntry>>() };
        Some(match entries.get(index)?.file_type {
            crate::photodb::PhotoDbRecoveryFileType::Directory => 1,
            crate::photodb::PhotoDbRecoveryFileType::RegularFile => 2,
            crate::photodb::PhotoDbRecoveryFileType::Symlink => 3,
            crate::photodb::PhotoDbRecoveryFileType::Other => 4,
        })
    })
}

/// Return an owned UTF-8 path, or null for an invalid index or non-UTF-8 path.
/// Free a non-null result with `rpodlib_string_free`.
///
/// # Safety
/// `entries` must be null or a live snapshot returned by this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entry_path(
    entries: *const RpodlibPhotoDbRecoveryEntries,
    index: usize,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        if entries.is_null() {
            return None;
        }
        // SAFETY: snapshots are boxed vectors created by this library.
        let entries = unsafe { &*entries.cast::<Vec<crate::photodb::PhotoDbRecoveryEntry>>() };
        CString::new(entries.get(index)?.path.to_str()?)
            .ok()
            .map(CString::into_raw)
    })
}

/// Read a recovery note into an owned byte buffer. Returns 2 when present,
/// 1 when absent, and 0 on invalid input or read failure. Free a returned
/// buffer with `rpodlib_photodb_bytes_free`. See the C header for constraints.
///
/// # Safety
/// `entries` must be null or a live snapshot. `out_data` and `out_len` must be
/// valid, non-overlapping writable pointers that do not alias the snapshot.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entry_read_note(
    entries: *const RpodlibPhotoDbRecoveryEntries,
    index: usize,
    out_data: *mut *mut u8,
    out_len: *mut usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: every non-null output is writable and the outputs do not overlap.
        unsafe {
            if !out_data.is_null() {
                *out_data = std::ptr::null_mut();
            }
            if !out_len.is_null() {
                *out_len = 0;
            }
        }
        if out_data.is_null() || out_len.is_null() || entries.is_null() {
            return None;
        }
        // SAFETY: snapshots are boxed vectors created by this library.
        let entries = unsafe { &*entries.cast::<Vec<crate::photodb::PhotoDbRecoveryEntry>>() };
        match entries.get(index)?.read_note().ok()? {
            None => Some(1),
            Some(bytes) => {
                let mut bytes = bytes.into_boxed_slice();
                let len = bytes.len();
                let data = bytes.as_mut_ptr();
                std::mem::forget(bytes);
                // SAFETY: the caller provides valid non-overlapping writable outputs.
                unsafe {
                    *out_data = data;
                    *out_len = len;
                }
                Some(2)
            }
        }
    })
}

/// Classify the ending of raw recovery-note bytes. Returns 0 on invalid input,
/// 1 for no end marker, 2 for the end marker, and 3 for truncation followed
/// by the end marker. This does not validate the contents or retained files.
///
/// # Safety
/// `data` must point to `len` readable bytes, or be null when `len` is zero.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_note_ending(
    data: *const u8,
    len: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller provides readable bytes or a null empty input.
        let note = unsafe { bytes_from_raw(data, len) }?;
        Some(
            match crate::photodb::PhotoDbRecoveryNoteEnding::classify(note) {
                crate::photodb::PhotoDbRecoveryNoteEnding::NoEndMarker => 1,
                crate::photodb::PhotoDbRecoveryNoteEnding::EndMarker => 2,
                crate::photodb::PhotoDbRecoveryNoteEnding::Truncated => 3,
            },
        )
    })
}

/// Free an owned recovery snapshot. Null is a no-op./// Free an owned recovery snapshot. Null is a no-op.
///
/// # Safety
/// `entries` must be null or an unfreed snapshot returned by this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_recovery_entries_free(
    entries: *mut RpodlibPhotoDbRecoveryEntries,
) {
    if !entries.is_null() {
        // SAFETY: the pointer was created from a boxed vector and is freed once.
        drop(unsafe { Box::from_raw(entries.cast::<Vec<crate::photodb::PhotoDbRecoveryEntry>>()) });
    }
}

/// Queue a copy of changed device information for the next ordinary PhotoDB
/// write. Passing a null `info` clears the pending copy. Returns 1 on success.
/// The copy remains pending until SysInfo installation is confirmed, even if
/// the database has already committed.
///
/// # Safety
/// `db` must be a live uniquely borrowed PhotoDB handle or null. `info` must
/// be null or a live FlatSysInfo handle with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_set_pending_sysinfo(
    db: *mut RpodlibPhotoDb,
    info: *const RpodlibFlatSysInfo,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees valid handles or null.
        let handle = unsafe { ptr_to_ffi_photodb_mut(db) }?;
        let info = if info.is_null() {
            None
        } else {
            Some(unsafe { ptr_to_flat_sysinfo(info) }?)
        };
        handle.pending_sysinfo.set(info);
        Some(1)
    })
}

/// Returns 1 if changed SysInfo is queued, otherwise 0.
///
/// # Safety
/// `db` must be null or a live PhotoDB handle with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_has_pending_sysinfo(
    db: *const RpodlibPhotoDb,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if db.is_null() {
            return None;
        }
        // SAFETY: the caller provides a live handle with shared access.
        let handle = unsafe { &*db.cast::<FfiPhotoDb>() };
        Some(i32::from(handle.pending_sysinfo.is_pending()))
    })
}

/// Write with explicitly changed device information and separate commit status.
/// Returns 0 on database failure, 1 on complete success, 2 on PhotoDB cleanup
/// failure, 3 on SysInfo failure, or 4 when both post-commit steps failed.
/// The PhotoDB has committed for results 1 through 4.
///
/// # Safety
/// `db` must be a live uniquely borrowed PhotoDB handle and `info` a live
/// FlatSysInfo handle with shared access, or either may be null.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_write_with_sysinfo_status(
    db: *mut RpodlibPhotoDb,
    info: *const RpodlibFlatSysInfo,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees valid handles or null.
        let handle = unsafe { ptr_to_ffi_photodb_mut(db) }?;
        let Some(info) = (unsafe { ptr_to_flat_sysinfo(info) }) else {
            handle.last_write_error = Some("SysInfo handle is null".into());
            return Some(0);
        };
        Some(handle.write_with_sysinfo_status(info))
    })
}

/// Return an owned copy of the most recent write error, or NULL if the last
/// write succeeded, no write has run, the handle is NULL, or allocation fails.
/// Free a non-NULL result with [`rpodlib_string_free`].
///
/// # Safety
/// `db` must be null or a live PhotoDB handle with shared access.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_last_write_error(
    db: *const RpodlibPhotoDb,
) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        if db.is_null() {
            return None;
        }
        // SAFETY: the caller provides a live handle with shared access.
        let handle = unsafe { &*db.cast::<FfiPhotoDb>() };
        let message = handle.last_write_error.as_ref()?.replace('\0', "\\0");
        CString::new(message).ok().map(CString::into_raw)
    })
}

/// Set PhotoDB byte order: 0 is little-endian and 1 is big-endian.
/// Returns 1 on success or 0 on invalid input.
///
/// # Safety
/// `db` must be null or a valid uniquely borrowed PhotoDB handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_set_byte_order(
    db: *mut RpodlibPhotoDb,
    order: std::ffi::c_int,
) -> std::ffi::c_int {
    catching_opt(0, || {
        // SAFETY: the caller guarantees a valid unique handle or null.
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        db.byte_order = match order {
            0 => crate::image::ByteOrder::Little,
            1 => crate::image::ByteOrder::Big,
            _ => return None,
        };
        Some(1)
    })
}

/// Add a pending file-backed photo and return its index, or SIZE_MAX on error.
///
/// # Safety
/// `db` must be a valid uniquely borrowed handle or null; `filename` must be
/// null or a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_add_photo_from_file(
    db: *mut RpodlibPhotoDb,
    filename: *const c_char,
    position: i32,
    rotation: u32,
) -> usize {
    catching_opt(usize::MAX, || {
        // SAFETY: the caller provides a unique handle and a valid C string or null.
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let filename = unsafe { cstr_to_str(filename) }?;
        let mut thumb = Thumb::new_from_file(filename);
        thumb.set_rotation(rotation);
        db.add_pending_photo(thumb, position).ok()
    })
}

/// Add a pending memory-backed photo and return its index, or SIZE_MAX on error.
///
/// # Safety
/// `db` must be a valid uniquely borrowed handle or null; `data` must point to
/// `len` readable bytes or be null.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_add_photo_from_data(
    db: *mut RpodlibPhotoDb,
    data: *const u8,
    len: usize,
    position: i32,
    rotation: u32,
) -> usize {
    catching_opt(usize::MAX, || {
        // SAFETY: the caller supplies a unique handle and readable bytes or null.
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let data = unsafe { bytes_from_raw(data, len) }?;
        let mut thumb = Thumb::new_from_data(data);
        thumb.set_rotation(rotation);
        db.add_pending_photo(thumb, position).ok()
    })
}

/// Add a pending pixbuf-backed photo and return its index, or SIZE_MAX on error.
///
/// # Safety
/// db must be null or a live database with unique access. pixbuf must be
/// null or a live 8-bit RGB/RGBA GdkPixbuf with stable pixels during the call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_add_photo_from_pixbuf(
    db: *mut RpodlibPhotoDb,
    pixbuf: *const std::ffi::c_void,
    position: i32,
    rotation: u32,
) -> usize {
    catching_opt(usize::MAX, || {
        let pixbuf = std::ptr::NonNull::new(pixbuf.cast_mut())?;
        // SAFETY: the C caller supplies unique access to a live DB or null.
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let processor = crate::image::GdkThumbnailProcessor::from_environment().ok()?;
        // SAFETY: the C caller provides a matching pixbuf with stable pixels.
        let mut thumb = unsafe { processor.snapshot_pixbuf(pixbuf) }.ok()?;
        thumb.set_rotation(rotation);
        db.add_pending_photo(thumb, position).ok()
    })
}
/// Serialize a PhotoDB to a binary blob.
///
/// On success writes the number of bytes to `*out_len` and returns a
/// heap-allocated buffer.  Free the buffer with [`rpodlib_photodb_bytes_free`].
///
/// Returns NULL on NULL input or serialization error.
///
/// Mirrors `itdb_photodb_write()` (binary path only).
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet
/// freed.  `out_len` must be a valid writable pointer or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_serialize_photo_db(
    db: *const RpodlibPhotoDb,
    out_len: *mut usize,
) -> *mut u8 {
    catching_opt(std::ptr::null_mut(), || {
        let db = unsafe { ptr_to_photodb(db) }?;
        if out_len.is_null() {
            return None;
        }
        let bytes = serialize_photo_db(db).ok()?;
        let len = bytes.len();
        let mut boxed = bytes.into_boxed_slice();
        let ptr = boxed.as_mut_ptr();
        std::mem::forget(boxed);
        // SAFETY: `out_len` is non-null (checked above).
        unsafe { *out_len = len };
        Some(ptr)
    })
}

/// Free a byte buffer returned by [`rpodlib_serialize_photo_db`].
///
/// `len` must match the value written to `*out_len` by `rpodlib_serialize_photo_db`.
/// NULL is a no-op.
///
/// # Safety
/// `ptr` must be null or a pointer returned by `rpodlib_serialize_photo_db`
/// with the corresponding `len` value.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_bytes_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: `ptr` was produced by `rpodlib_serialize_photo_db` via
    // `Box::into_raw(bytes.into_boxed_slice())`.
    let slice = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
    drop(unsafe { Box::from_raw(slice) });
}

// ---------------------------------------------------------------------------
// PhotoDB field accessors
// ---------------------------------------------------------------------------

/// Return the number of photos in the PhotoDB.  Returns 0 on NULL.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_photo_count(db: *const RpodlibPhotoDb) -> usize {
    catching_opt(0usize, || Some(unsafe { ptr_to_photodb(db) }?.photos.len()))
}

/// Return a borrowed pointer to the photo at `idx`, or NULL if out of bounds or
/// on NULL input.  The pointer is valid until the PhotoDb is mutated or freed.
///
/// Do **not** free this pointer with [`rpodlib_artwork_free`].
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_photo_at(
    db: *const RpodlibPhotoDb,
    idx: usize,
) -> *const RpodlibArtwork {
    catching_opt(std::ptr::null(), || {
        let db = unsafe { ptr_to_photodb(db) }?;
        let arc = db.photos.get(idx)?;
        // Return a raw pointer into the Arc's allocation.
        Some(Arc::as_ptr(arc) as *const RpodlibArtwork)
    })
}

/// Return the maximum photo/album ID in the PhotoDB.  Returns 0 on NULL.
///
/// Mirrors `itdb_get_max_photo_id()`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_max_photo_id(db: *const RpodlibPhotoDb) -> i32 {
    catching_opt(0i32, || Some(unsafe { ptr_to_photodb(db) }?.max_photo_id()))
}

// ---------------------------------------------------------------------------
// PhotoDB album operations
// ---------------------------------------------------------------------------

/// Return the number of albums in the PhotoDB.  Returns 0 on NULL.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_album_count(db: *const RpodlibPhotoDb) -> usize {
    catching_opt(0usize, || {
        Some(unsafe { ptr_to_photodb(db) }?.photo_albums.len())
    })
}

/// Return a borrowed pointer to the album at `idx`, or NULL if out of bounds or
/// on NULL input.  The pointer is valid until the PhotoDb is mutated or freed.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_album_at(
    db: *const RpodlibPhotoDb,
    idx: usize,
) -> *const RpodlibPhotoAlbum {
    catching_opt(std::ptr::null(), || {
        let db = unsafe { ptr_to_photodb(db) }?;
        db.photo_albums.get(idx).map(album_to_ptr)
    })
}

/// Find the first album whose name matches `name`, or the master album (index 0)
/// when `name` is NULL.  Returns a borrowed pointer or NULL when not found.
///
/// Mirrors `itdb_photodb_photoalbum_by_name()`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
/// `name` must be a valid NUL-terminated C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_album_by_name(
    db: *const RpodlibPhotoDb,
    name: *const c_char,
) -> *const RpodlibPhotoAlbum {
    catching_opt(std::ptr::null(), || {
        let db = unsafe { ptr_to_photodb(db) }?;
        let name_str = unsafe { cstr_to_str(name) };
        let idx = db.album_by_name(name_str)?;
        db.photo_albums.get(idx).map(album_to_ptr)
    })
}

/// Create a new album named `name` and insert it at position `pos` (use -1
/// to append).  Returns the index of the new album, or `usize::MAX` on error.
///
/// Mirrors `itdb_photodb_photoalbum_create()`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
/// `name` must be a valid NUL-terminated C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_create_album(
    db: *mut RpodlibPhotoDb,
    name: *const c_char,
    pos: i32,
) -> usize {
    catching_opt(usize::MAX, || {
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let name_str = unsafe { cstr_to_str(name) }.unwrap_or("");
        Some(db.create_album(name_str, pos))
    })
}

/// Remove the album at `album_idx`.  When `remove_pics` is non-zero the photos
/// that are members of that album (and no other album) are removed from the
/// master photo list as well.  Returns 1 on success, 0 on error.
///
/// Mirrors `itdb_photodb_photoalbum_remove()`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_remove_album(
    db: *mut RpodlibPhotoDb,
    album_idx: usize,
    remove_pics: std::ffi::c_int,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        if album_idx >= db.photo_albums.len() {
            return None;
        }
        db.remove_album(album_idx, remove_pics != 0);
        Some(1)
    })
}

/// Add the photo at `photo_idx` (in `db.photos`) to the album at `album_idx`
/// at position `pos` (use -1 to append).  Returns 1 on success, 0 on error.
///
/// Mirrors `itdb_photodb_photoalbum_add_photo()`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_album_add_photo(
    db: *mut RpodlibPhotoDb,
    album_idx: usize,
    photo_idx: usize,
    pos: i32,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let photo = Arc::clone(db.photos.get(photo_idx)?);
        if album_idx >= db.photo_albums.len() {
            return None;
        }
        db.album_add_photo(album_idx, photo, pos);
        Some(1)
    })
}

/// Remove the photo at `photo_idx` (in `db.photos`) from the album at
/// `album_idx`.  When `album_idx` equals `usize::MAX` the photo is removed
/// from all albums and the master photo list, matching the C NULL-album branch.
/// Returns 1 on success, 0 on error.
///
/// Mirrors `itdb_photodb_remove_photo()`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_remove_photo(
    db: *mut RpodlibPhotoDb,
    album_idx: usize,
    photo_idx: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        let db = unsafe { ptr_to_photodb_mut(db) }?;
        let photo = Arc::clone(db.photos.get(photo_idx)?);
        let album_arg = if album_idx == usize::MAX {
            None
        } else {
            if album_idx >= db.photo_albums.len() {
                return None;
            }
            Some(album_idx)
        };
        db.remove_photo(album_arg, &photo);
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// PhotoAlbum field accessors
// ---------------------------------------------------------------------------

/// Return the album name as a heap-allocated string.  Free with
/// [`rpodlib_string_free`].  Returns NULL on NULL input.
///
/// # Safety
/// `album` must be null or a borrowed pointer into a live `RpodlibPhotoDb`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photoalbum_name(album: *const RpodlibPhotoAlbum) -> *mut c_char {
    catching_opt(std::ptr::null_mut(), || {
        let a = unsafe { ptr_to_album(album) }?;
        CString::new(a.name.as_str()).ok().map(CString::into_raw)
    })
}

/// Return the album type (`0x01` = Photo Library master, `0x02` = normal).
/// Returns 0 on NULL input.
///
/// # Safety
/// `album` must be null or a borrowed pointer into a live `RpodlibPhotoDb`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photoalbum_album_type(album: *const RpodlibPhotoAlbum) -> u8 {
    catching_opt(0u8, || Some(unsafe { ptr_to_album(album) }?.album_type))
}

/// Return the number of photo members in the album.  Returns 0 on NULL input.
///
/// # Safety
/// `album` must be null or a borrowed pointer into a live `RpodlibPhotoDb`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photoalbum_member_count(album: *const RpodlibPhotoAlbum) -> usize {
    catching_opt(0usize, || {
        Some(unsafe { ptr_to_album(album) }?.members.len())
    })
}

/// Return a borrowed pointer to the photo member at `idx`, or NULL if out of
/// bounds or on NULL input.  The pointer is valid until the owning PhotoDb is
/// mutated or freed.  Do **not** free with [`rpodlib_artwork_free`].
///
/// # Safety
/// `album` must be null or a borrowed pointer into a live `RpodlibPhotoDb`.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photoalbum_member_at(
    album: *const RpodlibPhotoAlbum,
    idx: usize,
) -> *const RpodlibArtwork {
    catching_opt(std::ptr::null(), || {
        let a = unsafe { ptr_to_album(album) }?;
        a.members
            .get(idx)
            .map(|arc| Arc::as_ptr(arc) as *const RpodlibArtwork)
    })
}

// ---------------------------------------------------------------------------
// PhotoAlbum owned-handle lifecycle (two-step create + add pattern)
// ---------------------------------------------------------------------------

/// Opaque owned handle for a standalone [`PhotoAlbum`] not yet attached to a
/// [`RpodlibPhotoDb`].
///
/// Created by [`rpodlib_photodb_photoalbum_new`]; consumed by
/// [`rpodlib_photodb_album_add`] or freed by
/// [`rpodlib_photodb_photoalbum_free`].
///
/// Mirrors the `Itdb_PhotoAlbum *` returned by `itdb_photodb_photoalbum_new`.
#[repr(C)]
pub struct RpodlibOwnedPhotoAlbum {
    _opaque: [u8; 0],
}

struct FfiOwnedPhotoAlbum {
    album: PhotoAlbum,
    origin: Option<std::sync::Weak<()>>,
}

fn owned_album_into_ptr(
    album: PhotoAlbum,
    origin: Option<std::sync::Weak<()>>,
) -> *mut RpodlibOwnedPhotoAlbum {
    Box::into_raw(Box::new(FfiOwnedPhotoAlbum { album, origin })).cast()
}

/// # Safety
/// `ptr` must be null or produced by `owned_album_into_ptr` and not yet freed.
unsafe fn owned_album_from_ptr(ptr: *mut RpodlibOwnedPhotoAlbum) -> Option<PhotoAlbum> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: non-null pointers originate from `owned_album_into_ptr`.
    let owned = unsafe { Box::from_raw(ptr.cast::<FfiOwnedPhotoAlbum>()) };
    Some(owned.album)
}

/// Create a standalone album named `name` with `album_type = 2` (normal).
///
/// The caller owns the returned handle; consume it with
/// [`rpodlib_photodb_album_add`] or free it with
/// [`rpodlib_photodb_photoalbum_free`].  Returns NULL on NULL or invalid
/// `name`.
///
/// Mirrors `itdb_photodb_photoalbum_new()` from `itdb_photoalbum.c`.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string or NULL.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_photoalbum_new(
    name: *const c_char,
) -> *mut RpodlibOwnedPhotoAlbum {
    catching_opt(std::ptr::null_mut(), || {
        // SAFETY: per caller contract.
        let s = unsafe { cstr_to_str(name) }?;
        Some(owned_album_into_ptr(PhotoAlbum::new(s), None))
    })
}

/// Free a standalone [`RpodlibOwnedPhotoAlbum`] handle.  NULL is a no-op.
///
/// Mirrors `itdb_photodb_photoalbum_free()` from `itdb_photoalbum.c`.
///
/// # Safety
/// `album` must be null or produced by [`rpodlib_photodb_photoalbum_new`] and
/// not yet freed or consumed by [`rpodlib_photodb_album_add`].
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_photoalbum_free(album: *mut RpodlibOwnedPhotoAlbum) {
    catching((), || {
        // SAFETY: per caller contract.
        let _ = unsafe { owned_album_from_ptr(album) };
    })
}

/// Return the number of members in an owned, detached album. NULL returns 0.
///
/// # Safety
/// `album` must be null or a live owned album handle that has not been consumed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_owned_album_member_count(
    album: *const RpodlibOwnedPhotoAlbum,
) -> usize {
    catching_opt(0, || {
        if album.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live owned album handle.
        Some(
            unsafe { &*album.cast::<FfiOwnedPhotoAlbum>() }
                .album
                .members
                .len(),
        )
    })
}

/// Return 1 if an owned album member can be reattached to this database.
/// Returns 0 for a removed member, a foreign database, NULL, or an invalid index.
///
/// # Safety
/// Both pointers must be null or live, unmodified handles from this library.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_owned_album_member_is_live(
    db: *const RpodlibPhotoDb,
    album: *const RpodlibOwnedPhotoAlbum,
    index: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if db.is_null() || album.is_null() {
            return None;
        }
        // SAFETY: the caller supplies live handles with shared access.
        let handle = unsafe { &*db.cast::<FfiPhotoDb>() };
        // SAFETY: the caller supplies a live owned album handle.
        let album = unsafe { &*album.cast::<FfiOwnedPhotoAlbum>() };
        let member = album.album.members.get(index)?;
        let live: std::collections::HashSet<_> = handle.db.photos.iter().map(Arc::as_ptr).collect();
        Some(i32::from(
            handle.resolve_album_member(member, &live).is_some(),
        ))
    })
}

/// Remove all owned-album members that cannot be reattached to `db`.
/// Returns the number removed, or `SIZE_MAX` for NULL input or a different
/// origin handle. On failure the album is unchanged. Surviving memberships
/// keep their order and the photos in `db` are not modified.
///
/// # Safety
/// `db` must be null or a live PhotoDB handle with shared access. `album`
/// must be null or a uniquely borrowed live owned-album handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_owned_album_prune_stale(
    db: *const RpodlibPhotoDb,
    album: *mut RpodlibOwnedPhotoAlbum,
) -> usize {
    catching_opt(usize::MAX, || {
        if db.is_null() || album.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live PhotoDB handle with shared access.
        let handle = unsafe { &*db.cast::<FfiPhotoDb>() };
        // SAFETY: the caller supplies unique access to a live owned album.
        let owned = unsafe { &mut *album.cast::<FfiOwnedPhotoAlbum>() };
        if let Some(origin) = &owned.origin {
            if !std::sync::Weak::ptr_eq(origin, &Arc::downgrade(&handle.identity)) {
                return None;
            }
        }
        let live: std::collections::HashSet<_> = handle.db.photos.iter().map(Arc::as_ptr).collect();
        let before = owned.album.members.len();
        owned
            .album
            .retain_members(|member| handle.resolve_album_member(member, &live).is_some());
        Some(before - owned.album.members.len())
    })
}

/// Remove one member by index from an owned, detached album.
/// Returns 1 on success, or 0 for NULL or an out-of-range index.
///
/// # Safety
/// `album` must be null or a uniquely borrowed live owned album handle.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_owned_album_remove_member(
    album: *mut RpodlibOwnedPhotoAlbum,
    index: usize,
) -> std::ffi::c_int {
    catching_opt(0, || {
        if album.is_null() {
            return None;
        }
        // SAFETY: the caller supplies unique access to a live owned album.
        let owned = unsafe { &mut *album.cast::<FfiOwnedPhotoAlbum>() };
        if index >= owned.album.members.len() {
            return None;
        }
        owned.album.remove_member(index);
        Some(1)
    })
}

/// Add the standalone album `album` to `db` at position `pos` (0-based).
/// Pass `pos = -1` to append at the end.
///
/// On success ownership of `album` transfers to the database. On failure it
/// remains owned by the caller. Returns the album index, or `SIZE_MAX` for
/// NULL input or a member that no longer belongs to this database.
///
/// Mirrors `itdb_photodb_photoalbum_add()` from `itdb_photoalbum.c`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet
/// freed.  `album` must be null or an owned handle not yet added or freed.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_album_add(
    db: *mut RpodlibPhotoDb,
    album: *mut RpodlibOwnedPhotoAlbum,
    pos: i32,
) -> usize {
    catching_opt(usize::MAX, || {
        // SAFETY: the caller supplies a unique live database handle or null.
        let handle = unsafe { ptr_to_ffi_photodb_mut(db) }?;
        if album.is_null() {
            return None;
        }
        // SAFETY: the caller supplies a live, uniquely owned album handle.
        // Validate first, so failure leaves both the album and database intact.
        let owned = unsafe { &*album.cast::<FfiOwnedPhotoAlbum>() };
        let members = handle.resolve_album_members(&owned.album)?;
        // SAFETY: validation succeeded and ownership is now transferred.
        let mut a = unsafe { owned_album_from_ptr(album) }?;
        let mut members = members.into_iter();
        a.refresh_member_refs(|_| members.next());
        let db = &mut handle.db;
        db.add_album(a, pos);
        Some(if pos < 0 || pos as usize >= db.photo_albums.len() {
            db.photo_albums.len() - 1
        } else {
            pos as usize
        })
    })
}

/// Remove the album at index `album_idx` from `db` without freeing it.
///
/// Returns an owned [`RpodlibOwnedPhotoAlbum`] handle that the caller must
/// later free with [`rpodlib_photodb_photoalbum_free`], or NULL on error.
///
/// Mirrors `itdb_photodb_photoalbum_unlink()` from `itdb_photoalbum.c`.
///
/// # Safety
/// `db` must be null or a live pointer from a photodb function and not yet
/// freed.  All borrowed `RpodlibPhotoAlbum` pointers derived from this db are
/// invalidated after this call.
#[no_mangle]
pub unsafe extern "C" fn rpodlib_photodb_album_unlink(
    db: *mut RpodlibPhotoDb,
    album_idx: usize,
) -> *mut RpodlibOwnedPhotoAlbum {
    catching_opt(std::ptr::null_mut(), || {
        let handle = unsafe { ptr_to_ffi_photodb_mut(db) }?;
        if album_idx >= handle.db.photo_albums.len() {
            return None;
        }
        let album = handle.db.photo_albums.remove(album_idx);
        Some(owned_album_into_ptr(
            album,
            Some(Arc::downgrade(&handle.identity)),
        ))
    })
}

// ---------------------------------------------------------------------------
// init_ipod FFI — mirrors itdb_init_ipod
// ---------------------------------------------------------------------------

/// Initialise an iPod from scratch: create the directory tree, write a blank
/// iTunesDB (and iTunesSD for shuffles), and persist `ModelNumStr` in the flat
/// SysInfo file when a model number is supplied.
///
/// Mirrors `itdb_init_ipod()` in `itdb_itunesdb.c`.
///
/// Returns `1` on success, `0` on failure.
///
/// # Safety
/// * `mountpoint` must be a valid NUL-terminated UTF-8 C string.
/// * `model_number` and `ipod_name` must be NUL-terminated UTF-8 C strings
///   or NULL (treated as absent).
#[no_mangle]
pub unsafe extern "C" fn rpodlib_init_ipod(
    mountpoint: *const c_char,
    model_number: *const c_char,
    ipod_name: *const c_char,
) -> i32 {
    catching_opt(0, || {
        if mountpoint.is_null() {
            return None;
        }
        let mp_str = unsafe { CStr::from_ptr(mountpoint) }.to_str().ok()?;
        let mp = std::path::Path::new(mp_str);
        let model = if model_number.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(model_number) }.to_str().ok()
        };
        let name = if ipod_name.is_null() {
            None
        } else {
            unsafe { CStr::from_ptr(ipod_name) }.to_str().ok()
        };
        crate::itunesdb::init_ipod(mp, model, name).ok()?;
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// ItunesDb start_sync / stop_sync FFI — mirrors itdb_start_sync / itdb_stop_sync
// (only compiled when the `iphone` Cargo feature is enabled)
// ---------------------------------------------------------------------------

/// Begin an iPhone sync session (or increment the nesting counter).
///
/// On non-iPhone devices this is a no-op and always returns `1`.  On
/// iPhone/iPod touch the first call acquires the iTunes sync lock; subsequent
/// paired calls increment an internal nesting counter without re-acquiring it.
/// Every successful call must be paired with [`rpodlib_itunesdb_stop_sync`].
///
/// Mirrors `itdb_start_sync()` in `itdb_itunesdb.c`.
///
/// Returns `1` on success, `0` on failure.
///
/// # Safety
/// `db` must be NULL or a valid `RpodlibItunesDb` pointer produced by one of
/// the `rpodlib_itunesdb_*` constructors and not yet freed.
#[cfg(feature = "iphone")]
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_start_sync(db: *mut RpodlibItunesDb) -> i32 {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        db.start_sync().ok()?;
        Some(1)
    })
}

/// End an iPhone sync session (or decrement the nesting counter).
///
/// The final `stop_sync` (nesting level reaches zero) releases the iTunes
/// sync lock.  Returns `0` when called without a matching `start_sync`.
///
/// Mirrors `itdb_stop_sync()` in `itdb_itunesdb.c`.
///
/// Returns `1` on success, `0` on failure.
///
/// # Safety
/// `db` must be NULL or a valid `RpodlibItunesDb` pointer produced by one of
/// the `rpodlib_itunesdb_*` constructors and not yet freed.
#[cfg(feature = "iphone")]
#[no_mangle]
pub unsafe extern "C" fn rpodlib_itunesdb_stop_sync(db: *mut RpodlibItunesDb) -> i32 {
    catching_opt(0, || {
        let db = unsafe { ptr_to_itunesdb_mut(db) }?;
        db.stop_sync().ok()?;
        Some(1)
    })
}

// ---------------------------------------------------------------------------
// iPhone sync FFI — mirrors itdb_iphone_start_sync / itdb_iphone_stop_sync
// (only compiled when the `iphone` Cargo feature is enabled)
// ---------------------------------------------------------------------------

/// Opaque handle for an active iPhone sync session.
///
/// Created by [`rpodlib_iphone_start_sync`]; released by
/// [`rpodlib_iphone_stop_sync`].  Do **not** free with `free()` — always use
/// [`rpodlib_iphone_stop_sync`] or [`rpodlib_iphone_sync_ctx_free`].
#[cfg(feature = "iphone")]
#[repr(C)]
pub struct RpodlibIphoneSyncCtx {
    _opaque: [u8; 0],
}

#[cfg(feature = "iphone")]
fn iphone_ctx_into_ptr(ctx: crate::iphone::IphoneSyncContext) -> *mut RpodlibIphoneSyncCtx {
    Box::into_raw(Box::new(ctx)).cast()
}

/// Connect to an iPhone/iPod touch by UDID, acquire the iTunes sync lock,
/// and return an opaque sync context.
///
/// Mirrors `itdb_iphone_start_sync` in `itdb_iphone.c`.  Blocks the calling
/// thread using a fresh tokio `Runtime`.
///
/// Returns NULL on failure (device not found, lockdown error, lock timeout).
/// The caller must pair this with a call to [`rpodlib_iphone_stop_sync`] on
/// success.
///
/// # Safety
/// `uuid` must be a valid NUL-terminated UTF-8 C string.
#[cfg(feature = "iphone")]
#[no_mangle]
pub unsafe extern "C" fn rpodlib_iphone_start_sync(
    uuid: *const c_char,
) -> *mut RpodlibIphoneSyncCtx {
    catching_opt(std::ptr::null_mut(), || {
        if uuid.is_null() {
            return None;
        }
        let uuid_str = unsafe { CStr::from_ptr(uuid) }.to_str().ok()?;
        let rt = tokio::runtime::Runtime::new().ok()?;
        let ctx = rt.block_on(crate::iphone::start_sync(uuid_str)).ok()?;
        Some(iphone_ctx_into_ptr(ctx))
    })
}

/// Release the iTunes sync lock, notify the device that sync has finished,
/// and free the context.
///
/// Mirrors `itdb_iphone_stop_sync` in `itdb_iphone.c`.  Blocks the calling
/// thread.  Returns `1` on success, `0` on failure (but always frees `ctx`).
///
/// # Safety
/// `ctx` must be NULL or a pointer from [`rpodlib_iphone_start_sync`] that
/// has not yet been freed.
#[cfg(feature = "iphone")]
#[no_mangle]
pub unsafe extern "C" fn rpodlib_iphone_stop_sync(ctx: *mut RpodlibIphoneSyncCtx) -> i32 {
    catching_opt(0, || {
        if ctx.is_null() {
            return None;
        }
        // SAFETY: ctx is from iphone_ctx_into_ptr (Box raw pointer) and not freed.
        let sync_ctx = unsafe { *Box::from_raw(ctx.cast::<crate::iphone::IphoneSyncContext>()) };
        let rt = tokio::runtime::Runtime::new().ok()?;
        rt.block_on(crate::iphone::stop_sync(sync_ctx)).ok()?;
        Some(1)
    })
}

/// Free an iPhone sync context without sending the `syncDidFinish`
/// notification.  Use when `rpodlib_iphone_start_sync` succeeded but the
/// caller wants to abort without a clean shutdown.
///
/// # Safety
/// `ctx` must be NULL or a pointer from [`rpodlib_iphone_start_sync`] that
/// has not yet been freed.
#[cfg(feature = "iphone")]
#[no_mangle]
pub unsafe extern "C" fn rpodlib_iphone_sync_ctx_free(ctx: *mut RpodlibIphoneSyncCtx) {
    if !ctx.is_null() {
        // SAFETY: ctx is from iphone_ctx_into_ptr and not yet freed.
        drop(unsafe { Box::from_raw(ctx.cast::<crate::iphone::IphoneSyncContext>()) });
    }
}

#[cfg(test)]
mod tests_photodb_ffi {
    use super::*;
    use std::ffi::CString;

    fn make_minimal_photodb_bytes() -> Vec<u8> {
        // Build the simplest valid mhfd: 3 empty mhsd children.
        // We use serialize_photo_db on an empty PhotoDb to get valid bytes.
        let db = PhotoDb::new();
        serialize_photo_db(&db).unwrap()
    }

    #[test]
    fn photodb_new_and_free() {
        let db = rpodlib_photodb_new();
        assert!(!db.is_null());
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_free_null_noop() {
        unsafe { rpodlib_photodb_free(std::ptr::null_mut()) };
    }

    #[test]
    fn photodb_create_adds_master_album() {
        let mp = CString::new("/mnt/ipod").unwrap();
        let db = unsafe { rpodlib_photodb_create(mp.as_ptr()) };
        assert!(!db.is_null());
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 1);
        let album = unsafe { rpodlib_photodb_album_at(db, 0) };
        assert_eq!(unsafe { rpodlib_photoalbum_album_type(album) }, 1);
        let name_ptr = unsafe { rpodlib_photoalbum_name(album) };
        let name = unsafe { CStr::from_ptr(name_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { rpodlib_string_free(name_ptr) };
        assert_eq!(name, "Photo Library");
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_create_null_mountpoint() {
        let db = unsafe { rpodlib_photodb_create(std::ptr::null()) };
        assert!(!db.is_null());
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn parse_and_serialize_roundtrip() {
        let bytes = make_minimal_photodb_bytes();
        let db = unsafe { rpodlib_parse_photo_db(bytes.as_ptr(), bytes.len()) };
        assert!(!db.is_null());

        let mut out_len: usize = 0;
        let out_ptr = unsafe { rpodlib_serialize_photo_db(db, &mut out_len) };
        assert!(!out_ptr.is_null());
        assert_eq!(out_len, bytes.len());
        let out_bytes = unsafe { std::slice::from_raw_parts(out_ptr, out_len) };
        assert_eq!(out_bytes, bytes.as_slice());
        unsafe { rpodlib_photodb_bytes_free(out_ptr, out_len) };
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn parse_photo_db_null_returns_null() {
        let db = unsafe { rpodlib_parse_photo_db(std::ptr::null(), 0) };
        assert!(db.is_null());
    }

    #[test]
    fn serialize_photo_db_null_returns_null() {
        let mut out_len: usize = 0;
        let ptr = unsafe { rpodlib_serialize_photo_db(std::ptr::null(), &mut out_len) };
        assert!(ptr.is_null());
    }

    #[test]
    fn photodb_create_album_and_accessors() {
        let db = unsafe { rpodlib_photodb_create(std::ptr::null()) };
        // master album at index 0; create a new normal album at index 1
        let idx = unsafe {
            let name = CString::new("Vacation").unwrap();
            rpodlib_photodb_create_album(db, name.as_ptr(), -1)
        };
        assert_eq!(idx, 1);
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 2);
        let album = unsafe { rpodlib_photodb_album_at(db, 1) };
        assert_eq!(unsafe { rpodlib_photoalbum_album_type(album) }, 2);
        let name_ptr = unsafe { rpodlib_photoalbum_name(album) };
        let name = unsafe { CStr::from_ptr(name_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { rpodlib_string_free(name_ptr) };
        assert_eq!(name, "Vacation");
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_album_by_name_lookup() {
        let db = unsafe { rpodlib_photodb_create(std::ptr::null()) };
        let name = CString::new("Photo Library").unwrap();
        let album = unsafe { rpodlib_photodb_album_by_name(db, name.as_ptr()) };
        assert!(!album.is_null());
        // NULL name returns master album (index 0).
        let master = unsafe { rpodlib_photodb_album_by_name(db, std::ptr::null()) };
        assert!(!master.is_null());
        assert_eq!(album, master);
        // Unknown name returns null.
        let missing = CString::new("Nope").unwrap();
        let not_found = unsafe { rpodlib_photodb_album_by_name(db, missing.as_ptr()) };
        assert!(not_found.is_null());
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_remove_album_success_and_bounds() {
        let db = unsafe { rpodlib_photodb_create(std::ptr::null()) };
        let name = CString::new("ToDelete").unwrap();
        unsafe { rpodlib_photodb_create_album(db, name.as_ptr(), -1) };
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 2);
        let rc = unsafe { rpodlib_photodb_remove_album(db, 1, 0) };
        assert_eq!(rc, 1);
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 1);
        // Out-of-bounds.
        let rc2 = unsafe { rpodlib_photodb_remove_album(db, 5, 0) };
        assert_eq!(rc2, 0);
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_max_photo_id_empty() {
        let db = rpodlib_photodb_new();
        assert_eq!(unsafe { rpodlib_photodb_max_photo_id(db) }, 0);
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_photo_count_empty() {
        let db = rpodlib_photodb_new();
        assert_eq!(unsafe { rpodlib_photodb_photo_count(db) }, 0);
        assert!(unsafe { rpodlib_photodb_photo_at(db, 0) }.is_null());
        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photodb_null_guards() {
        assert_eq!(unsafe { rpodlib_photodb_photo_count(std::ptr::null()) }, 0);
        assert!(unsafe { rpodlib_photodb_photo_at(std::ptr::null(), 0) }.is_null());
        assert_eq!(unsafe { rpodlib_photodb_max_photo_id(std::ptr::null()) }, 0);
        assert_eq!(unsafe { rpodlib_photodb_album_count(std::ptr::null()) }, 0);
        assert!(unsafe { rpodlib_photodb_album_at(std::ptr::null(), 0) }.is_null());
        assert!(
            unsafe { rpodlib_photodb_album_by_name(std::ptr::null(), std::ptr::null()) }.is_null()
        );
        assert_eq!(
            unsafe {
                let name = CString::new("x").unwrap();
                rpodlib_photodb_create_album(std::ptr::null_mut(), name.as_ptr(), -1)
            },
            usize::MAX
        );
        assert_eq!(
            unsafe { rpodlib_photodb_remove_album(std::ptr::null_mut(), 0, 0) },
            0
        );
        assert!(unsafe { rpodlib_photoalbum_name(std::ptr::null()) }.is_null());
        assert_eq!(
            unsafe { rpodlib_photoalbum_album_type(std::ptr::null()) },
            0
        );
        assert_eq!(
            unsafe { rpodlib_photoalbum_member_count(std::ptr::null()) },
            0
        );
        assert!(unsafe { rpodlib_photoalbum_member_at(std::ptr::null(), 0) }.is_null());
        // Owned album lifecycle null guards.
        assert!(unsafe { rpodlib_photodb_photoalbum_new(std::ptr::null()) }.is_null());
        unsafe { rpodlib_photodb_photoalbum_free(std::ptr::null_mut()) };
        assert_eq!(
            unsafe { rpodlib_photodb_album_add(std::ptr::null_mut(), std::ptr::null_mut(), -1) },
            usize::MAX
        );
        assert!(unsafe { rpodlib_photodb_album_unlink(std::ptr::null_mut(), 0) }.is_null());
    }

    // -------------------------------------------------------------------------
    // Owned PhotoAlbum lifecycle (slice 55)
    // -------------------------------------------------------------------------

    #[test]
    fn photoalbum_new_free_without_adding() {
        let name = CString::new("Test Album").unwrap();
        let a = unsafe { rpodlib_photodb_photoalbum_new(name.as_ptr()) };
        assert!(!a.is_null());
        // Check it has album_type = 2 (normal).
        let borrowed_a = a.cast::<FfiOwnedPhotoAlbum>();
        assert_eq!(unsafe { (*borrowed_a).album.album_type }, 2);
        unsafe { rpodlib_photodb_photoalbum_free(a) };
    }

    #[test]
    fn owned_photoalbum_member_operations_validate_inputs() {
        let name = CString::new("Empty").unwrap();
        // SAFETY: the string is live; the returned owned handle is freed once.
        unsafe {
            assert_eq!(
                rpodlib_photodb_write_to_mountpoint_status(std::ptr::null_mut()),
                0
            );
            assert!(rpodlib_photodb_last_write_error(std::ptr::null()).is_null());
            assert_eq!(
                rpodlib_photodb_owned_album_member_count(std::ptr::null()),
                0
            );
            assert_eq!(
                rpodlib_photodb_owned_album_member_is_live(std::ptr::null(), std::ptr::null(), 0),
                0
            );
            assert_eq!(
                rpodlib_photodb_owned_album_prune_stale(std::ptr::null(), std::ptr::null_mut()),
                usize::MAX
            );
            assert_eq!(
                rpodlib_photodb_owned_album_remove_member(std::ptr::null_mut(), 0),
                0
            );
            let album = rpodlib_photodb_photoalbum_new(name.as_ptr());
            assert!(!album.is_null());
            assert_eq!(rpodlib_photodb_owned_album_member_count(album), 0);
            assert_eq!(rpodlib_photodb_owned_album_remove_member(album, 0), 0);
            rpodlib_photodb_photoalbum_free(album);
        }
    }

    #[test]
    fn owned_album_prune_rejects_replaced_origin_handle() {
        let name = CString::new("Detached").unwrap();
        // SAFETY: all handles are live, uniquely used, and freed once.
        unsafe {
            let first = rpodlib_photodb_new();
            let album = rpodlib_photodb_photoalbum_new(name.as_ptr());
            assert_eq!(rpodlib_photodb_owned_album_prune_stale(first, album), 0);
            assert_eq!(rpodlib_photodb_album_add(first, album, -1), 0);
            let detached = rpodlib_photodb_album_unlink(first, 0);
            assert!(!detached.is_null());
            rpodlib_photodb_free(first);
            let second = rpodlib_photodb_new();
            assert_eq!(
                rpodlib_photodb_owned_album_prune_stale(second, detached),
                usize::MAX
            );
            assert_eq!(rpodlib_photodb_owned_album_member_count(detached), 0);
            rpodlib_photodb_photoalbum_free(detached);
            rpodlib_photodb_free(second);
        }
    }

    #[test]
    fn photoalbum_add_then_query() {
        let db = rpodlib_photodb_new();
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 0);

        let name = CString::new("My Pics").unwrap();
        let a = unsafe { rpodlib_photodb_photoalbum_new(name.as_ptr()) };
        let idx = unsafe { rpodlib_photodb_album_add(db, a, -1) };
        assert_eq!(idx, 0);
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 1);

        let album_ptr = unsafe { rpodlib_photodb_album_at(db, 0) };
        assert!(!album_ptr.is_null());
        let returned_name = unsafe { rpodlib_photoalbum_name(album_ptr) };
        let s = unsafe { std::ffi::CStr::from_ptr(returned_name) }
            .to_string_lossy()
            .into_owned();
        unsafe { rpodlib_string_free(returned_name) };
        assert_eq!(s, "My Pics");

        unsafe { rpodlib_photodb_free(db) };
    }

    #[test]
    fn photoalbum_unlink_returns_owned_handle() {
        let db = rpodlib_photodb_new();
        let name = CString::new("Removable").unwrap();
        let a = unsafe { rpodlib_photodb_photoalbum_new(name.as_ptr()) };
        unsafe { rpodlib_photodb_album_add(db, a, -1) };
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 1);

        // Unlink removes from db and returns owned handle.
        let owned = unsafe { rpodlib_photodb_album_unlink(db, 0) };
        assert!(!owned.is_null());
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 0);

        // Re-add works.
        unsafe { rpodlib_photodb_album_add(db, owned, 0) };
        assert_eq!(unsafe { rpodlib_photodb_album_count(db) }, 1);

        // Out-of-range unlink → NULL.
        assert!(unsafe { rpodlib_photodb_album_unlink(db, 99) }.is_null());

        unsafe { rpodlib_photodb_free(db) };
    }
}
