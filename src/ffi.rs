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
use crate::itunesdb::{ItunesDb, Playlist, SortOrder, SplAction, Track};
use crate::paths::{
    filename_fs_to_ipod, filename_ipod_to_fs, get_artwork_dir, get_artworkdb_path, get_control_dir,
    get_itunes_dir, get_itunescdb_path, get_itunesdb_path, get_itunessd_path, get_music_dir,
    get_path, get_photodb_path, get_photos_dir, get_photos_thumb_dir,
    musicdirs_number_by_mountpoint,
};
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

/// Free a `RpodlibItunesDb` handle created by [`rpodlib_itunesdb_parse`].
///
/// Passing NULL is a no-op.  Do not call this more than once on the same
/// pointer.  All [`RpodlibTrack`] and [`RpodlibPlaylist`] pointers obtained
/// from this database become invalid after this call.
///
/// # Safety
/// `db` must be null or have been produced by [`rpodlib_itunesdb_parse`].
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
    fn generation_unknown_value_returns_zero() {
        assert_eq!(rpodlib_generation_supports_artwork(9999), 0);
        assert_eq!(rpodlib_generation_is_shuffle(9999), 0);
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
            id: 0,
            tz_offset: 0,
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
}
