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

use crate::device::{DeviceCapabilities, IpodGeneration};
use crate::ipod_info::{IpodInfo, INVALID_IPOD_INFO, UNKNOWN_IPOD_INFO};
use crate::itunesdb::{cp_file, ItunesDb, Playlist, SortOrder, SplAction, Track};
use crate::paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_artwork_dir, get_artworkdb_path, get_control_dir,
    get_itunes_dir, get_itunescdb_path, get_itunesdb_path, get_itunessd_path, get_music_dir,
    get_path, get_photodb_path, get_photos_dir, get_photos_thumb_dir,
    musicdirs_number_by_mountpoint,
};
use crate::playcounts::{merge_playcounts_from_dir, PlayCountsSource};
use crate::sysinfo::SysInfoProperties;
use crate::tzinfo::read_prefs_timezone;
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
        let source =
            merge_playcounts_from_dir(&mut db_ref.tracks, std::path::Path::new(itunes_dir)).ok()?;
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

/// Return the user rating (0–100).  Returns 0 on NULL `track`.
#[no_mangle]
pub extern "C" fn rpodlib_track_rating(track: *const RpodlibTrack) -> u8 {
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
    fn musicdirs_nonexistent_mountpoint_returns_zero() {
        let mp = cstr("/does/not/exist/rpodlib-test");
        assert_eq!(rpodlib_musicdirs_number_by_mountpoint(mp.as_ptr()), 0);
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
    catching(0, || crate::itunesdb::time_get_mac_time())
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
        opt_str_to_ptr(db.and_then(|db| db.get_mountpoint()).and_then(|p| p.to_str()))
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
pub unsafe extern "C" fn rpodlib_itunesdb_musicdirs_number(
    db: *const RpodlibItunesDb,
) -> i32 {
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

#[cfg(test)]
mod tests_time_mountpoint {
    use super::*;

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
        assert!(orig_mp.is_null(), "original mountpoint should still be None");
        unsafe { rpodlib_itunesdb_free(orig) };
        unsafe { rpodlib_itunesdb_free(dup) };
    }

    #[test]
    fn duplicate_null_returns_null() {
        let p = unsafe { rpodlib_itunesdb_duplicate(std::ptr::null()) };
        assert!(p.is_null());
    }

    #[test]
    fn null_db_guards() {
        assert_eq!(
            unsafe { rpodlib_itunesdb_musicdirs_number(std::ptr::null_mut()) },
            0
        );
        assert!(
            unsafe { rpodlib_itunesdb_get_mountpoint(std::ptr::null()) }.is_null()
        );
    }
}
