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

//! Differential checks against C adaptations of the relevant libgpod routines.
//! Requires a C compiler and a system zlib shared library; it does not build the
//! full libgpod library or validate device signatures and SQLite companions.
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use rpodlib::image::{
    pack_rgb888_thumbnail, pack_rgb_thumbnail, pack_uyvy_padded_canvas, pack_yuv_thumbnail,
    rotate_thumbnail_pixels, thumbnail_scale_plan, IthmbBuilder, IthmbKind, PixelLayout,
    ThumbnailPixels, ThumbnailRotation,
};
use rpodlib::{
    ArtworkFormat, DeviceCapabilities, IpodGeneration, IpodThumbItem, ItunesDb, Thumb, ThumbFormat,
    Track,
};

/// True when the filesystem under `root` treats names that differ only in
/// case as identical (e.g. APFS default on macOS). Case-collision fixtures
/// cannot be created there, so tests relying on them must not run.
#[cfg(unix)]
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

fn oracle_path() -> &'static PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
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
        let dir = std::env::temp_dir().join(format!("rpodlib-c-oracle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let output = dir.join(if cfg!(windows) {
            "oracle.exe"
        } else {
            "oracle"
        });
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/c_reference/oracle.c");
        let mut command = compiler.to_command();
        command.arg(&source);
        if compiler.is_like_msvc() {
            command
                .arg("/nologo")
                .arg(format!("/Fe{}", output.display()));
        } else {
            command.arg("-o").arg(&output);
            if cfg!(target_os = "linux") {
                command.arg("-ldl").arg("-lm");
            }
        }
        command.current_dir(&dir);
        let result = command.output().expect("C compiler must be available");
        assert!(
            result.status.success(),
            "C oracle compilation failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        output
    })
}

#[test]
fn thumbnail_scale_geometry_matches_c() {
    let c = run_oracle("geometry", &[]);
    let expected = [
        (400, 100, 100, 100, false),
        (400, 100, 100, 100, true),
        (3, 2, 2, 2, true),
    ]
    .into_iter()
    .map(|(iw, ih, w, h, crop)| {
        let p = thumbnail_scale_plan(iw, ih, w, h, crop).unwrap();
        format!("{},{},{},{}\n", p.width, p.height, p.offset_x, p.offset_y)
    })
    .collect::<String>();
    assert_eq!(std::str::from_utf8(&c).unwrap().replace('\r', ""), expected);
}

#[test]
fn artwork_source_setters_match_c() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let path = oracle_path().with_file_name("artwork-source.img");
    let mut source = [9, 8, 7];
    std::fs::write(&path, source).unwrap();
    let file_time = UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(file_time)
        .unwrap();
    let metadata = |mode, input: &[u8]| {
        let output = run_oracle(mode, input);
        let numbers: Vec<i64> = std::str::from_utf8(&output)
            .unwrap()
            .split_whitespace()
            .map(|field| field.parse().unwrap())
            .collect();
        numbers
    };
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    };
    let mut artwork = rpodlib::Artwork {
        id: 64,
        dbid: 42,
        rating: 80,
        digitized_date: 19,
        ..Default::default()
    };

    let file = metadata("artwork_file_metadata", path.to_str().unwrap().as_bytes());
    artwork.set_thumbnail_from_file(&path, 270).unwrap();
    assert_eq!(i64::from(artwork.artwork_size), file[0]);
    assert_eq!(artwork.creation_date, file[1] + 2_082_844_800);
    assert!(artwork.pending_photo_timestamp.is_some());
    assert_eq!(
        artwork.thumbnail,
        Some(Thumb::File {
            filename: path.clone(),
            rotation: 270
        })
    );

    std::fs::remove_file(&path).unwrap();
    let original = artwork.clone();
    assert!(artwork.set_thumbnail_from_file(&path, 180).is_err());
    assert_eq!(artwork, original);

    let before = now();
    let memory = metadata("artwork_data_metadata", &source);
    artwork.set_thumbnail_from_data(&source, 90).unwrap();
    source.fill(0);
    let time = artwork.creation_date - 2_082_844_800;
    assert!((before..=now()).contains(&time));
    assert!((before..=now()).contains(&memory[1]));
    assert_eq!(i64::from(artwork.artwork_size), memory[0]);
    assert_ne!(
        artwork.pending_photo_timestamp,
        original.pending_photo_timestamp
    );
    assert_eq!(
        artwork.thumbnail,
        Some(Thumb::Memory {
            data: vec![9, 8, 7],
            rotation: 90
        })
    );
    assert_eq!(
        (
            artwork.id,
            artwork.dbid,
            artwork.rating,
            artwork.digitized_date
        ),
        (64, 42, 80, 19)
    );

    artwork.set_thumbnail_from_data(&[], 45).unwrap();
    assert_eq!(artwork.artwork_size, 0);
    assert_eq!(
        artwork.thumbnail,
        Some(Thumb::Memory {
            data: vec![],
            rotation: 45
        })
    );
}

#[test]
fn stored_preview_order_matches_c() {
    let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
    let record = [0; 6160];
    for readable in [b"10101", b"00110", b"11111", b"00000"] {
        let thumb = Thumb::Ipod {
            items: readable
                .iter()
                .map(|&valid| IpodThumbItem {
                    format_id: 3004,
                    offset: if valid == b'1' {
                        0
                    } else {
                        record.len() as u32
                    },
                    size: record.len() as u32,
                    width: 1,
                    height: 1,
                    ..Default::default()
                })
                .collect(),
            rotation: 0,
        };
        let indices: Vec<_> = thumb
            .ipod_previews_with(&caps, |_| Ok(std::io::Cursor::new(&record)))
            .map(|(index, _)| index as u8)
            .collect();
        assert_eq!(indices, run_oracle("stored_preview_order", readable));
    }
}

fn run_oracle(mode: &str, input: &[u8]) -> Vec<u8> {
    run_oracle_with_glib(mode, input, None)
}

fn run_oracle_with_glib(mode: &str, input: &[u8], glib: Option<&std::path::Path>) -> Vec<u8> {
    let mut command = Command::new(oracle_path());
    command
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = glib {
        command.env(
            if mode.starts_with("rotate")
                || matches!(
                    mode,
                    "fit"
                        | "crop"
                        | "native_file"
                        | "native_memory"
                        | "sized_file"
                        | "sized_memory"
                )
            {
                "RPODLIB_GDK_PIXBUF_PATH"
            } else {
                "RPODLIB_GLIB_PATH"
            },
            path,
        );
    }
    #[cfg(windows)]
    {
        let mut paths: Vec<_> =
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
        let git_zlib = PathBuf::from(r"C:\Program Files\Git\mingw64\bin");
        if git_zlib.is_dir() {
            paths.push(git_zlib);
        }
        command.env("PATH", std::env::join_paths(paths).unwrap());
    }
    let mut child = command.spawn().unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "C oracle {mode} failed ({:?}); system zlib must be installed: {}",
        result.status.code(),
        String::from_utf8_lossy(&result.stderr)
    );
    if mode == "sized_file" && result.stdout.is_empty() {
        eprintln!("C sized_file: {}", String::from_utf8_lossy(&result.stderr));
    }
    result.stdout
}

/// SAFETY: handle must be a live thumbnail. The expected pixels are owned.
unsafe fn check_unified_c_preview(
    handle: *const rpodlib::ffi::RpodlibThumb,
    size: Option<(i32, i32)>,
    expected: &rpodlib::image::OwnedThumbnailPixels,
) {
    use rpodlib::ffi::{
        rpodlib_artwork_free, rpodlib_artwork_get_pixbuf, rpodlib_artwork_new,
        rpodlib_artwork_set_thumb, rpodlib_encoded_preview_free, rpodlib_pixbuf_list_at,
        rpodlib_pixbuf_list_count, rpodlib_pixbuf_list_free, rpodlib_thumb_duplicate,
        rpodlib_thumb_to_pixbuf_at_size, rpodlib_thumb_to_pixbufs, RpodlibEncodedPreview,
    };
    let mut out = std::mem::MaybeUninit::<RpodlibEncodedPreview>::uninit();
    // SAFETY: the live non-device thumbnail does not require device arguments;
    // out is distinct writable storage. List entries own their copied pixels.
    unsafe {
        if let Some((width, height)) = size {
            assert_eq!(
                rpodlib_thumb_to_pixbuf_at_size(
                    handle,
                    std::ptr::null(),
                    -99,
                    std::ptr::null(),
                    width,
                    height,
                    out.as_mut_ptr()
                ),
                1
            );
        } else {
            let list = rpodlib_thumb_to_pixbufs(handle, std::ptr::null(), -99, std::ptr::null());
            assert!(!list.is_null());
            assert_eq!(rpodlib_pixbuf_list_count(list), 1);
            assert_eq!(rpodlib_pixbuf_list_at(list, 0, out.as_mut_ptr()), 1);
            rpodlib_pixbuf_list_free(list);
        }
        let mut out = out.assume_init();
        let channels = if expected.layout == PixelLayout::Rgb {
            3
        } else {
            4
        };
        assert_eq!(
            (out.width, out.height, out.channels),
            (expected.width, expected.height, channels)
        );
        assert_eq!(
            std::slice::from_raw_parts(out.pixels, expected.pixels.len()),
            expected.pixels
        );
        rpodlib_encoded_preview_free(&mut out);
        let artwork = rpodlib_artwork_new();
        assert_eq!(
            rpodlib_artwork_get_pixbuf(
                artwork,
                std::ptr::null(),
                -99,
                std::ptr::null(),
                -1,
                -1,
                &mut out
            ),
            0
        );
        rpodlib_artwork_set_thumb(artwork, rpodlib_thumb_duplicate(handle));
        let (width, height) = size.unwrap_or((-1, -1));
        assert_eq!(
            rpodlib_artwork_get_pixbuf(
                artwork,
                std::ptr::null(),
                -99,
                std::ptr::null(),
                width,
                height,
                &mut out
            ),
            1
        );
        rpodlib_artwork_free(artwork);
        assert_eq!(
            (out.width, out.height, out.channels),
            (expected.width, expected.height, channels)
        );
        assert_eq!(
            std::slice::from_raw_parts(out.pixels, expected.pixels.len()),
            expected.pixels
        );
        rpodlib_encoded_preview_free(&mut out);
    }
}

fn check_encoded_previews(
    processor: &rpodlib::image::GdkThumbnailProcessor,
    gdk: &std::path::Path,
    png: &[u8],
    expected_channels: usize,
) {
    use rpodlib::ffi::{
        rpodlib_encoded_preview_free, rpodlib_thumb_encoded_preview,
        rpodlib_thumb_encoded_preview_at_size, rpodlib_thumb_free, rpodlib_thumb_new_from_data,
        rpodlib_thumb_new_from_file, rpodlib_thumb_to_pixbuf_at_size, rpodlib_thumb_to_pixbufs,
        RpodlibEncodedPreview,
    };
    let context = rpodlib::ThumbnailPreviewContext {
        processor: Some(processor),
        ..Default::default()
    };
    let path = std::env::temp_dir().join(format!("rpod-preview-étude-{}.png", std::process::id()));
    std::fs::write(&path, png).unwrap();
    let mut file = Thumb::new_from_file(&path);
    let mut memory = Thumb::new_from_data(png);
    file.set_rotation(90);
    memory.set_rotation(270);
    for (thumb, mode, input) in [
        (file, "native_file", path.to_str().unwrap().as_bytes()),
        (memory, "native_memory", png),
    ] {
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            pending_artwork: Some(thumb.clone()),
            ..Default::default()
        });
        let expected = run_oracle_with_glib(mode, input, Some(gdk));
        let pixels = thumb.encoded_preview(processor).unwrap();
        let channels = match pixels.layout {
            PixelLayout::Rgb => 3,
            PixelLayout::Rgba => 4,
        };
        assert_eq!(
            [pixels.width, pixels.height, channels],
            [
                expected[0] as usize,
                expected[1] as usize,
                expected[2] as usize
            ]
        );
        assert_eq!(channels, expected_channels);
        assert_eq!(pixels.pixels, expected[3..]);
        let all = thumb.to_pixbufs(context).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(*all[0], pixels);

        let filename = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        let mut out = RpodlibEncodedPreview {
            pixels: std::ptr::null_mut(),
            width: 0,
            height: 0,
            channels: 0,
        };
        // SAFETY: the C inputs are live for each call and out has separate
        // storage. Successful output owns its bytes independently of the thumb.
        unsafe {
            let handle = if mode == "native_file" {
                rpodlib_thumb_new_from_file(filename.as_ptr())
            } else {
                rpodlib_thumb_new_from_data(png.as_ptr(), png.len())
            };
            assert!(!handle.is_null());
            check_unified_c_preview(handle, None, &pixels);
            let sized_mode = if mode == "native_file" {
                "sized_file"
            } else {
                "sized_memory"
            };
            for (width, height) in [(5, 2), (1, 1), (12, 14), (0, 3), (3, -1), (-1, -2)] {
                let mut request = format!("{width} {height}\n").into_bytes();
                request.extend_from_slice(input);
                let expected = run_oracle_with_glib(sized_mode, &request, Some(gdk));
                assert!(
                    !expected.is_empty(),
                    "C {sized_mode} returned no preview for {width}x{height}"
                );
                let preview = thumb
                    .encoded_preview_at_size(processor, width, height)
                    .unwrap();
                assert_eq!(
                    *db.track_get_thumbnail(1, width, height).unwrap().unwrap(),
                    preview
                );
                if width >= -1 && height >= -1 {
                    let rgb = db.track_thumbnail(1, width, height).unwrap().unwrap();
                    let expected_rgb: Vec<_> = preview
                        .pixels
                        .chunks_exact(channels)
                        .flat_map(|pixel| pixel[..3].iter().copied())
                        .collect();
                    assert_eq!((rgb.width, rgb.height), (preview.width, preview.height));
                    assert_eq!(rgb.pixels, expected_rgb);
                }
                assert_eq!(
                    *thumb.to_pixbuf_at_size(context, width, height).unwrap(),
                    preview
                );
                check_unified_c_preview(handle, Some((width, height)), &preview);
                if (width, height) == (5, 2) && pixels.width == pixels.height {
                    let expected_width = if mode == "native_file" { 2 } else { 5 };
                    assert_eq!((preview.width, preview.height), (expected_width, 2));
                }
                assert_eq!(
                    (preview.width, preview.height, preview.layout),
                    (expected[0] as usize, expected[1] as usize, pixels.layout)
                );
                assert_eq!(channels, expected[2] as usize);
                assert_eq!(preview.pixels, expected[3..]);
                assert_eq!(
                    rpodlib_thumb_encoded_preview_at_size(handle, width, height, &mut out),
                    1
                );
                assert_eq!(
                    (out.width, out.height, out.channels),
                    (preview.width, preview.height, channels)
                );
                let saved = out.pixels;
                assert_eq!(
                    rpodlib_thumb_encoded_preview_at_size(handle, -2, 3, &mut out),
                    0
                );
                assert_eq!(
                    rpodlib_thumb_encoded_preview_at_size(handle, 4097, 4096, &mut out),
                    0
                );
                assert_eq!(
                    (out.pixels, out.width, out.height, out.channels),
                    (saved, preview.width, preview.height, channels)
                );
                assert_eq!(
                    std::slice::from_raw_parts(out.pixels, preview.pixels.len()),
                    &expected[3..]
                );
                rpodlib_encoded_preview_free(&mut out);
            }
            assert_eq!(rpodlib_thumb_encoded_preview(handle, &mut out), 1);
            rpodlib_thumb_free(handle);
            assert_eq!(
                [out.width, out.height, out.channels],
                [pixels.width, pixels.height, channels]
            );
            assert_eq!(rpodlib_thumb_encoded_preview(std::ptr::null(), &mut out), 0);
            let invalid = b"invalid image";
            let handle = rpodlib_thumb_new_from_data(invalid.as_ptr(), invalid.len());
            let original = out.pixels;
            assert_eq!(rpodlib_thumb_encoded_preview(handle, &mut out), 0);
            assert_eq!(
                rpodlib_thumb_encoded_preview_at_size(handle, 5, 2, &mut out),
                0
            );
            assert!(
                rpodlib_thumb_to_pixbufs(handle, std::ptr::null(), -99, std::ptr::null()).is_null()
            );
            assert_eq!(
                rpodlib_thumb_to_pixbuf_at_size(
                    handle,
                    std::ptr::null(),
                    -99,
                    std::ptr::null(),
                    5,
                    2,
                    &mut out
                ),
                0
            );
            assert_eq!(out.pixels, original);
            rpodlib_thumb_free(handle);
            assert_eq!(
                std::slice::from_raw_parts(out.pixels, pixels.pixels.len()),
                pixels.pixels
            );
            rpodlib_encoded_preview_free(&mut out);
            assert!(out.pixels.is_null());
            assert_eq!([out.width, out.height, out.channels], [0, 0, 0]);
            rpodlib_encoded_preview_free(&mut out);
        }
    }
    std::fs::remove_file(&path).unwrap();
    assert!(
        run_oracle_with_glib("native_file", path.to_str().unwrap().as_bytes(), Some(gdk))
            .is_empty()
    );
    assert!(run_oracle_with_glib("native_memory", b"invalid image", Some(gdk)).is_empty());
    for thumb in [
        Thumb::new_from_file(path),
        Thumb::new_from_data(b"invalid image".as_slice()),
        Thumb::Ipod {
            items: Vec::new(),
            rotation: 0,
        },
    ] {
        assert!(thumb.encoded_preview(processor).is_err());
        assert!(thumb.encoded_preview_at_size(processor, 5, 2).is_err());
        assert!(thumb.to_pixbufs(context).is_err());
        assert!(thumb.to_pixbuf_at_size(context, 5, 2).is_err());
    }
}

fn check_pixbuf_previews(
    processor: &rpodlib::image::GdkThumbnailProcessor,
    gdk: &std::path::Path,
    gobject: &std::path::Path,
) {
    use rpodlib::ffi::{
        rpodlib_artwork_artwork_size, rpodlib_artwork_creation_date,
        rpodlib_artwork_duplicate_thumb, rpodlib_artwork_free, rpodlib_artwork_get_pixbuf,
        rpodlib_artwork_new, rpodlib_artwork_set_thumb_from_data,
        rpodlib_artwork_set_thumb_from_pixbuf, rpodlib_encoded_preview_free,
        rpodlib_itunesdb_add_track, rpodlib_itunesdb_free, rpodlib_itunesdb_new,
        rpodlib_itunesdb_track_get_thumbnail, rpodlib_itunesdb_track_get_thumbnail_pixbuf,
        rpodlib_itunesdb_track_set_thumbnails_from_pixbuf, rpodlib_photodb_add_photo_from_pixbuf,
        rpodlib_photodb_free, rpodlib_photodb_parse_from_mountpoint,
        rpodlib_photodb_write_to_mountpoint, rpodlib_rgb_free, rpodlib_thumb_duplicate,
        rpodlib_thumb_encoded_preview, rpodlib_thumb_free, rpodlib_thumb_new_from_pixbuf,
        rpodlib_thumb_pixbuf_preview_at_size, rpodlib_thumb_rotation, rpodlib_thumb_set_rotation,
        rpodlib_track_new, RpodlibEncodedPreview,
    };
    use std::ffi::{c_int, c_void};
    let context = rpodlib::ThumbnailPreviewContext {
        processor: Some(processor),
        ..Default::default()
    };

    type NewFromData = unsafe extern "C" fn(
        *const u8,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        c_int,
        Option<unsafe extern "C" fn(*mut u8, *mut c_void)>,
        *mut c_void,
    ) -> *mut c_void;

    // SAFETY: the paths identify the trusted libraries already loaded by the
    // processor. The source buffer stays live until its GdkPixbuf is released.
    unsafe {
        let gdk_library = libloading::Library::new(gdk).unwrap();
        let gobject_library = libloading::Library::new(gobject).unwrap();
        let create = gdk_library
            .get::<NewFromData>(b"gdk_pixbuf_new_from_data\0")
            .unwrap();
        let unref = gobject_library
            .get::<unsafe extern "C" fn(*mut c_void)>(b"g_object_unref\0")
            .unwrap();
        let set_option = gdk_library
            .get::<unsafe extern "C" fn(
                *mut c_void,
                *const std::ffi::c_char,
                *const std::ffi::c_char,
            ) -> c_int>(b"gdk_pixbuf_set_option\0")
            .unwrap();
        let loader_new = gdk_library
            .get::<unsafe extern "C" fn() -> *mut c_void>(b"gdk_pixbuf_loader_new\0")
            .unwrap();
        let loader_close = gdk_library
            .get::<unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int>(
                b"gdk_pixbuf_loader_close\0",
            )
            .unwrap();
        assert!(rpodlib_thumb_new_from_pixbuf(std::ptr::null()).is_null());
        for (channels, mode) in [(3, "rotate-native-rgb"), (4, "rotate-native")] {
            let mut source = [
                1, 0, 0, 11, 2, 0, 0, 12, 9, 9, 9, 9, 3, 0, 0, 13, 4, 0, 0, 14, 9, 9, 9, 9, 5, 0,
                0, 15, 6, 0, 0, 16, 9, 9, 9, 9,
            ];
            let pixbuf = create(
                source.as_ptr(),
                0,
                i32::from(channels == 4),
                8,
                2,
                3,
                12,
                None,
                std::ptr::null_mut(),
            );
            assert!(!pixbuf.is_null());
            assert_ne!(
                set_option(pixbuf, c"orientation".as_ptr(), c"6".as_ptr()),
                0
            );
            let artwork = rpodlib_artwork_new();
            assert!(!artwork.is_null());
            assert_eq!(
                rpodlib_artwork_set_thumb_from_data(artwork, [7u8].as_ptr(), 1),
                1
            );
            let now = || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs() as i64
            };
            let before = now();
            let mode_metadata = if channels == 3 {
                "rotate-artwork-metadata-rgb"
            } else {
                "rotate-artwork-metadata"
            };
            let metadata = run_oracle_with_glib(mode_metadata, &[], Some(gdk));
            let values: Vec<i64> = std::str::from_utf8(&metadata)
                .unwrap()
                .split_whitespace()
                .map(|value| value.parse().unwrap())
                .collect();
            assert_eq!(values.len(), 2);
            for rotation in [0, 180, 270, 90] {
                assert_eq!(
                    rpodlib_artwork_set_thumb_from_pixbuf(artwork, pixbuf, rotation),
                    1
                );
                let attached = rpodlib_artwork_duplicate_thumb(artwork);
                assert!(!attached.is_null());
                assert_eq!(rpodlib_thumb_rotation(attached), rotation);
                rpodlib_thumb_free(attached);
            }
            let date = rpodlib_artwork_creation_date(artwork);
            let size = rpodlib_artwork_artwork_size(artwork);
            let after = now();
            assert_eq!(i64::from(size), values[0]);
            assert!((before..=after).contains(&values[1]));
            assert!((before..=after).contains(&(date - 2_082_844_800)));
            assert_eq!(
                rpodlib_artwork_set_thumb_from_pixbuf(artwork, std::ptr::null(), 0),
                0
            );
            assert_eq!(
                rpodlib_artwork_set_thumb_from_pixbuf(artwork, pixbuf, 42),
                0
            );
            let wrong_object = loader_new();
            assert!(!wrong_object.is_null());
            assert_eq!(
                rpodlib_artwork_set_thumb_from_pixbuf(artwork, wrong_object, 0),
                0
            );
            loader_close(wrong_object, std::ptr::null_mut());
            unref(wrong_object);
            assert_eq!(rpodlib_artwork_creation_date(artwork), date);
            assert_eq!(rpodlib_artwork_artwork_size(artwork), size);
            let attached = rpodlib_artwork_duplicate_thumb(artwork);
            assert_eq!(rpodlib_thumb_rotation(attached), 90);
            rpodlib_thumb_free(attached);
            let thumb = rpodlib_thumb_new_from_pixbuf(pixbuf);
            assert!(!thumb.is_null());
            let db = rpodlib_itunesdb_new();
            let track_id = rpodlib_itunesdb_add_track(db, rpodlib_track_new(), 0, -1);
            assert_ne!(track_id, 0);
            assert_eq!(
                rpodlib_itunesdb_track_set_thumbnails_from_pixbuf(db, track_id, pixbuf),
                1
            );
            let root = std::env::temp_dir().join(format!(
                "rpod-pixbuf-photo-write-{}-{channels}",
                std::process::id()
            ));
            let device = root.join("iPod_Control/Device");
            let photos = root.join("Photos");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(photos.join("Thumbs")).unwrap();
            std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict>
              <key>ImageSpecifications</key><array><dict>
              <key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>3</integer>
              <key>RenderHeight</key><integer>2</integer><key>PixelFormat</key><string>4C353635</string>
              </dict></array></dict></plist>"#).unwrap();
            let path = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
            let photo_db = rpodlib_photodb_parse_from_mountpoint(path.as_ptr());
            assert!(!photo_db.is_null());
            assert_eq!(
                rpodlib_photodb_add_photo_from_pixbuf(photo_db, pixbuf, -1, 0),
                0
            );
            assert_eq!(
                rpodlib_photodb_add_photo_from_pixbuf(photo_db, pixbuf, -1, 90),
                1
            );
            assert_eq!(
                rpodlib_photodb_add_photo_from_pixbuf(photo_db, pixbuf, -1, 42),
                usize::MAX
            );
            unref(pixbuf);
            source.fill(0);
            let target = photos.join("Photo Database");
            std::fs::create_dir(&target).unwrap();
            assert_eq!(rpodlib_photodb_write_to_mountpoint(photo_db), 0);
            std::fs::remove_dir(&target).unwrap();
            assert_eq!(rpodlib_photodb_write_to_mountpoint(photo_db), 1);
            rpodlib_photodb_free(photo_db);
            let duplicate = rpodlib_thumb_duplicate(thumb);
            assert!(!duplicate.is_null());
            rpodlib_thumb_free(thumb);
            rpodlib_thumb_set_rotation(duplicate, 90);
            let mut out = std::mem::MaybeUninit::<RpodlibEncodedPreview>::uninit();
            assert_eq!(
                rpodlib_thumb_encoded_preview(duplicate, out.as_mut_ptr()),
                1
            );
            let mut out = out.assume_init();
            assert_eq!((out.width, out.height, out.channels), (2, 3, channels));
            let expected = run_oracle_with_glib(mode, &[], Some(gdk));
            let actual = std::slice::from_raw_parts(out.pixels, 2 * 3 * channels);
            assert_eq!(actual, expected);
            rpodlib_encoded_preview_free(&mut out);
            assert_eq!(
                rpodlib_artwork_get_pixbuf(
                    artwork,
                    std::ptr::null(),
                    -99,
                    std::ptr::null(),
                    -1,
                    -1,
                    &mut out
                ),
                1
            );
            rpodlib_artwork_free(artwork);
            assert_eq!((out.width, out.height, out.channels), (2, 3, channels));
            assert_eq!(
                std::slice::from_raw_parts(out.pixels, expected.len()),
                expected
            );
            rpodlib_encoded_preview_free(&mut out);

            let mut rust_thumb = Thumb::new_from_pixels(rpodlib::image::OwnedThumbnailPixels {
                pixels: expected,
                width: 2,
                height: 3,
                layout: if channels == 3 {
                    PixelLayout::Rgb
                } else {
                    PixelLayout::Rgba
                },
            })
            .unwrap();
            rust_thumb.set_rotation(90);
            let mut expected_writer = IthmbBuilder::new(
                ArtworkFormat {
                    format_id: 10,
                    width: 3,
                    height: 2,
                    format: ThumbFormat::Rgb565Le,
                    padding: 0,
                    crop: false,
                    rotation: 0,
                    back_color: [0; 4],
                    display_width: 0,
                    interlaced: false,
                    color_adjustment: 0,
                    gamma: 1.0,
                    associated_format: 0,
                    row_bytes_alignment: 0,
                },
                1,
                IthmbKind::Photo,
            )
            .unwrap();
            let written = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
            assert_eq!(written.photos.len(), 2);
            for (photo, rotation) in written.photos.iter().zip([270, 90]) {
                assert_eq!(photo.artwork_size, 36);
                rust_thumb.set_rotation(rotation);
                let expected_item = expected_writer.push_thumb(processor, &rust_thumb).unwrap();
                let actual = &photo.thumbnail.as_ref().unwrap().ipod_items()[0];
                assert_eq!(
                    (actual.width, actual.height, actual.size, actual.offset),
                    (
                        expected_item.width,
                        expected_item.height,
                        expected_item.size,
                        expected_item.offset
                    )
                );
            }
            assert_eq!(
                std::fs::read(photos.join("Thumbs/F10_1.ithmb")).unwrap(),
                expected_writer.as_bytes()
            );
            std::fs::remove_dir_all(&root).unwrap();
            rust_thumb.set_rotation(90);
            let original = rust_thumb.pixbuf_preview().unwrap();
            let all = rust_thumb.to_pixbufs(context).unwrap();
            assert_eq!(all.len(), 1);
            assert!(std::sync::Arc::ptr_eq(&all[0], &original));
            check_unified_c_preview(duplicate, None, &original);
            let sized_mode = if channels == 3 {
                "rotate-pixbuf-size-rgb"
            } else {
                "rotate-pixbuf-size"
            };
            for (width, height) in [(5, 2), (1, 2), (2, 3), (0, 4), (4, -1), (-1, -2)] {
                let dimensions = format!("{width} {height}");
                let expected = run_oracle_with_glib(sized_mode, dimensions.as_bytes(), Some(gdk));
                let expected_dims = (
                    expected[0] as usize,
                    expected[1] as usize,
                    expected[2] as usize,
                );
                let pixels = rust_thumb
                    .pixbuf_preview_at_size(processor, width, height)
                    .unwrap();
                assert_eq!(
                    *rust_thumb
                        .to_pixbuf_at_size(context, width, height)
                        .unwrap(),
                    *pixels
                );
                check_unified_c_preview(duplicate, Some((width, height)), &pixels);
                assert_eq!((pixels.width, pixels.height, channels), expected_dims);
                assert_eq!(pixels.pixels, expected[3..]);
                let context_artwork = rpodlib::Artwork {
                    thumbnail: Some(rust_thumb.clone()),
                    ..Default::default()
                };
                assert_eq!(
                    *context_artwork
                        .get_pixbuf(context, width, height)
                        .unwrap()
                        .unwrap(),
                    *pixels
                );
                let mut color = std::mem::MaybeUninit::uninit();
                assert_eq!(
                    rpodlib_itunesdb_track_get_thumbnail_pixbuf(
                        db,
                        track_id,
                        width,
                        height,
                        color.as_mut_ptr()
                    ),
                    1
                );
                let mut color = color.assume_init();
                assert_eq!((color.width, color.height, color.channels), expected_dims);
                assert_eq!(
                    std::slice::from_raw_parts(color.pixels, pixels.pixels.len()),
                    pixels.pixels
                );
                rpodlib_encoded_preview_free(&mut color);
                if width >= -1 && height >= -1 {
                    let mut rgb = std::mem::MaybeUninit::uninit();
                    assert_eq!(
                        rpodlib_itunesdb_track_get_thumbnail(
                            db,
                            track_id,
                            width,
                            height,
                            rgb.as_mut_ptr()
                        ),
                        1
                    );
                    let mut rgb = rgb.assume_init();
                    let expected_rgb: Vec<_> = pixels
                        .pixels
                        .chunks_exact(channels)
                        .flat_map(|p| p[..3].iter().copied())
                        .collect();
                    assert_eq!((rgb.width, rgb.height), (pixels.width, pixels.height));
                    assert_eq!(
                        std::slice::from_raw_parts(rgb.pixels, expected_rgb.len()),
                        expected_rgb
                    );
                    rpodlib_rgb_free(&mut rgb);
                }
                assert!(
                    pixels.layout
                        == if channels == 3 {
                            PixelLayout::Rgb
                        } else {
                            PixelLayout::Rgba
                        }
                );
                assert_eq!(
                    rpodlib_thumb_pixbuf_preview_at_size(duplicate, width, height, &mut out),
                    1
                );
                assert_eq!((out.width, out.height, out.channels), expected_dims);
                let original = out.pixels;
                assert_eq!(
                    rpodlib_thumb_pixbuf_preview_at_size(duplicate, -2, 3, &mut out),
                    0
                );
                assert_eq!(out.pixels, original);
                assert_eq!(
                    std::slice::from_raw_parts(out.pixels, pixels.pixels.len()),
                    &expected[3..]
                );
                rpodlib_encoded_preview_free(&mut out);
            }
            rpodlib_thumb_free(duplicate);
            rpodlib_itunesdb_free(db);
        }
    }
}

fn check_pixbuf_sparse_rotation(processor: &rpodlib::image::GdkThumbnailProcessor, png: &[u8]) {
    let root = std::env::temp_dir().join(format!("rpod-pixbuf-sparse-{}", std::process::id()));
    let control = root.join("iPod_Control");
    for folder in ["iTunes", "Device", "Artwork"] {
        std::fs::create_dir_all(control.join(folder)).unwrap();
    }
    std::fs::write(
        control.join("Device/SysInfoExtended"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict>
      <key>SQLiteDB</key><false/><key>DBVersion</key><integer>2</integer>
      <key>SupportsSparseArtwork</key><true/>
      <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
      <key>AlbumArt</key><array><dict>
      <key>FormatId</key><integer>1</integer><key>RenderWidth</key><integer>4</integer>
      <key>RenderHeight</key><integer>4</integer><key>PixelFormat</key><string>4C353635</string>
      <key>Crop</key><true/></dict></array></dict></plist>"#,
    )
    .unwrap();
    let pixels = Thumb::new_from_data(png)
        .encoded_preview(processor)
        .unwrap();
    let mut db = ItunesDb::new();
    db.mountpoint = Some(root.clone());
    db.playlists.push(rpodlib::Playlist {
        id: 7,
        name: "Device".into(),
        is_master: true,
        track_ids: vec![1, 2, 3, 4],
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        is_spl: false,
        spl_pref: None,
        spl_rules: None,
        mhsd5_type: None,
    });
    for id in 1..=4 {
        let mut track = Track {
            id,
            dbid: u64::from(id) + 100,
            album: Some(if id == 3 { "Other" } else { "Album" }.into()),
            ..Default::default()
        };
        track.set_thumbnails_from_pixels(pixels.clone()).unwrap();
        if id == 2 {
            track.pending_artwork.as_mut().unwrap().set_rotation(90);
        }
        db.tracks.push(track);
    }
    db.write_to_mountpoint_and_refresh().unwrap();
    assert!(db
        .tracks
        .iter()
        .all(|track| track.pending_artwork.is_none()));
    let loaded = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        loaded
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [64, 65, 66, 64]
    );
    let artwork =
        rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
            .unwrap();
    assert_eq!(artwork.photos.len(), 3);
    for photo in &artwork.photos {
        let track = loaded
            .tracks
            .iter()
            .find(|track| track.dbid == photo.dbid)
            .unwrap();
        assert_eq!(photo.artwork_size, track.artwork_size + 1);
        assert_ne!(photo.creation_date, 0);
    }
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn decoded_and_scaled_pixels_match_c_gdk_pixbuf() {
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
        eprintln!("GdkPixbuf not found; set RPODLIB_GDK_PIXBUF_PATH");
        return;
    };
    let gobject = std::env::var_os("RPODLIB_GOBJECT_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            gdk.parent().unwrap().join(if cfg!(windows) {
                "libgobject-2.0-0.dll"
            } else {
                "libgobject-2.0.so.0"
            })
        });
    if std::env::var_os("RPODLIB_GDK_TEST_CHILD").is_none() {
        let cache = gdk
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.join("lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"));
        let mut paths: Vec<_> =
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
        paths.push(gdk.parent().unwrap().to_path_buf());
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "decoded_and_scaled_pixels_match_c_gdk_pixbuf",
                "--nocapture",
            ])
            .env("RPODLIB_GDK_TEST_CHILD", "1")
            .env("RPODLIB_GDK_PIXBUF_PATH", &gdk)
            .env("RPODLIB_GOBJECT_PATH", &gobject)
            .env("PATH", std::env::join_paths(paths).unwrap());
        if std::env::var_os("GDK_PIXBUF_MODULE_FILE").is_none() {
            if let Some(cache) = cache.filter(|p| p.is_file()) {
                child.env("GDK_PIXBUF_MODULE_FILE", cache);
            }
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "GdkPixbuf child failed: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    // SAFETY: both paths identify the GdkPixbuf and GObject libraries from
    // the same installed distribution (or explicitly configured test paths).
    let processor = unsafe { rpodlib::image::GdkThumbnailProcessor::load(&gdk, &gobject) }.unwrap();
    check_pixbuf_previews(&processor, &gdk, &gobject);
    let png = include_bytes!("fixtures/thumbnail-tiny.png");
    check_pixbuf_sparse_rotation(&processor, png);
    check_encoded_previews(&processor, &gdk, png, 3);
    check_encoded_previews(
        &processor,
        &gdk,
        include_bytes!("fixtures/thumbnail-alpha.png"),
        4,
    );
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        use std::sync::Arc;
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-generated-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>ImageSpecifications</key><array>
            <dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>4</integer><key>RenderHeight</key><integer>4</integer><key>PixelFormat</key><string>4C353635</string><key>Crop</key><true/></dict>
            <dict><key>FormatId</key><integer>11</integer><key>RenderWidth</key><integer>4</integer><key>RenderHeight</key><integer>4</integer><key>PixelFormat</key><string>4C353535</string><key>Crop</key><true/></dict>
            </array></dict></plist>"#).unwrap();
        let source = root.join("source.png");
        std::fs::write(&source, png).unwrap();
        std::fs::create_dir_all(root.join("Photos/Thumbs")).unwrap();
        std::fs::write(root.join("Photos/Thumbs/F10_0.ithmb"), b"orphan").unwrap();
        std::fs::write(root.join("Photos/Thumbs/F11_0.ithmb"), b"orphan").unwrap();
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let source_name = std::ffi::CString::new(source.to_str().unwrap()).unwrap();
        // SAFETY: strings and image bytes remain live and the handle is unique.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_set_byte_order(
                    handle,
                    if order == rpodlib::ByteOrder::Big {
                        1
                    } else {
                        0
                    }
                ),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_add_photo_from_data(
                    handle,
                    png.as_ptr(),
                    png.len(),
                    -1,
                    0
                ),
                0
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_add_photo_from_file(
                    handle,
                    source_name.as_ptr(),
                    -1,
                    0
                ),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(db.file_formats.len(), 2);
        let thumbdir = root.join("Photos/Thumbs");
        assert!(!thumbdir.join("F10_0.ithmb").exists());
        assert!(!thumbdir.join("F11_0.ithmb").exists());
        for id in [10, 11] {
            assert_eq!(
                std::fs::metadata(thumbdir.join(format!("F{id}_1.ithmb")))
                    .unwrap()
                    .len(),
                64
            );
        }
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photos.len(), 2);
        assert_eq!(
            loaded.photos[0]
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items()
                .len(),
            2
        );
        assert!(Arc::ptr_eq(
            &loaded.photos[1],
            &loaded.photo_albums[0].members[1]
        ));
        let first = std::fs::read(thumbdir.join("F10_1.ithmb")).unwrap();
        let photo_format = ArtworkFormat {
            format_id: 10,
            width: 4,
            height: 4,
            format: ThumbFormat::Rgb565Le,
            padding: 0,
            crop: true,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 0,
        };
        let pixels = processor
            .decode_and_transform(png, 0, &photo_format)
            .unwrap();
        assert_eq!(pixels.layout, PixelLayout::Rgb);
        let c_thumbnail = run_oracle("photo565", &pixels.pixels);
        assert_eq!(&first[..32], c_thumbnail);
        assert_eq!(&first[32..], c_thumbnail);
        std::fs::write(thumbdir.join("F10_0.ithmb"), b"orphan during append").unwrap();
        std::fs::write(thumbdir.join("F99_1.ithmb"), b"unrelated").unwrap();
        db.add_pending_photo(
            Thumb::new_from_pixels(
                Thumb::new_from_data(png)
                    .encoded_preview(&processor)
                    .unwrap(),
            )
            .unwrap(),
            -1,
        )
        .unwrap();
        db.write_to_mountpoint().unwrap();
        assert!(!thumbdir.join("F10_0.ithmb").exists());
        assert_eq!(
            std::fs::read(thumbdir.join("F99_1.ithmb")).unwrap(),
            b"unrelated"
        );
        assert_eq!(
            std::fs::read(thumbdir.join("F10_1.ithmb")).unwrap(),
            run_oracle("photo_append_three", &c_thumbnail)
        );
        assert!(!thumbdir.join("F10_2.ithmb").exists());
        let appended = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(appended.photos.len(), 3);
        let item = appended.photos[2]
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .iter()
            .find(|item| item.format_id == 10)
            .unwrap();
        assert_eq!(
            (item.filename.as_str(), item.offset, item.size),
            (":Thumbs:F10_1.ithmb", 64, 32)
        );
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let filename = std::ffi::CString::new(source.to_str().unwrap()).unwrap();
        // SAFETY: the C string and image bytes remain live and the handle is unique.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_set_byte_order(
                    handle,
                    if order == rpodlib::ByteOrder::Big {
                        1
                    } else {
                        0
                    }
                ),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_add_photo_from_data(
                    handle,
                    png.as_ptr(),
                    png.len(),
                    1,
                    90
                ),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_add_photo_from_file(
                    handle,
                    filename.as_ptr(),
                    -1,
                    270
                ),
                4
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let mut loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.photos.len(), 5);
        assert!(Arc::ptr_eq(
            &loaded.photos[1],
            &loaded.photo_albums[0].members[1]
        ));
        let mut compact_input = std::fs::read(thumbdir.join("F10_1.ithmb")).unwrap();
        assert_eq!(compact_input.len(), 5 * 32);
        compact_input.extend_from_slice(&c_thumbnail);
        let removed = Arc::clone(&loaded.photos[0]);
        loaded.remove_photo(None, &removed);
        loaded
            .add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        loaded.write_to_mountpoint().unwrap();
        let after = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(after.byte_order, order);
        assert_eq!(after.photos.len(), 5);
        for photo in [&after.photos[1], &after.photos[4]] {
            let item = photo
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items()
                .iter()
                .find(|item| item.format_id == 10)
                .unwrap();
            let filename = item.filename.strip_prefix(":Thumbs:").unwrap();
            let content = std::fs::read(thumbdir.join(filename)).unwrap();
            assert_eq!(
                &content[item.offset as usize..(item.offset + item.size) as usize],
                c_thumbnail
            );
        }
        let kept = after.photos[1]
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .iter()
            .find(|item| item.format_id == 10)
            .unwrap();
        let pending = after.photos[4]
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .iter()
            .find(|item| item.format_id == 10)
            .unwrap();
        assert_eq!(kept.filename, pending.filename);
        assert_eq!((kept.offset, pending.offset), (32, 128));
        let merged =
            std::fs::read(thumbdir.join(kept.filename.strip_prefix(":Thumbs:").unwrap())).unwrap();
        assert_eq!(merged, run_oracle("photo_compact_append", &compact_input));
        assert!(!thumbdir.join("F10_1.ithmb").exists());
        // A second device write compacts the previous output and appends two
        // pending images, exercising repeated staged replacements.
        let mut second_input = merged;
        second_input.extend_from_slice(&c_thumbnail);
        second_input.extend_from_slice(&c_thumbnail);
        // Reserve the now-vacant lower index so the existing compacted file
        // is encountered before the newly generated output.
        let source_index: u32 = kept
            .filename
            .strip_prefix(":Thumbs:F10_")
            .unwrap()
            .strip_suffix(".ithmb")
            .unwrap()
            .parse()
            .unwrap();
        for index in 1..source_index {
            std::fs::write(thumbdir.join(format!("F10_{index}.ithmb")), b"orphan").unwrap();
        }
        let mut second = after;
        // Remove the photo at slot zero so the last slot fills the hole.
        let first = second
            .photos
            .iter()
            .find(|photo| {
                photo
                    .thumbnail
                    .as_ref()
                    .unwrap()
                    .ipod_items()
                    .iter()
                    .any(|item| item.format_id == 10 && item.offset == 0)
            })
            .unwrap()
            .clone();
        second.remove_photo(None, &first);
        second
            .add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        second
            .add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        second.write_to_mountpoint().unwrap();
        let twice = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(twice.byte_order, order);
        assert_eq!(twice.photos.len(), 6);
        let items: Vec<_> = twice
            .photos
            .iter()
            .map(|photo| {
                photo
                    .thumbnail
                    .as_ref()
                    .unwrap()
                    .ipod_items()
                    .iter()
                    .find(|item| item.format_id == 10)
                    .unwrap()
            })
            .collect();
        assert!(
            items.iter().all(|item| item.filename == items[0].filename),
            "{:?}",
            items
                .iter()
                .map(|item| (&item.filename, item.offset))
                .collect::<Vec<_>>()
        );
        assert_eq!((items[4].offset, items[5].offset), (128, 160));
        let written =
            std::fs::read(thumbdir.join(items[0].filename.strip_prefix(":Thumbs:").unwrap()))
                .unwrap();
        assert_eq!(
            written,
            run_oracle("photo_compact_append_two", &second_input)
        );
        let original = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data(b"bad"), -1)
            .unwrap();
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            original
        );
        assert!(!thumbdir.join("F10_6.ithmb").exists());
        // Replacing every old photo must retire the old file, rather than
        // append after its now-unreferenced slots.
        let mut replacement = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        let old_filename = replacement.photos[0]
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()[0]
            .filename
            .clone();
        let old_path = thumbdir.join(old_filename.strip_prefix(":Thumbs:").unwrap());
        while let Some(photo) = replacement.photos.first().cloned() {
            replacement.remove_photo(None, &photo);
        }
        replacement
            .add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        replacement.write_to_mountpoint().unwrap();
        let replaced = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(replaced.byte_order, order);
        assert_eq!(replaced.photos.len(), 1);
        let new_item = replaced.photos[0]
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .iter()
            .find(|item| item.format_id == 10)
            .unwrap();
        assert_eq!(new_item.offset, 0);
        assert_ne!(old_filename, new_item.filename);
        assert!(!old_path.exists());
        let fresh =
            std::fs::read(thumbdir.join(new_item.filename.strip_prefix(":Thumbs:").unwrap()))
                .unwrap();
        assert_eq!(fresh, c_thumbnail);
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        for entry in std::fs::read_dir(&thumbdir).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        std::fs::remove_dir(&thumbdir).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(&device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_file(source).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        use std::sync::Arc;
        let root =
            std::env::temp_dir().join(format!("rpod-photo-padded-{}-{suffix}", std::process::id()));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfo"), b"ModelNumStr: MA623\n").unwrap();
        let source = root.join("source.png");
        std::fs::write(&source, png).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_file(&source), -1)
            .unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        db.write_to_mountpoint().unwrap();
        let thumbs = root.join("Photos/Thumbs");
        let original = thumbs.join("F3004_1.ithmb");
        let original_bytes = std::fs::read(&original).unwrap();
        assert_eq!(original_bytes.len(), 3 * 8192);
        let c_slot = run_oracle("photo_padded_slot", &original_bytes[..6160]);
        for slot in original_bytes.chunks_exact(8192) {
            assert_eq!(slot, c_slot);
        }
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        db.write_to_mountpoint().unwrap();
        let appended = std::fs::read(&original).unwrap();
        assert_eq!(appended.len(), 4 * 8192);
        assert_eq!(&appended[3 * 8192..], c_slot);
        let last = db.photos[3]
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .iter()
            .find(|item| item.format_id == 3004)
            .unwrap();
        assert_eq!(
            (last.filename.as_str(), last.offset, last.size),
            (":Thumbs:F3004_1.ithmb", 3 * 8192, 6160)
        );
        let removed = Arc::clone(&db.photos[1]);
        db.remove_photo(None, &removed);
        db.add_pending_photo(rpodlib::Thumb::new_from_data(png), -1)
            .unwrap();
        db.write_to_mountpoint().unwrap();
        let db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(db.byte_order, order);
        assert_eq!(db.photos.len(), 4);
        assert!(!original.exists());
        let mut filename = None;
        for (index, photo) in db.photos.iter().enumerate() {
            let item = photo
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items()
                .iter()
                .find(|item| item.format_id == 3004)
                .unwrap();
            assert_eq!(item.size, 6160);
            assert_eq!(item.offset, [0, 16384, 8192, 24576][index]);
            assert!(Arc::ptr_eq(photo, &db.photo_albums[0].members[index]));
            let name = item.filename.strip_prefix(":Thumbs:").unwrap();
            assert!(filename.is_none_or(|previous| previous == name));
            filename = Some(name);
        }
        let result = std::fs::read(thumbs.join(filename.unwrap())).unwrap();
        assert_eq!(result.len(), 4 * 8192);
        for slot in result.chunks_exact(8192) {
            assert_eq!(slot, c_slot);
        }
        for entry in std::fs::read_dir(&thumbs).unwrap() {
            std::fs::remove_file(entry.unwrap().path()).unwrap();
        }
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(&thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_file(source).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    for (mode, crop) in [("fit", false), ("crop", true)] {
        let format = ArtworkFormat {
            format_id: 1,
            width: 7,
            height: 5,
            format: ThumbFormat::Rgb565Le,
            padding: 0,
            crop,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 0,
        };
        let output = processor.decode_and_transform(png, 90, &format).unwrap();
        let c = run_oracle_with_glib(mode, png, Some(&gdk));
        assert_eq!(
            (output.width, output.height),
            (c[0] as usize, c[1] as usize)
        );
        assert_eq!(
            output.layout,
            if c[2] == 4 {
                PixelLayout::Rgba
            } else {
                PixelLayout::Rgb
            }
        );
        assert_eq!(output.pixels, c[3..], "{mode}");
        let mut writer = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        let thumb = rpodlib::Thumb::Memory {
            data: png.to_vec(),
            rotation: 90,
        };
        let expected_item = writer.push_thumb(&processor, &thumb).unwrap();
        assert!(expected_item.size > 0);
        let mut pixbuf =
            Thumb::new_from_pixels(thumb.encoded_preview(&processor).unwrap()).unwrap();
        pixbuf.set_rotation(90);
        let mut pixbuf_writer = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        assert_eq!(
            pixbuf_writer.push_thumb(&processor, &pixbuf).unwrap(),
            expected_item
        );
        assert_eq!(pixbuf_writer.as_bytes(), writer.as_bytes());
        let pixbuf_record = rpodlib::Artwork {
            id: 64,
            dbid: 42,
            thumbnail: Some(pixbuf),
            ..Default::default()
        };
        let generated_pixbuf =
            rpodlib::generate_artwork(&[pixbuf_record], &[format.clone()], &processor).unwrap();
        assert_eq!(generated_pixbuf.files[0].bytes, writer.as_bytes());
        let alpha = include_bytes!("fixtures/thumbnail-alpha.png");
        let c_alpha = run_oracle_with_glib(mode, alpha, Some(&gdk));
        let alpha_preview = rpodlib::image::OwnedThumbnailPixels {
            width: c_alpha[0] as usize,
            height: c_alpha[1] as usize,
            layout: PixelLayout::Rgba,
            pixels: c_alpha[3..].to_vec(),
        };
        assert_eq!(c_alpha[2], 4);
        let mut expected_alpha = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        let expected_alpha_item = expected_alpha.push(&alpha_preview.as_view()).unwrap();
        let mut native = Thumb::new_from_pixels(
            Thumb::new_from_data(alpha)
                .encoded_preview(&processor)
                .unwrap(),
        )
        .unwrap();
        native.set_rotation(90);
        let mut actual_alpha = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        assert_eq!(
            actual_alpha.push_thumb(&processor, &native).unwrap(),
            expected_alpha_item
        );
        assert_eq!(actual_alpha.as_bytes(), expected_alpha.as_bytes());
        let record = rpodlib::Artwork {
            id: 64,
            dbid: 42,
            thumbnail: Some(thumb),
            ..Default::default()
        };
        let generated =
            rpodlib::generate_artwork(&[record.clone()], &[format.clone()], &processor).unwrap();
        assert_eq!(generated.files.len(), 1);
        assert_eq!(generated.files[0].bytes, writer.as_bytes());
        let parsed = rpodlib::parse_photo_db(&generated.database).unwrap();
        assert_eq!((parsed.photos[0].id, parsed.photos[0].dbid), (64, 42));
        assert_eq!(
            parsed.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0].filename,
            generated.files[0].filename
        );
        let second = rpodlib::Artwork {
            id: 65,
            dbid: 43,
            ..record.clone()
        };
        let split = rpodlib::generate_artwork_with_limit(
            &[record.clone(), second.clone()],
            &[format.clone()],
            &processor,
            writer.as_bytes().len(),
        )
        .unwrap();
        assert_eq!(split.files.len(), 2);
        assert_eq!(split.files[0].filename, ":F1_1.ithmb");
        assert_eq!(split.files[1].filename, ":F1_2.ithmb");
        assert_eq!(
            split.records[1].thumbnail.as_ref().unwrap().ipod_items()[0].offset,
            0
        );
        let dir = std::env::temp_dir().join(format!("rpod-merge-{}-{mode}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        generated.install_new(&dir).unwrap();
        let original_thumb = std::fs::read(dir.join("F1_1.ithmb")).unwrap();
        std::fs::write(dir.join("F1_2.ithmb"), b"orphan").unwrap();
        let merged =
            rpodlib::merge_existing_artwork(&dir, &[second], &[format], &processor, 256_000_000)
                .unwrap();
        assert_eq!(merged.generated.files[0].filename, ":F1_3.ithmb");
        let original_db = std::fs::read(dir.join("ArtworkDB")).unwrap();
        std::fs::write(dir.join("ArtworkDB"), b"changed").unwrap();
        assert!(merged.install(&dir).is_err());
        assert!(!dir.join("F1_3.ithmb").exists());
        std::fs::write(dir.join("ArtworkDB"), original_db).unwrap();
        merged.install(&dir).unwrap();
        assert_eq!(
            std::fs::read(dir.join("F1_1.ithmb")).unwrap(),
            original_thumb
        );
        assert_eq!(std::fs::read(dir.join("F1_2.ithmb")).unwrap(), b"orphan");
        assert_eq!(
            rpodlib::parse_photo_db(&std::fs::read(dir.join("ArtworkDB")).unwrap())
                .unwrap()
                .photos
                .len(),
            2
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    let format = ArtworkFormat {
        format_id: 1,
        width: 7,
        height: 5,
        format: ThumbFormat::Rgb565Le,
        padding: 0,
        crop: false,
        rotation: 0,
        back_color: [0; 4],
        display_width: 0,
        interlaced: false,
        color_adjustment: 0,
        gamma: 1.0,
        associated_format: 0,
        row_bytes_alignment: 0,
    };
    assert!(processor
        .decode_and_transform(b"not an image", 0, &format)
        .is_err());

    let root = std::env::temp_dir().join(format!("rpod-auto-artwork-{}", std::process::id()));
    let control = root.join("iPod_Control");
    let itunes = control.join("iTunes");
    let device = control.join("Device");
    let artwork_dir = control.join("Artwork");
    std::fs::create_dir_all(&itunes).unwrap();
    std::fs::create_dir_all(&device).unwrap();
    std::fs::create_dir_all(&artwork_dir).unwrap();
    std::fs::write(
        device.join("SysInfoExtended"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict>
        <key>SQLiteDB</key><true/><key>DBVersion</key><integer>5</integer>
        <key>SupportsSparseArtwork</key><true/>
        <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
        <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1</integer>
        <key>RenderWidth</key><integer>7</integer><key>RenderHeight</key><integer>5</integer>
        <key>PixelFormat</key><string>4C353635</string><key>Crop</key><true/></dict>
        <dict><key>FormatId</key><integer>2</integer><key>RenderWidth</key><integer>3</integer>
        <key>RenderHeight</key><integer>3</integer><key>PixelFormat</key><string>79343230</string><key>Crop</key><true/></dict>
        <dict><key>FormatId</key><integer>3</integer><key>RenderWidth</key><integer>4</integer>
        <key>RenderHeight</key><integer>3</integer><key>PixelFormat</key><string>32767579</string><key>Crop</key><true/></dict></array>
        </dict></plist>"#,
    )
    .unwrap();
    let mut db = ItunesDb::new();
    db.mountpoint = Some(root.clone());
    let mut track = Track {
        id: 1,
        dbid: 42,
        title: Some("First".into()),
        ..Default::default()
    };
    track
        .set_thumbnails_from_pixels(
            Thumb::new_from_data(png)
                .encoded_preview(&processor)
                .unwrap(),
        )
        .unwrap();
    db.tracks.push(track);
    db.playlists.push(rpodlib::Playlist {
        id: 7,
        name: "Device".into(),
        is_master: true,
        is_podcast: false,
        sort_order: 0,
        timestamp: 0,
        track_ids: vec![1],
        is_spl: false,
        spl_pref: None,
        spl_rules: None,
        mhsd5_type: None,
    });
    db.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(db.tracks[0].artwork_id, 64);
    assert!(db.tracks[0].pending_artwork.is_none());
    assert_eq!(
        std::fs::metadata(artwork_dir.join("F2_1.ithmb"))
            .unwrap()
            .len(),
        18
    );
    assert_eq!(
        std::fs::metadata(artwork_dir.join("F3_1.ithmb"))
            .unwrap()
            .len(),
        24
    );
    db.write_to_mountpoint_and_refresh().unwrap();
    let first = std::fs::read(artwork_dir.join("F1_1.ithmb")).unwrap();
    let mut reopened = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(reopened.tracks[0].artwork_id, 64);
    assert_eq!(reopened.tracks[0].mhii_link, 64);
    let mut second = Track {
        id: 2,
        dbid: 43,
        title: Some("Second".into()),
        ..Default::default()
    };
    second.set_thumbnails_from_data(png);
    reopened.tracks.push(second);
    reopened.playlists[0].track_ids.push(2);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(reopened.tracks[1].artwork_id, 65);
    assert!(reopened.tracks[1].pending_artwork.is_none());
    assert_eq!(
        std::fs::read(artwork_dir.join("F1_1.ithmb")).unwrap(),
        first
    );
    assert!(artwork_dir.join("F1_2.ithmb").exists());
    let final_db = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        final_db
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [64, 65]
    );
    assert_eq!(
        rpodlib::parse_photo_db(&std::fs::read(artwork_dir.join("ArtworkDB")).unwrap())
            .unwrap()
            .photos
            .len(),
        2
    );
    let mut shared = reopened.clone();
    shared.tracks[1].artwork_id = 64;
    shared.tracks[1].mhii_link = 64;
    shared.tracks.push(Track {
        id: 3,
        dbid: 44,
        has_artwork: 1,
        artwork_count: 1,
        artwork_id: 65,
        mhii_link: 65,
        ..Default::default()
    });
    shared.playlists[0].track_ids.push(3);
    shared.tracks.push(Track {
        id: 4,
        dbid: 44,
        has_artwork: 1,
        artwork_count: 1,
        artwork_id: 65,
        mhii_link: 65,
        ..Default::default()
    });
    shared.tracks[0].set_thumbnails_from_data(png);
    assert!(shared.write_to_mountpoint().is_err());
    assert!(!artwork_dir.join("F1_3.ithmb").exists());
    reopened.tracks[0].set_thumbnails_from_data(png);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(reopened.tracks[0].artwork_id, 66);
    let replaced = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        replaced
            .tracks
            .iter()
            .map(|t| t.artwork_id)
            .collect::<Vec<_>>(),
        [66, 65]
    );
    assert!(!artwork_dir.join("F1_1.ithmb").exists());
    assert!(artwork_dir.join("F1_3.ithmb").exists());

    let shared_track = Track {
        id: 3,
        dbid: 44,
        has_artwork: 1,
        artwork_count: 1,
        artwork_id: 66,
        mhii_link: 0,
        ..Default::default()
    };
    reopened.tracks.push(shared_track);
    reopened.playlists[0].track_ids.push(3);
    reopened.tracks.push(Track {
        id: 4,
        dbid: 45,
        has_artwork: 1,
        artwork_count: 1,
        artwork_id: 66,
        mhii_link: 66,
        ..Default::default()
    });
    reopened.playlists[0].track_ids.push(4);
    reopened.tracks[0].set_thumbnails_from_data(png);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(reopened.tracks[2].mhii_link, 66);
    let shared_reload = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        shared_reload
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [67, 65, 66, 66]
    );
    let records =
        rpodlib::parse_photo_db(&std::fs::read(artwork_dir.join("ArtworkDB")).unwrap()).unwrap();
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 66)
            .unwrap()
            .dbid,
        44
    );
    reopened.tracks[3].set_thumbnails_from_data(png);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    let shared_reload = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        shared_reload
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [67, 65, 66, 68]
    );
    let mut extra = Track {
        id: 5,
        dbid: 46,
        ..Default::default()
    };
    extra.set_thumbnails_from_data(png);
    reopened.tracks.push(extra);
    reopened.playlists[0].track_ids.push(5);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(reopened.tracks[4].artwork_id, 69);
    reopened.tracks[4].artwork_id = 67;
    reopened.tracks[4].mhii_link = 67;
    reopened.tracks[0].set_thumbnails_from_data(png);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    let reclaimed = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        reclaimed
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [70, 65, 66, 68, 67]
    );
    let records =
        rpodlib::parse_photo_db(&std::fs::read(artwork_dir.join("ArtworkDB")).unwrap()).unwrap();
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 67)
            .unwrap()
            .dbid,
        46
    );
    assert!(!records.photos.iter().any(|image| image.id == 69));
    for (id, dbid) in [(6, 47), (7, 48)] {
        let mut track = Track {
            id,
            dbid,
            album: Some(format!("Album {id}")),
            ..Default::default()
        };
        track.set_thumbnails_from_data(png);
        reopened.tracks.push(track);
        reopened.playlists[0].track_ids.push(id);
    }
    reopened.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(
        (reopened.tracks[5].artwork_id, reopened.tracks[6].artwork_id),
        (71, 72)
    );
    reopened.tracks[5].artwork_id = 70;
    reopened.tracks[5].mhii_link = 70;
    reopened.tracks[6].artwork_id = 71;
    reopened.tracks[6].mhii_link = 71;
    reopened.tracks[0].set_thumbnails_from_data(png);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    let chain = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        chain
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [73, 65, 66, 68, 67, 70, 71]
    );
    let records =
        rpodlib::parse_photo_db(&std::fs::read(artwork_dir.join("ArtworkDB")).unwrap()).unwrap();
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 70)
            .unwrap()
            .dbid,
        47
    );
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 71)
            .unwrap()
            .dbid,
        48
    );
    assert!(!records.photos.iter().any(|image| image.id == 72));
    reopened.tracks[0].artwork_id = 65;
    reopened.tracks[0].mhii_link = 65;
    reopened.tracks[1].artwork_id = 73;
    reopened.tracks[1].mhii_link = 73;
    reopened.tracks[2].set_thumbnails_from_data(png);
    reopened.write_to_mountpoint_and_refresh().unwrap();
    let cycle = ItunesDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(
        cycle
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [65, 73, 74, 68, 67, 70, 71]
    );
    let records =
        rpodlib::parse_photo_db(&std::fs::read(artwork_dir.join("ArtworkDB")).unwrap()).unwrap();
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 65)
            .unwrap()
            .dbid,
        42
    );
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 73)
            .unwrap()
            .dbid,
        43
    );
    let library =
        rusqlite::Connection::open(itunes.join("iTunes Library.itlp/Library.itdb")).unwrap();
    for (dbid, id) in [
        (42, 65),
        (43, 73),
        (44, 74),
        (45, 68),
        (46, 67),
        (47, 70),
        (48, 71),
    ] {
        let actual: i64 = library
            .query_row(
                "SELECT artwork_cache_id FROM item WHERE pid = ?1",
                [dbid],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, id);
    }
    drop(library);
    let cdb_before = std::fs::read(itunes.join("iTunesCDB")).unwrap();
    let artwork_before = std::fs::read(artwork_dir.join("ArtworkDB")).unwrap();
    reopened.tracks[0].set_thumbnails_from_data(b"not an image");
    assert!(reopened.write_to_mountpoint_and_refresh().is_err());
    assert!(reopened.tracks[0].pending_artwork.is_some());
    assert_eq!(std::fs::read(itunes.join("iTunesCDB")).unwrap(), cdb_before);
    assert_eq!(
        std::fs::read(artwork_dir.join("ArtworkDB")).unwrap(),
        artwork_before
    );

    let plain_root =
        std::env::temp_dir().join(format!("rpod-plain-artwork-{}", std::process::id()));
    let plain_control = plain_root.join("iPod_Control");
    for name in ["iTunes", "Device", "Artwork"] {
        std::fs::create_dir_all(plain_control.join(name)).unwrap();
    }
    let extended = std::fs::read_to_string(device.join("SysInfoExtended"))
        .unwrap()
        .replacen(
            "<key>SQLiteDB</key><true/>",
            "<key>SQLiteDB</key><false/>",
            1,
        )
        .replace(
            "<key>DBVersion</key><integer>5</integer>",
            "<key>DBVersion</key><integer>2</integer>",
        );
    std::fs::write(
        plain_control.join("Device").join("SysInfoExtended"),
        extended,
    )
    .unwrap();
    let mut plain = ItunesDb::new();
    plain.mountpoint = Some(plain_root.clone());
    plain.playlists.push(reopened.playlists[0].clone());
    plain.playlists[0].track_ids = vec![1];
    let mut plain_track = Track {
        id: 1,
        dbid: 42,
        ..Default::default()
    };
    plain_track
        .set_thumbnails_from_pixels(
            Thumb::new_from_data(png)
                .encoded_preview(&processor)
                .unwrap(),
        )
        .unwrap();
    plain.tracks.push(plain_track);
    plain.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(plain.tracks[0].artwork_id, 64);
    assert!(plain_control.join("iTunes").join("iTunesDB").is_file());
    assert!(!plain_control.join("iTunes").join("iTunesCDB").exists());
    assert!(plain_control.join("Artwork").join("F1_1.ithmb").is_file());
    assert_eq!(
        std::fs::metadata(plain_control.join("Artwork/F2_1.ithmb"))
            .unwrap()
            .len(),
        18
    );
    assert_eq!(
        std::fs::metadata(plain_control.join("Artwork/F3_1.ithmb"))
            .unwrap()
            .len(),
        24
    );
    plain.tracks[0].set_thumbnails_from_data(png);
    plain.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(plain.tracks[0].artwork_id, 65);
    assert_eq!(
        ItunesDb::parse_from_mountpoint(&plain_root).unwrap().tracks[0].artwork_id,
        65
    );
    plain.tracks.push(Track {
        id: 2,
        dbid: 43,
        has_artwork: 1,
        artwork_count: 1,
        artwork_id: 65,
        mhii_link: 65,
        ..Default::default()
    });
    plain.playlists[0].track_ids.push(2);
    plain.tracks[0].set_thumbnails_from_data(png);
    plain.write_to_mountpoint_and_refresh().unwrap();
    let plain_reload = ItunesDb::parse_from_mountpoint(&plain_root).unwrap();
    assert_eq!(
        plain_reload
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [66, 65]
    );
    plain.tracks[0].album = Some("First album".into());
    plain.tracks[1].album = Some("Second album".into());
    plain.tracks[0].set_thumbnails_from_data(png);
    plain.tracks[1].set_thumbnails_from_data(png);
    plain.write_to_mountpoint_and_refresh().unwrap();
    let replaced_both = ItunesDb::parse_from_mountpoint(&plain_root).unwrap();
    assert_eq!(
        replaced_both
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [67, 68]
    );
    let mut extra = Track {
        id: 3,
        dbid: 44,
        ..Default::default()
    };
    extra.set_thumbnails_from_data(png);
    plain.tracks.push(extra);
    plain.playlists[0].track_ids.push(3);
    plain.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(plain.tracks[2].artwork_id, 69);
    plain.tracks[2].artwork_id = 67;
    plain.tracks[2].mhii_link = 67;
    plain.tracks[0].set_thumbnails_from_data(png);
    plain.write_to_mountpoint_and_refresh().unwrap();
    let reclaimed = ItunesDb::parse_from_mountpoint(&plain_root).unwrap();
    assert_eq!(
        reclaimed
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [70, 68, 67]
    );
    let records =
        rpodlib::parse_photo_db(&std::fs::read(plain_control.join("Artwork/ArtworkDB")).unwrap())
            .unwrap();
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 67)
            .unwrap()
            .dbid,
        44
    );
    assert!(!records.photos.iter().any(|image| image.id == 69));
    let replacement = records.photos.iter().find(|image| image.id == 70).unwrap();
    for item in replacement.thumbnail.as_ref().unwrap().ipod_items() {
        assert!(Thumb::ipod_get_filename(&plain_root, item).unwrap().is_file());
    }
    for (id, dbid) in [(4, 45), (5, 46)] {
        let mut track = Track {
            id,
            dbid,
            album: Some(format!("Album {id}")),
            ..Default::default()
        };
        track.set_thumbnails_from_data(png);
        plain.tracks.push(track);
        plain.playlists[0].track_ids.push(id);
    }
    plain.write_to_mountpoint_and_refresh().unwrap();
    assert_eq!(
        (plain.tracks[3].artwork_id, plain.tracks[4].artwork_id),
        (71, 72)
    );
    plain.tracks[3].artwork_id = 70;
    plain.tracks[3].mhii_link = 70;
    plain.tracks[4].artwork_id = 71;
    plain.tracks[4].mhii_link = 71;
    plain.tracks[0].set_thumbnails_from_data(png);
    plain.write_to_mountpoint_and_refresh().unwrap();
    let chain = ItunesDb::parse_from_mountpoint(&plain_root).unwrap();
    assert_eq!(
        chain
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [73, 68, 67, 70, 71]
    );
    let records =
        rpodlib::parse_photo_db(&std::fs::read(plain_control.join("Artwork/ArtworkDB")).unwrap())
            .unwrap();
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 70)
            .unwrap()
            .dbid,
        45
    );
    assert_eq!(
        records
            .photos
            .iter()
            .find(|image| image.id == 71)
            .unwrap()
            .dbid,
        46
    );
    assert!(!records.photos.iter().any(|image| image.id == 72));
    plain.tracks[0].artwork_id = 68;
    plain.tracks[0].mhii_link = 68;
    plain.tracks[1].artwork_id = 73;
    plain.tracks[1].mhii_link = 73;
    plain.tracks[2].set_thumbnails_from_data(png);
    plain.write_to_mountpoint_and_refresh().unwrap();
    let cycle = ItunesDb::parse_from_mountpoint(&plain_root).unwrap();
    assert_eq!(
        cycle
            .tracks
            .iter()
            .map(|track| track.artwork_id)
            .collect::<Vec<_>>(),
        [68, 73, 74, 70, 71]
    );
    let plain_db = std::fs::read(plain_control.join("iTunes/iTunesDB")).unwrap();
    let plain_art = std::fs::read(plain_control.join("Artwork/ArtworkDB")).unwrap();
    let mut duplicate = plain.clone();
    duplicate.tracks[0].set_thumbnails_from_data(png);
    duplicate.tracks[1].dbid = duplicate.tracks[0].dbid;
    assert!(duplicate.write_to_mountpoint().is_err());
    let mut missing = plain.clone();
    missing.tracks[0].set_thumbnails_from_data(png);
    missing.tracks[1].mhii_link = 123456;
    assert!(missing.write_to_mountpoint().is_err());
    assert_eq!(
        std::fs::read(plain_control.join("iTunes/iTunesDB")).unwrap(),
        plain_db
    );
    assert_eq!(
        std::fs::read(plain_control.join("Artwork/ArtworkDB")).unwrap(),
        plain_art
    );
    let parsed = rpodlib::parse_photo_db(&plain_art).unwrap();
    let mut duplicates: Vec<_> = parsed
        .photos
        .iter()
        .map(|image| image.as_ref().clone())
        .collect();
    let mut duplicate_record = duplicates[0].clone();
    duplicate_record.id = 900;
    duplicates.push(duplicate_record);
    let props = rpodlib::sysinfo::SysInfoProperties::from_file(
        plain_control.join("Device/SysInfoExtended"),
    )
    .unwrap();
    let corrupted =
        rpodlib::artworkdb::serialize_artwork_db(&duplicates, &props.cover_art_formats()).unwrap();
    std::fs::write(plain_control.join("Artwork/ArtworkDB"), &corrupted).unwrap();
    let mut duplicate_owner = plain.clone();
    duplicate_owner.tracks[0].set_thumbnails_from_data(png);
    assert!(duplicate_owner.write_to_mountpoint().is_err());
    assert_eq!(
        std::fs::read(plain_control.join("iTunes/iTunesDB")).unwrap(),
        plain_db
    );
    assert_eq!(
        std::fs::read(plain_control.join("Artwork/ArtworkDB")).unwrap(),
        corrupted
    );
    std::fs::write(plain_control.join("Artwork/ArtworkDB"), &plain_art).unwrap();
    plain.tracks[0].set_thumbnails_from_data(b"not an image");
    assert!(plain.write_to_mountpoint_and_refresh().is_err());
    assert_eq!(
        std::fs::read(plain_control.join("iTunes/iTunesDB")).unwrap(),
        plain_db
    );
    assert_eq!(
        std::fs::read(plain_control.join("Artwork/ArtworkDB")).unwrap(),
        plain_art
    );
    for (compressed, db_version) in [(false, 2), (false, 3), (true, 5)] {
        let sparse_root = std::env::temp_dir().join(format!(
            "rpod-sparse-artwork-{}-{compressed}-{db_version}",
            std::process::id()
        ));
        let control = sparse_root.join("iPod_Control");
        for name in ["iTunes", "Device", "Artwork"] {
            std::fs::create_dir_all(control.join(name)).unwrap();
        }
        let xml = format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>SQLiteDB</key><{}/><key>DBVersion</key><integer>{}</integer><key>SupportsSparseArtwork</key><true/>
            <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
            <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1</integer>
            <key>RenderWidth</key><integer>4</integer><key>RenderHeight</key><integer>4</integer>
            <key>PixelFormat</key><string>4C353635</string><key>Crop</key><true/></dict></array></dict></plist>"#,
            if compressed { "true" } else { "false" },
            db_version
        );
        std::fs::write(control.join("Device/SysInfoExtended"), xml).unwrap();
        let image_path = sparse_root.join("source.png");
        std::fs::write(&image_path, png).unwrap();
        let mut sparse = ItunesDb::new();
        sparse.mountpoint = Some(sparse_root.clone());
        sparse.playlists.push(plain.playlists[0].clone());
        sparse.playlists[0].track_ids = (1..=6).collect();
        for index in 0..6 {
            let mut track = Track {
                id: index + 1,
                dbid: u64::from(index) + 100,
                album: Some(
                    match index {
                        2 => "Other",
                        5 => "Album\0ignored",
                        _ => "Album",
                    }
                    .into(),
                ),
                ..Default::default()
            };
            if index < 3 || index == 5 {
                if db_version == 2 {
                    track.set_thumbnails_from_data(png);
                } else {
                    track
                        .set_thumbnails_from_pixels(
                            Thumb::new_from_data(png)
                                .encoded_preview(&processor)
                                .unwrap(),
                        )
                        .unwrap();
                }
            } else {
                assert!(track.set_thumbnails_from_file(image_path.to_str().unwrap()));
            }
            sparse.tracks.push(track);
        }
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let read = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            read.tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [64, 64, 65, 66, 66, 64]
        );
        assert_eq!(
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap()
                .photos
                .len(),
            3
        );
        let before_partial =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        let original_items = before_partial
            .photos
            .iter()
            .find(|image| image.id == 64)
            .unwrap()
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .to_vec();
        sparse.tracks[0].set_thumbnails_from_data(png);
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let partial = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            partial
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [67, 64, 65, 66, 66, 64]
        );
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 64)
                .unwrap()
                .dbid,
            101
        );
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 64)
                .unwrap()
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items(),
            original_items
        );
        for index in [0, 1] {
            sparse.tracks[index].set_thumbnails_from_data(png);
        }
        for index in [3, 4] {
            assert!(sparse.tracks[index].set_thumbnails_from_file(image_path.to_str().unwrap()));
        }
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let read = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            read.tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [68, 68, 65, 69, 69, 64]
        );
        assert_eq!(
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap()
                .photos
                .len(),
            4
        );
        if compressed {
            let library =
                rusqlite::Connection::open(control.join("iTunes/iTunes Library.itlp/Library.itdb"))
                    .unwrap();
            for (pid, expected) in [
                (100, 68),
                (101, 68),
                (102, 65),
                (103, 69),
                (104, 69),
                (105, 64),
            ] {
                let id: i64 = library
                    .query_row(
                        "SELECT artwork_cache_id FROM item WHERE pid = ?1",
                        [pid],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(id, expected);
            }
        }
        let prior =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        let old_68 = prior
            .photos
            .iter()
            .find(|image| image.id == 68)
            .unwrap()
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .to_vec();
        let old_69 = prior
            .photos
            .iter()
            .find(|image| image.id == 69)
            .unwrap()
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()
            .to_vec();
        let sysinfo_path = control.join("Device/SysInfoExtended");
        let no_sparse = std::fs::read_to_string(&sysinfo_path).unwrap().replace(
            "<key>SupportsSparseArtwork</key><true/>",
            "<key>SupportsSparseArtwork</key><false/>",
        );
        std::fs::write(&sysinfo_path, no_sparse).unwrap();
        sparse.tracks[2].set_thumbnails_from_data(png);
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let nonsparse = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            nonsparse
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [68, 71, 70, 69, 72, 64]
        );
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(records.photos.len(), 6);
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 71)
                .unwrap()
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items(),
            old_68
        );
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 72)
                .unwrap()
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items(),
            old_69
        );
        assert!(control.join("Artwork/F1_4.ithmb").is_file());
        assert!(!control.join("Artwork/F1_5.ithmb").exists());
        if compressed {
            let library =
                rusqlite::Connection::open(control.join("iTunes/iTunes Library.itlp/Library.itdb"))
                    .unwrap();
            for (pid, expected) in [
                (100, 68),
                (101, 71),
                (102, 70),
                (103, 69),
                (104, 72),
                (105, 64),
            ] {
                let id: i64 = library
                    .query_row(
                        "SELECT artwork_cache_id FROM item WHERE pid = ?1",
                        [pid],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(id, expected);
            }
        }
        let sparse_xml = std::fs::read_to_string(&sysinfo_path).unwrap().replace(
            "<key>SupportsSparseArtwork</key><false/>",
            "<key>SupportsSparseArtwork</key><true/>",
        );
        std::fs::write(&sysinfo_path, sparse_xml).unwrap();
        sparse.tracks.push(Track {
            id: 7,
            dbid: 106,
            has_artwork: 1,
            artwork_count: 1,
            artwork_id: 70,
            mhii_link: 70,
            ..Default::default()
        });
        sparse.playlists[0].track_ids.push(7);
        for index in [0, 2] {
            sparse.tracks[index].album = Some("Shared replacement".into());
            sparse.tracks[index].set_thumbnails_from_data(png);
        }
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let result = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            result
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [73, 71, 73, 69, 72, 64, 70]
        );
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 70)
                .unwrap()
                .dbid,
            106
        );
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 73)
                .unwrap()
                .dbid,
            100
        );

        let mountpoint = std::ffi::CString::new(sparse_root.to_str().unwrap()).unwrap();
        // SAFETY: the C string and image bytes remain live for each call; the
        // returned handle is uniquely owned until it is freed below.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_itunesdb_parse_from_mountpoint(mountpoint.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_track_set_thumbnails_from_data(
                    handle,
                    1,
                    png.as_ptr(),
                    png.len()
                ),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_write_to_mountpoint_and_refresh(handle),
                1
            );
            let first = rpodlib::ffi::rpodlib_itunesdb_track_at(handle, 0);
            let third = rpodlib::ffi::rpodlib_itunesdb_track_at(handle, 2);
            assert_eq!(rpodlib::ffi::rpodlib_track_artwork_id(first), 74);
            assert_eq!(rpodlib::ffi::rpodlib_track_artwork_id(third), 73);
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_write_to_mountpoint_and_refresh(handle),
                1
            );
            rpodlib::ffi::rpodlib_itunesdb_free(handle);
        }
        sparse = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            sparse
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [74, 71, 73, 69, 72, 64, 70]
        );
        assert!(!control.join("Artwork/F1_7.ithmb").exists());
        sparse.tracks.push(Track {
            id: 8,
            dbid: 107,
            has_artwork: 1,
            artwork_count: 1,
            artwork_id: 73,
            mhii_link: 73,
            ..Default::default()
        });
        sparse.playlists[0].track_ids.push(8);
        sparse.write_to_mountpoint().unwrap();
        sparse.tracks[2].remove_thumbnails();
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let removed = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(removed.tracks[2].artwork_id, 0);
        assert_eq!(removed.tracks[7].artwork_id, 73);
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 73)
                .unwrap()
                .dbid,
            107
        );
        assert!(!control.join("Artwork/F1_7.ithmb").exists());
        if compressed {
            let library =
                rusqlite::Connection::open(control.join("iTunes/iTunes Library.itlp/Library.itdb"))
                    .unwrap();
            for (pid, expected) in [(102, 0), (107, 73)] {
                let id: i64 = library
                    .query_row(
                        "SELECT artwork_cache_id FROM item WHERE pid = ?1",
                        [pid],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(id, expected);
            }
        }
        sparse.tracks[7].remove_thumbnails();
        sparse.write_to_mountpoint_and_refresh().unwrap();
        let removed = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(removed.tracks[7].artwork_id, 0);
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert!(!records.photos.iter().any(|image| image.id == 73));
        assert!(!control.join("Artwork/F1_7.ithmb").exists());
        for index in [3, 5] {
            sparse.tracks[index].artwork_id = 74;
            sparse.tracks[index].mhii_link = 74;
        }
        sparse.write_to_mountpoint().unwrap();
        let no_sparse = std::fs::read_to_string(&sysinfo_path).unwrap().replace(
            "<key>SupportsSparseArtwork</key><true/>",
            "<key>SupportsSparseArtwork</key><false/>",
        );
        std::fs::write(&sysinfo_path, no_sparse).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shared_removal_without_gdk_child", "--nocapture"])
            .env("RPODLIB_REMOVAL_FIXTURE", &sparse_root)
            .env_remove("RPODLIB_GDK_PIXBUF_PATH")
            .env_remove("RPODLIB_GOBJECT_PATH")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "removal without GdkPixbuf failed: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        sparse = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        let split = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            split
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [0, 71, 0, 74, 72, 75, 70, 0]
        );
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        let original = records.photos.iter().find(|image| image.id == 74).unwrap();
        let copy = records.photos.iter().find(|image| image.id == 75).unwrap();
        assert_eq!(
            original.thumbnail.as_ref().unwrap().ipod_items(),
            copy.thumbnail.as_ref().unwrap().ipod_items()
        );
        assert!(!control.join("Artwork/F1_7.ithmb").exists());
        let sparse_xml = std::fs::read_to_string(&sysinfo_path).unwrap().replace(
            "<key>SupportsSparseArtwork</key><false/>",
            "<key>SupportsSparseArtwork</key><true/>",
        );
        std::fs::write(&sysinfo_path, sparse_xml).unwrap();
        sparse.tracks[1].artwork_id = 74;
        sparse.tracks[1].mhii_link = 74;
        sparse.tracks[6].artwork_id = 71;
        sparse.tracks[6].mhii_link = 71;
        sparse.write_to_mountpoint().unwrap();
        let changed =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(
            changed
                .photos
                .iter()
                .find(|image| image.id == 71)
                .unwrap()
                .dbid,
            106
        );
        assert!(!changed.photos.iter().any(|image| image.id == 70));
        assert_eq!(
            changed
                .photos
                .iter()
                .find(|image| image.id == 74)
                .unwrap()
                .dbid,
            103
        );
        assert!(!control.join("Artwork/F1_7.ithmb").exists());
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shared_removal_without_gdk_child", "--nocapture"])
            .env("RPODLIB_REMOVAL_FIXTURE", &sparse_root)
            .env("RPODLIB_REMOVAL_ACTION", "delete")
            .env_remove("RPODLIB_GDK_PIXBUF_PATH")
            .env_remove("RPODLIB_GOBJECT_PATH")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "owner deletion without GdkPixbuf failed: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
        sparse = ItunesDb::parse_from_mountpoint(&sparse_root).unwrap();
        assert_eq!(
            sparse
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [0, 74, 0, 72, 75, 71, 0]
        );
        let records =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 74)
                .unwrap()
                .dbid,
            101
        );
        assert_eq!(
            records
                .photos
                .iter()
                .find(|image| image.id == 71)
                .unwrap()
                .dbid,
            106
        );
        assert!(!control.join("Artwork/F1_7.ithmb").exists());
        let art_before = std::fs::read(control.join("Artwork/ArtworkDB")).unwrap();
        let mut names_before: Vec<_> = std::fs::read_dir(control.join("Artwork"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names_before.sort();
        let main_path = control.join(if compressed {
            "iTunes/iTunesCDB"
        } else {
            "iTunes/iTunesDB"
        });
        let main_before = std::fs::read(&main_path).unwrap();
        let library_path = control.join("iTunes/iTunes Library.itlp/Library.itdb");
        let library_before = if compressed {
            Some(std::fs::read(&library_path).unwrap())
        } else {
            None
        };
        let blocked = control.join("iTunes/iTunesDB");
        let saved = control.join("iTunes/iTunesDB.saved");
        std::fs::rename(&blocked, &saved).unwrap();
        std::fs::create_dir(&blocked).unwrap();
        let mut failed = sparse.clone();
        failed.tracks[0].set_thumbnails_from_data(png);
        assert!(failed.write_to_mountpoint_and_refresh().is_err());
        assert!(failed.tracks[0].pending_artwork.is_some());
        assert_eq!(
            std::fs::read(control.join("Artwork/ArtworkDB")).unwrap(),
            art_before
        );
        let mut names_after: Vec<_> = std::fs::read_dir(control.join("Artwork"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names_after.sort();
        assert_eq!(names_after, names_before);
        if compressed {
            assert_eq!(std::fs::read(&main_path).unwrap(), main_before);
        }
        if let Some(expected) = library_before {
            assert_eq!(std::fs::read(library_path).unwrap(), expected);
        }
        std::fs::remove_dir(&blocked).unwrap();
        std::fs::rename(&saved, &blocked).unwrap();
        assert_eq!(std::fs::read(&main_path).unwrap(), main_before);
        std::fs::remove_dir_all(sparse_root).unwrap();
    }
    for (compressed, version) in [(false, 2), (false, 3), (true, 5)] {
        let logical_root = std::env::temp_dir().join(format!(
            "rpod-logical-uyvy-{}-{version}",
            std::process::id()
        ));
        let control = logical_root.join("iPod_Control");
        for name in ["iTunes", "Device", "Artwork"] {
            std::fs::create_dir_all(control.join(name)).unwrap();
        }
        let xml = format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>SQLiteDB</key><{}/><key>DBVersion</key><integer>{version}</integer><key>SupportsSparseArtwork</key><true/>
            <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
            <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1</integer>
            <key>RenderWidth</key><integer>4</integer><key>RenderHeight</key><integer>4</integer>
            <key>PixelFormat</key><string>32767579</string><key>Crop</key><true/></dict></array></dict></plist>"#,
            if compressed { "true" } else { "false" }
        );
        std::fs::write(control.join("Device/SysInfoExtended"), xml).unwrap();
        let format = ArtworkFormat {
            format_id: 1,
            width: 4,
            height: 4,
            format: ThumbFormat::UyvyBe,
            padding: 0,
            crop: true,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 0,
        };
        let mut builder = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        let thumb = rpodlib::Thumb::new_from_data(png);
        let item = builder
            .push_thumb_logical_uyvy(&processor, &thumb, 3, 3)
            .unwrap();
        assert_eq!((item.width, item.height, item.size), (3, 3, 32));
        let bytes = builder.as_bytes().to_vec();
        let native = Thumb::new_from_pixels(thumb.encoded_preview(&processor).unwrap()).unwrap();
        let mut native_builder = IthmbBuilder::new(format.clone(), 1, IthmbKind::Artwork).unwrap();
        assert_eq!(
            native_builder
                .push_thumb_logical_uyvy(&processor, &native, 3, 3)
                .unwrap(),
            item
        );
        assert_eq!(native_builder.as_bytes(), bytes);
        let record = rpodlib::Artwork {
            id: 64,
            dbid: 42,
            artwork_size: png.len() as u32,
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: vec![item.clone()],
                rotation: 0,
            }),
            ..Default::default()
        };
        let generated = rpodlib::artworkdb::GeneratedArtwork {
            database: rpodlib::artworkdb::serialize_artwork_db(&[record.clone()], &[format])
                .unwrap(),
            files: vec![rpodlib::artworkdb::GeneratedIthmb {
                filename: builder.filename().to_owned(),
                bytes: bytes.clone(),
            }],
            records: vec![record],
        };
        generated.install_new(&control.join("Artwork")).unwrap();
        let mut db = ItunesDb::new();
        db.mountpoint = Some(logical_root.clone());
        db.playlists.push(plain.playlists[0].clone());
        db.playlists[0].track_ids = vec![1, 2];
        for (id, dbid) in [(1, 42), (2, 43)] {
            db.tracks.push(Track {
                id,
                dbid,
                has_artwork: 1,
                artwork_count: 1,
                artwork_id: 64,
                mhii_link: 64,
                ..Default::default()
            });
        }
        db.write_to_mountpoint_and_refresh().unwrap();
        let loaded = ItunesDb::parse_from_mountpoint(&logical_root).unwrap();
        assert_eq!(
            loaded
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [64, 64]
        );
        let parsed =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(
            parsed.photos[0].thumbnail.as_ref().unwrap().ipod_items(),
            &[item]
        );
        assert_eq!(
            std::fs::read(control.join("Artwork/F1_1.ithmb")).unwrap(),
            bytes
        );
        db.tracks[0]
            .set_thumbnails_from_pixels(
                Thumb::new_from_data(png)
                    .encoded_preview(&processor)
                    .unwrap(),
            )
            .unwrap();
        db.uyvy_logical_sizes.insert(1, (5, 3));
        assert!(db.write_to_mountpoint_and_refresh().is_err());
        assert!(!control.join("Artwork/F1_2.ithmb").exists());
        db.uyvy_logical_sizes.clear();
        db.uyvy_logical_sizes.insert(99, (3, 3));
        assert!(db.write_to_mountpoint_and_refresh().is_err());
        assert!(!control.join("Artwork/F1_2.ithmb").exists());
        db.uyvy_logical_sizes.clear();
        db.uyvy_logical_sizes.insert(1, (3, 3));
        db.write_to_mountpoint_and_refresh().unwrap();
        let loaded = ItunesDb::parse_from_mountpoint(&logical_root).unwrap();
        assert_eq!(
            loaded
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [65, 64]
        );
        assert_eq!(
            std::fs::read(control.join("Artwork/F1_1.ithmb")).unwrap(),
            bytes
        );
        assert_eq!(
            std::fs::read(control.join("Artwork/F1_2.ithmb")).unwrap(),
            bytes
        );
        let parsed =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        let item = &parsed
            .photos
            .iter()
            .find(|image| image.id == 65)
            .unwrap()
            .thumbnail
            .as_ref()
            .unwrap()
            .ipod_items()[0];
        assert_eq!((item.width, item.height, item.size), (3, 3, 32));
        if compressed {
            let library =
                rusqlite::Connection::open(control.join("iTunes/iTunes Library.itlp/Library.itdb"))
                    .unwrap();
            for (pid, expected) in [(42, 65), (43, 64)] {
                let id: i64 = library
                    .query_row(
                        "SELECT artwork_cache_id FROM item WHERE pid = ?1",
                        [pid],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(id, expected);
            }
        }
        let mountpoint = std::ffi::CString::new(logical_root.to_str().unwrap()).unwrap();
        // SAFETY: the C string and image bytes remain live, and the handle is
        // uniquely borrowed until it is freed.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_itunesdb_parse_from_mountpoint(mountpoint.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_set_uyvy_logical_size(handle, 1, 0, 3),
                0
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_set_uyvy_logical_size(handle, 1, 3, 3),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_track_set_thumbnails_from_data(
                    handle,
                    1,
                    png.as_ptr(),
                    png.len()
                ),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_write_to_mountpoint_and_refresh(handle),
                1
            );
            let track = rpodlib::ffi::rpodlib_itunesdb_track_at(handle, 0);
            assert_eq!(rpodlib::ffi::rpodlib_track_artwork_id(track), 66);
            assert_eq!(
                rpodlib::ffi::rpodlib_itunesdb_set_uyvy_logical_size(handle, 1, 0, 0),
                1
            );
            rpodlib::ffi::rpodlib_itunesdb_free(handle);
        }
        assert_eq!(
            std::fs::read(control.join("Artwork/F1_3.ithmb")).unwrap(),
            bytes
        );
        let fresh_root = std::env::temp_dir().join(format!(
            "rpod-auto-logical-uyvy-{}-{version}",
            std::process::id()
        ));
        let fresh_control = fresh_root.join("iPod_Control");
        for name in ["iTunes", "Device", "Artwork"] {
            std::fs::create_dir_all(fresh_control.join(name)).unwrap();
        }
        std::fs::copy(
            control.join("Device/SysInfoExtended"),
            fresh_control.join("Device/SysInfoExtended"),
        )
        .unwrap();
        let mut fresh = ItunesDb::new();
        fresh.mountpoint = Some(fresh_root.clone());
        fresh.uyvy_logical_sizes.insert(1, (3, 3));
        fresh.playlists.push(plain.playlists[0].clone());
        fresh.playlists[0].track_ids = vec![1, 2];
        for (id, dbid) in [(1, 42), (2, 43)] {
            let mut track = Track {
                id,
                dbid,
                ..Default::default()
            };
            track.set_thumbnails_from_data(png);
            fresh.tracks.push(track);
        }
        fresh.write_to_mountpoint_and_refresh().unwrap();
        assert_eq!(
            fresh
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [64, 64]
        );
        assert_eq!(
            std::fs::read(fresh_control.join("Artwork/F1_1.ithmb")).unwrap(),
            bytes
        );
        let parsed = rpodlib::parse_photo_db(
            &std::fs::read(fresh_control.join("Artwork/ArtworkDB")).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.photos.len(), 1);
        let item = &parsed.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0];
        assert_eq!((item.width, item.height, item.size), (3, 3, 32));
        std::fs::remove_dir_all(fresh_root).unwrap();
        std::fs::remove_dir_all(logical_root).unwrap();
    }
    for (compressed, version) in [(false, 2), (false, 3), (true, 5)] {
        let paths_root = std::env::temp_dir().join(format!(
            "rpod-sparse-paths-{}-{version}",
            std::process::id()
        ));
        let control = paths_root.join("iPod_Control");
        for name in ["iTunes", "Device", "Artwork"] {
            std::fs::create_dir_all(control.join(name)).unwrap();
        }
        let xml = format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>SQLiteDB</key><{}/><key>DBVersion</key><integer>{version}</integer><key>SupportsSparseArtwork</key><true/>
            <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
            <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1</integer>
            <key>RenderWidth</key><integer>4</integer><key>RenderHeight</key><integer>4</integer>
            <key>PixelFormat</key><string>4C353635</string><key>Crop</key><true/></dict></array></dict></plist>"#,
            if compressed { "true" } else { "false" }
        );
        std::fs::write(control.join("Device/SysInfoExtended"), xml).unwrap();
        let image_path = paths_root.join("source.png");
        std::fs::write(&image_path, png).unwrap();
        let normal = image_path.to_str().unwrap();
        let dot = format!(
            "{}{sep}.{sep}source.png",
            paths_root.display(),
            sep = std::path::MAIN_SEPARATOR
        );
        assert_eq!(std::path::Path::new(normal), std::path::Path::new(&dot));
        assert_ne!(normal, dot);
        let mut db = ItunesDb::new();
        db.mountpoint = Some(paths_root.clone());
        db.playlists.push(plain.playlists[0].clone());
        db.playlists[0].track_ids = vec![1, 2];
        for (id, dbid, path) in [(1, 42, normal), (2, 43, dot.as_str())] {
            let mut track = Track {
                id,
                dbid,
                album: Some("Album".into()),
                ..Default::default()
            };
            assert!(track.set_thumbnails_from_file(path));
            db.tracks.push(track);
        }
        db.write_to_mountpoint_and_refresh().unwrap();
        assert_eq!(
            db.tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [64, 65]
        );
        for track in &mut db.tracks {
            assert!(track.set_thumbnails_from_file(normal));
        }
        db.write_to_mountpoint_and_refresh().unwrap();
        let loaded = ItunesDb::parse_from_mountpoint(&paths_root).unwrap();
        assert_eq!(
            loaded
                .tracks
                .iter()
                .map(|track| track.artwork_id)
                .collect::<Vec<_>>(),
            [66, 66]
        );
        let artwork =
            rpodlib::parse_photo_db(&std::fs::read(control.join("Artwork/ArtworkDB")).unwrap())
                .unwrap();
        assert_eq!(artwork.photos.len(), 1);
        if compressed {
            let library =
                rusqlite::Connection::open(control.join("iTunes/iTunes Library.itlp/Library.itdb"))
                    .unwrap();
            for pid in [42, 43] {
                let id: i64 = library
                    .query_row(
                        "SELECT artwork_cache_id FROM item WHERE pid = ?1",
                        [pid],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(id, 66);
            }
        }
        std::fs::remove_dir_all(paths_root).unwrap();
    }
    for compressed in [false, true] {
        let odd_root =
            std::env::temp_dir().join(format!("rpod-odd-uyvy-{}-{compressed}", std::process::id()));
        let odd_control = odd_root.join("iPod_Control");
        for name in ["iTunes", "Device", "Artwork"] {
            std::fs::create_dir_all(odd_control.join(name)).unwrap();
        }
        let xml = format!(
            r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>SQLiteDB</key><{}/><key>DBVersion</key><integer>{}</integer>
            <key>FireWireGUID</key><string>00112233445566778899aabbccddeeff00112233</string>
            <key>AlbumArt</key><array><dict><key>FormatId</key><integer>1</integer>
            <key>RenderWidth</key><integer>3</integer><key>RenderHeight</key><integer>2</integer>
            <key>PixelFormat</key><string>32767579</string><key>RowBytesAlignment</key><integer>4</integer>
            <key>DisplayWidth</key><integer>3</integer><key>Crop</key><true/></dict></array></dict></plist>"#,
            if compressed { "true" } else { "false" },
            if compressed { 5 } else { 2 }
        );
        std::fs::write(odd_control.join("Device/SysInfoExtended"), xml).unwrap();
        let mut odd_db = ItunesDb::new();
        odd_db.mountpoint = Some(odd_root.clone());
        odd_db.playlists.push(plain.playlists[0].clone());
        odd_db.playlists[0].track_ids = vec![1];
        odd_db.tracks.push(Track {
            id: 1,
            dbid: 42,
            ..Default::default()
        });
        odd_db.write_to_mountpoint().unwrap();
        let main = odd_control.join(if compressed {
            "iTunes/iTunesCDB"
        } else {
            "iTunes/iTunesDB"
        });
        let before = std::fs::read(&main).unwrap();
        let mut missing_database = odd_db.clone();
        missing_database.tracks[0].set_thumbnails_from_data(png);
        missing_database.tracks.push(Track {
            id: 2,
            dbid: 43,
            has_artwork: 1,
            artwork_id: 64,
            mhii_link: 64,
            ..Default::default()
        });
        assert!(missing_database
            .write_to_mountpoint()
            .unwrap_err()
            .to_string()
            .contains("requires an ArtworkDB"));
        assert_eq!(std::fs::read(&main).unwrap(), before);
        odd_db.tracks[0].set_thumbnails_from_data(png);
        let error = odd_db
            .write_to_mountpoint_and_refresh()
            .unwrap_err()
            .to_string();
        assert!(error.contains("even UYVY width"), "{error}");
        odd_db.uyvy_logical_sizes.insert(1, (3, 2));
        let error = odd_db
            .write_to_mountpoint_and_refresh()
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("do not match the device's even physical canvas"),
            "{error}"
        );
        assert_eq!(std::fs::read(main).unwrap(), before);
        assert!(odd_db.tracks[0].pending_artwork.is_some());
        assert_eq!(
            std::fs::read_dir(odd_control.join("Artwork"))
                .unwrap()
                .count(),
            0
        );
        std::fs::remove_dir_all(odd_root).unwrap();
    }
    std::fs::remove_dir_all(plain_root).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_removal_without_gdk_child() {
    let Some(root) = std::env::var_os("RPODLIB_REMOVAL_FIXTURE") else {
        return;
    };
    let mut db = ItunesDb::parse_from_mountpoint(PathBuf::from(root)).unwrap();
    if std::env::var_os("RPODLIB_REMOVAL_ACTION").is_some() {
        let removed = db.tracks.remove(3);
        for playlist in &mut db.playlists {
            playlist.track_ids.retain(|id| *id != removed.id);
        }
    } else {
        db.tracks[0].remove_thumbnails();
    }
    db.write_to_mountpoint_and_refresh().unwrap();
}

#[test]
fn right_angle_rotations_match_c_gdk_pixbuf() {
    let path = std::env::var_os("RPODLIB_GDK_PIXBUF_PATH")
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
    let Some(path) = path else {
        eprintln!("GdkPixbuf not found; set RPODLIB_GDK_PIXBUF_PATH to run this differential test");
        return;
    };
    let pixels = [
        1, 0, 0, 11, 2, 0, 0, 12, 9, 9, 9, 9, 3, 0, 0, 13, 4, 0, 0, 14, 9, 9, 9, 9, 5, 0, 0, 15, 6,
        0, 0, 16,
    ];
    let image = ThumbnailPixels {
        pixels: &pixels,
        width: 2,
        height: 3,
        row_stride: 12,
        layout: PixelLayout::Rgba,
    };
    for (mode, rotation) in [
        ("rotate0", ThumbnailRotation::None),
        ("rotate90", ThumbnailRotation::Counterclockwise90),
        ("rotate180", ThumbnailRotation::HalfTurn),
        ("rotate270", ThumbnailRotation::Counterclockwise270),
    ] {
        assert_eq!(
            rotate_thumbnail_pixels(&image, rotation).unwrap().pixels,
            run_oracle_with_glib(mode, &[], Some(&path)),
            "{mode}"
        );
    }
}

#[test]
fn glib_collator_matches_c_glib_in_current_locale() {
    let path = std::env::var_os("RPODLIB_GLIB_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            [
                r"C:\Program Files\GIMP 2\bin\libglib-2.0-0.dll",
                "/lib/x86_64-linux-gnu/libglib-2.0.so.0",
                "/usr/lib/x86_64-linux-gnu/libglib-2.0.so.0",
            ]
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())
        });
    let Some(path) = path else {
        eprintln!("GLib not found; set RPODLIB_GLIB_PATH to run this differential test");
        return;
    };
    let collator = rpodlib::sqlite::LibraryCollator::from_glib(&path).unwrap();
    for (left, right) in [
        ("alpha", "beta"),
        ("Äpfel", "Zebra"),
        ("café", "cafe"),
        ("a", "a"),
    ] {
        let input = format!("{left}\0{right}\0");
        let output = run_oracle_with_glib("collate", input.as_bytes(), Some(&path));
        let c_result: i32 = std::str::from_utf8(&output)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(
            collator.compare(left, right),
            c_result.cmp(&0),
            "{left:?} / {right:?}"
        );
    }
}

#[test]
fn packed_rgb_thumbnails_match_c_packer() {
    let pixels = [
        255, 0, 0, 0, 0, 255, 0, 128, 0, 0, 255, 255, 88, 99, 77, 66, 14, 25, 36, 19, 127, 128,
        129, 20, 250, 245, 240, 30, 66, 77, 88, 99,
    ];
    let image = ThumbnailPixels {
        pixels: &pixels,
        width: 3,
        height: 2,
        row_stride: 16,
        layout: PixelLayout::Rgba,
    };
    for (mode, pixel_format) in [
        ("565le", ThumbFormat::Rgb565Le),
        ("565be", ThumbFormat::Rgb565Be),
        ("555le", ThumbFormat::Rgb555Le),
        ("555be", ThumbFormat::Rgb555Be),
    ] {
        let format = ArtworkFormat {
            format_id: 1,
            width: 5,
            height: 4,
            format: pixel_format,
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [31, 63, 127, 254],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 16,
        };
        assert_eq!(
            pack_rgb_thumbnail(&image, &format, 1, 1).unwrap(),
            run_oracle(mode, &[]),
            "{mode}"
        );
    }
    let format = ArtworkFormat {
        format_id: 1,
        width: 5,
        height: 4,
        format: ThumbFormat::Rgb565Le,
        padding: 72,
        crop: false,
        rotation: 0,
        back_color: [31, 63, 127, 254],
        display_width: 0,
        interlaced: false,
        color_adjustment: 0,
        gamma: 1.0,
        associated_format: 0,
        row_bytes_alignment: 16,
    };
    let mut file = IthmbBuilder::new(format, 1, IthmbKind::Artwork).unwrap();
    let first = file.push(&image).unwrap();
    let second = file.push(&image).unwrap();
    assert_eq!((first.offset, first.size, second.offset), (0, 64, 72));
    assert_eq!(file.as_bytes(), run_oracle("565le_slots", &[]));
}

#[test]
fn rgb888_matches_c_truncation_and_endianness() {
    let pixels = [
        255, 0, 0, 0, 0, 255, 0, 128, 0, 0, 255, 255, 88, 99, 77, 66, 14, 25, 36, 19, 127, 128,
        129, 20, 250, 245, 240, 30, 66, 77, 88, 99,
    ];
    let image = ThumbnailPixels {
        pixels: &pixels,
        width: 3,
        height: 2,
        row_stride: 16,
        layout: PixelLayout::Rgba,
    };
    for (mode, pixel_format) in [
        ("888le", ThumbFormat::Rgb888Le),
        ("888be", ThumbFormat::Rgb888Be),
    ] {
        let format = ArtworkFormat {
            format_id: 1,
            width: 5,
            height: 4,
            format: pixel_format,
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [31, 63, 127, 254],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 16,
        };
        assert_eq!(
            pack_rgb888_thumbnail(&image, &format, 1, 1).unwrap(),
            run_oracle(mode, &[])
        );
    }
}

#[test]
fn recursive_rgb555_matches_c_quadrant_layout() {
    let pixels: Vec<u8> = (0..16).flat_map(|i| [i * 13, i * 7, i * 3]).collect();
    let image = ThumbnailPixels {
        pixels: &pixels,
        width: 4,
        height: 4,
        row_stride: 12,
        layout: PixelLayout::Rgb,
    };
    for (mode, pixel_format) in [
        ("rec555le", ThumbFormat::RecRgb555Le),
        ("rec555be", ThumbFormat::RecRgb555Be),
    ] {
        let format = ArtworkFormat {
            format_id: 1,
            width: 4,
            height: 4,
            format: pixel_format,
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 0,
        };
        assert_eq!(
            pack_rgb_thumbnail(&image, &format, 0, 0).unwrap(),
            run_oracle(mode, &[])
        );
    }
}

#[test]
fn recursive_rgb555_odd_and_aligned_layouts_match_c_initialized_bytes() {
    for (mode, side, aligned) in [
        ("rec555oddle", 3, 3),
        ("rec555oddalignedle", 3, 5),
        ("rec555alignedbe", 4, 6),
    ] {
        let pixels: Vec<u8> = (0..side * side)
            .flat_map(|i| [(i * 13) as u8, (i * 7) as u8, (i * 3) as u8])
            .collect();
        let image = ThumbnailPixels {
            pixels: &pixels,
            width: side,
            height: side,
            row_stride: side * 3,
            layout: PixelLayout::Rgb,
        };
        let format = ArtworkFormat {
            format_id: 1,
            width: side as i32,
            height: side as i32,
            format: if mode.ends_with("le") {
                ThumbFormat::RecRgb555Le
            } else {
                ThumbFormat::RecRgb555Be
            },
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: (aligned * 2) as i32,
        };
        let packed = pack_rgb_thumbnail(&image, &format, 0, 0).unwrap();
        let oracle = run_oracle(mode, &[]);
        assert_eq!(&packed[..side * side * 2], oracle);
        assert!(packed[side * side * 2..].iter().all(|byte| *byte == 0));
    }
}

#[test]
fn full_canvas_yuv_matches_c_packing() {
    let pixels: Vec<u8> = (0..16).flat_map(|i| [i * 13, i * 7, i * 3, 255]).collect();
    let image = ThumbnailPixels {
        pixels: &pixels,
        width: 4,
        height: 4,
        row_stride: 16,
        layout: PixelLayout::Rgba,
    };
    for (mode, pixel_format) in [
        ("i420", ThumbFormat::I420Le),
        ("i420", ThumbFormat::I420Be),
        ("uyvy", ThumbFormat::UyvyLe),
        ("uyvy", ThumbFormat::UyvyBe),
    ] {
        let format = ArtworkFormat {
            format_id: 1,
            width: 4,
            height: 4,
            format: pixel_format,
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 0,
        };
        let packed = pack_yuv_thumbnail(&image, &format, 0, 0).unwrap();
        let c = run_oracle(mode, &[]);
        let meaningful = if mode == "i420" { 24 } else { 32 };
        assert_eq!(&packed[..meaningful], &c[..meaningful], "{mode}");
        if mode == "i420" {
            assert_eq!(&packed[24..], &[0; 8]);
        }
        assert!(pack_yuv_thumbnail(&image, &format, 1, 0).is_err());
    }
}

#[test]
fn bounded_odd_yuv_layouts_match_c_offsets() {
    for (mode, width, height, pixel_format) in [
        ("i420oddwidth", 3, 4, ThumbFormat::I420Le),
        ("i420oddheight", 4, 3, ThumbFormat::I420Be),
        ("i420oddwidthoddheight", 3, 3, ThumbFormat::I420Le),
        ("uyvyoddheight", 4, 3, ThumbFormat::UyvyBe),
    ] {
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|i| [(i * 13) as u8, (i * 7) as u8, (i * 3) as u8, 255])
            .collect();
        let image = ThumbnailPixels {
            pixels: &pixels,
            width,
            height,
            row_stride: width * 4,
            layout: PixelLayout::Rgba,
        };
        let format = ArtworkFormat {
            format_id: 1,
            width: width as i32,
            height: height as i32,
            format: pixel_format,
            padding: 0,
            crop: false,
            rotation: 0,
            back_color: [0; 4],
            display_width: 0,
            interlaced: false,
            color_adjustment: 0,
            gamma: 1.0,
            associated_format: 0,
            row_bytes_alignment: 0,
        };
        let packed = run_oracle(mode, &[]);
        assert_eq!(
            pack_yuv_thumbnail(&image, &format, 0, 0).unwrap(),
            packed,
            "{mode}"
        );
        let record = rpodlib::IpodImageItem {
            format,
            offset: 0,
            size: packed.len() as u32,
            width: width as i16,
            height: height as i16,
            horizontal_padding: 0,
            vertical_padding: 0,
        };
        let rgb = record.decode_ithmb(&packed).unwrap();
        assert_eq!(rgb.pixels.len(), width * height * 3);
    }
}

#[test]
fn padded_odd_uyvy_matches_c_even_physical_canvas() {
    let pixels: Vec<u8> = (0..9).flat_map(|i| [i * 13, i * 7, i * 3, 255]).collect();
    let image = ThumbnailPixels {
        pixels: &pixels,
        width: 3,
        height: 3,
        row_stride: 12,
        layout: PixelLayout::Rgba,
    };
    let format = ArtworkFormat {
        format_id: 1,
        width: 3,
        height: 3,
        format: ThumbFormat::UyvyBe,
        padding: 0,
        crop: false,
        rotation: 0,
        back_color: [0; 4],
        display_width: 0,
        interlaced: false,
        color_adjustment: 0,
        gamma: 1.0,
        associated_format: 0,
        row_bytes_alignment: 0,
    };
    let output = pack_uyvy_padded_canvas(&image, &format, 0, 0).unwrap();
    assert_eq!(
        (
            output.logical_width,
            output.logical_height,
            output.stored_width,
            output.stored_height
        ),
        (3, 3, 4, 4)
    );
    assert_eq!(output.bytes, run_oracle("uyvypadded", &[]));
}

#[test]
fn photo_append_boundary_matches_c_writer() {
    for (input, expected) in [
        ("0 12 4 10", "12"),
        ("8 12 4 10", "4"),
        ("10 12 4 10", "0"),
        ("4 4 4 10", "4"),
    ] {
        assert_eq!(
            run_oracle("photo_append_limit", input.as_bytes()),
            expected.as_bytes()
        );
    }
}

#[test]
fn photo_multiple_existing_file_rollover_matches_c_model() {
    // The Rust installer test uses the same slot sequence and synthetic limit.
    let input = b"AAAACCCCEEEEFFFFDDDDGGGGHHHHIIIIJJJJKKKK";
    assert_eq!(
        run_oracle("photo_rollover_files", input),
        b"AAAACCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKKKK"
    );
}

#[test]
fn photo_metadata_only_writes_discovered_formats_like_c() {
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-format-list-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict><dict><key>FormatId</key><integer>11</integer><key>RenderWidth</key><integer>3</integer><key>RenderHeight</key><integer>2</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.write_to_mountpoint().unwrap();
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        let records = loaded
            .file_formats
            .iter()
            .map(|(id, size)| format!("{id}:{size}\n"))
            .collect::<String>();
        assert_eq!(
            records,
            String::from_utf8(run_oracle("photo_format_list", &[]))
                .unwrap()
                .replace('\r', "")
        );
        let bytes = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        let tag = if order == rpodlib::ByteOrder::Big {
            b"flhm"
        } else {
            b"mhlf"
        };
        let start = bytes.windows(4).position(|window| window == tag).unwrap();
        let c_records = run_oracle(
            "photo_format_records",
            if order == rpodlib::ByteOrder::Big {
                b"1"
            } else {
                b"0"
            },
        );
        assert_eq!(&bytes[start..start + c_records.len()], c_records);
        assert!(!root.join("Photos/Thumbs").exists());
        // Metadata-only rewrites retain unknown records and still clean orphans.
        db.file_formats.push((99, 123));
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir(&thumbs).unwrap();
        std::fs::write(thumbs.join("F10_1.ithmb"), b"orphan").unwrap();
        db.write_to_mountpoint().unwrap();
        let rewritten = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(rewritten.file_formats, vec![(11, 12), (10, 4), (99, 123)]);
        assert!(!thumbs.join("F10_1.ithmb").exists());
        // Metadata-only updates preserve a conflicting recorded size, while
        // pending generation rejects the ambiguity before writing files.
        db.file_formats.push((11, 999));
        db.write_to_mountpoint().unwrap();
        assert_eq!(
            rpodlib::PhotoDb::parse_from_mountpoint(&root)
                .unwrap()
                .file_formats,
            vec![(11, 12), (10, 4), (99, 123), (11, 999)]
        );
        let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data(b"pending"), -1)
            .unwrap();
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            before
        );
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_metadata_only_preserves_duplicate_device_format_records() {
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-duplicate-formats-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>3</integer><key>RenderHeight</key><integer>2</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.write_to_mountpoint().unwrap();
        let verify = |db: &rpodlib::PhotoDb| {
            assert_eq!(db.file_formats, vec![(10, 12), (10, 4), (10, 4)]);
            let bytes = std::fs::read(root.join("Photos/Photo Database")).unwrap();
            let tag = if order == rpodlib::ByteOrder::Big {
                b"flhm"
            } else {
                b"mhlf"
            };
            let start = bytes.windows(4).position(|window| window == tag).unwrap();
            let c = run_oracle(
                "photo_duplicate_format_records",
                if order == rpodlib::ByteOrder::Big {
                    b"1"
                } else {
                    b"0"
                },
            );
            assert_eq!(&bytes[start..start + c.len()], c);
        };
        verify(&rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap());
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir(&thumbs).unwrap();
        std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
        std::fs::write(thumbs.join("F99_1.ithmb"), b"unrelated").unwrap();
        db.write_to_mountpoint().unwrap();
        verify(&rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap());
        assert!(!thumbs.join("F10_49.ithmb").exists());
        assert_eq!(
            std::fs::read(thumbs.join("F99_1.ithmb")).unwrap(),
            b"unrelated"
        );
        std::fs::write(thumbs.join("F10_1.ithmb"), b"do not remove").unwrap();
        let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data(b"pending"), -1)
            .unwrap();
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(thumbs.join("F10_1.ithmb")).unwrap(),
            b"do not remove"
        );
        // A pre-existing partial list must not suppress a different device
        // size for the same ID; unrelated records follow in their original order.
        let mut partial = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        partial.file_formats = vec![(10, 4), (77, 77), (10, 99)];
        partial.write_to_mountpoint().unwrap();
        let merged = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(
            merged.file_formats,
            vec![(10, 12), (10, 4), (10, 4), (77, 77), (10, 99)]
        );
        assert!(!thumbs.join("F10_1.ithmb").exists());
        let oracle = run_oracle(
            "photo_duplicate_format_records",
            if order == rpodlib::ByteOrder::Big {
                b"1"
            } else {
                b"0"
            },
        );
        let merged_bytes = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        let tag = if order == rpodlib::ByteOrder::Big {
            b"flhm"
        } else {
            b"mhlf"
        };
        let start = merged_bytes
            .windows(4)
            .position(|window| window == tag)
            .unwrap();
        // The list count includes preserved extras, so compare the three
        // device mhif records after the list header.
        assert_eq!(
            &merged_bytes[start + 0x5c..start + oracle.len()],
            &oracle[0x5c..]
        );
        let mut c_sizes: Vec<u8> = (0..3)
            .map(|i| {
                oracle[0x5c
                    + i * 0x7c
                    + if order == rpodlib::ByteOrder::Big {
                        23
                    } else {
                        20
                    }]
            })
            .collect();
        let mut rust_sizes: Vec<u8> = merged
            .file_formats
            .iter()
            .filter(|(id, size)| *id == 10 && *size != 99)
            .map(|(_, size)| *size as u8)
            .collect();
        c_sizes.sort_unstable();
        rust_sizes.sort_unstable();
        assert_eq!(rust_sizes, c_sizes);
        partial.write_to_mountpoint().unwrap();
        assert_eq!(
            rpodlib::PhotoDb::parse_from_mountpoint(&root)
                .unwrap()
                .file_formats,
            merged.file_formats
        );
        std::fs::remove_file(thumbs.join("F99_1.ithmb")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_metadata_only_writes_zero_dimension_format_like_c() {
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-zero-format-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>7</integer><key>RenderWidth</key><integer>0</integer><key>RenderHeight</key><integer>8</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.write_to_mountpoint().unwrap();
        let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(parsed.file_formats, vec![(7, 0)]);
        let bytes = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        let tag = if order == rpodlib::ByteOrder::Big {
            b"flhm"
        } else {
            b"mhlf"
        };
        let start = bytes.windows(4).position(|window| window == tag).unwrap();
        let c = run_oracle(
            "photo_zero_format_record",
            if order == rpodlib::ByteOrder::Big {
                b"1"
            } else {
                b"0"
            },
        );
        assert_eq!(&bytes[start..start + c.len()], c);
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir(&thumbs).unwrap();
        std::fs::write(thumbs.join("F7_49.ithmb"), b"orphan").unwrap();
        db.write_to_mountpoint().unwrap();
        assert!(!thumbs.join("F7_49.ithmb").exists());
        assert_eq!(
            rpodlib::PhotoDb::parse_from_mountpoint(&root)
                .unwrap()
                .file_formats,
            vec![(7, 0)]
        );
        std::fs::write(thumbs.join("F7_1.ithmb"), b"unchanged").unwrap();
        let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data(b"pending"), -1)
            .unwrap();
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(thumbs.join("F7_1.ithmb")).unwrap(),
            b"unchanged"
        );
        std::fs::remove_file(thumbs.join("F7_1.ithmb")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_empty_mountpoint_load_creates_master_before_metadata_write() {
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-empty-master-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut empty = rpodlib::PhotoDb::new();
        empty.mountpoint = Some(root.clone());
        empty.byte_order = order;
        empty.file_formats.push((99, 123));
        empty.write_to_mountpoint().unwrap();
        std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
        std::fs::write(thumbs.join("F99_1.ithmb"), b"keep").unwrap();
        let mut loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert!(loaded.photos.is_empty());
        assert_eq!(
            loaded.photo_albums.len().to_string().as_bytes(),
            run_oracle("photo_empty_parse_master", b"0 0")
        );
        assert_eq!(
            (
                loaded.photo_albums[0].name.as_str(),
                loaded.photo_albums[0].album_type
            ),
            ("Photo Library", 1)
        );
        assert!(loaded.file_formats.contains(&(99, 123)));
        loaded.write_to_mountpoint().unwrap();
        let rewritten = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(rewritten.photo_albums.len(), 1);
        assert_eq!(
            (
                rewritten.photo_albums[0].album_id,
                rewritten.photo_albums[0].prev_album_id
            ),
            (100, 100)
        );
        assert_eq!(rewritten.file_formats, vec![(10, 4), (99, 123)]);
        assert!(!thumbs.join("F10_49.ithmb").exists());
        assert_eq!(std::fs::read(thumbs.join("F99_1.ithmb")).unwrap(), b"keep");
        // A database with a photo but no album must not take the empty fallback.
        let mut no_album = rpodlib::PhotoDb::new();
        no_album.mountpoint = Some(root.clone());
        no_album.byte_order = order;
        no_album.file_formats = rewritten.file_formats;
        no_album.photos.push(std::sync::Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        }));
        no_album.write_to_mountpoint().unwrap();
        let one_photo = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(one_photo.photos.len(), 1);
        assert_eq!(
            one_photo.photo_albums.len().to_string().as_bytes(),
            run_oracle("photo_empty_parse_master", b"1 0")
        );
        std::fs::remove_file(thumbs.join("F99_1.ithmb")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    assert_eq!(run_oracle("photo_empty_parse_master", b"1 0"), b"0");
    assert_eq!(run_oracle("photo_empty_parse_master", b"0 1"), b"1");
}

#[test]
fn photo_missing_database_initializes_and_writes_on_device() {
    for (suffix, order, magic) in [
        ("le", rpodlib::ByteOrder::Little, b"mhbd"),
        ("be", rpodlib::ByteOrder::Big, b"dbhm"),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-missing-db-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let itunes = root.join("iPod_Control/iTunes");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&itunes).unwrap();
        std::fs::write(itunes.join("iTunesDB"), magic).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        assert_eq!(run_oracle("photo_missing_database", b"0"), b"0");
        assert!(rpodlib::PhotoDb::parse_from_mountpoint(&root).is_err());
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
        let db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(db.byte_order, order);
        assert!(db.photos.is_empty());
        assert_eq!(
            db.photo_albums.len().to_string().as_bytes(),
            run_oracle("photo_missing_database", b"1")
        );
        assert_eq!(db.photo_albums[0].name, "Photo Library");
        assert!(!root.join("Photos/Photo Database").exists());
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: the C string remains live and the returned handle is unique.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(rpodlib::ffi::rpodlib_photodb_album_count(handle), 1);
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                1
            );
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.file_formats, vec![(10, 4)]);
        assert!(!thumbs.join("F10_49.ithmb").exists());
        // A corrupt existing database must not be silently initialized over.
        let path = root.join("Photos/Photo Database");
        std::fs::write(&path, b"corrupt").unwrap();
        assert!(rpodlib::PhotoDb::parse_from_mountpoint(&root).is_err());
        // SAFETY: the C string stays live and the created handle is freed.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_create(mount.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                0
            );
            let message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!message.is_null());
            assert!(!std::ffi::CStr::from_ptr(message).to_bytes().is_empty());
            rpodlib::ffi::rpodlib_string_free(message);
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"corrupt");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_file(itunes.join("iTunesDB")).unwrap();
        std::fs::remove_dir(itunes).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_nonmaster_duplicate_removal_matches_c_after_device_writes() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-album-remove-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
        std::fs::write(thumbs.join("F99_1.ithmb"), b"keep").unwrap();
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.byte_order = order;
        let make_photo = || {
            Arc::new(rpodlib::Artwork {
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            })
        };
        let first = make_photo();
        let second = make_photo();
        db.photos.extend([Arc::clone(&first), Arc::clone(&second)]);
        db.photo_albums[0]
            .members
            .extend([Arc::clone(&first), Arc::clone(&second)]);
        let index = db.create_album("Duplicates", -1);
        for photo in [&first, &first, &second, &first] {
            db.album_add_photo(index, Arc::clone(photo), -1);
        }
        db.remove_photo(Some(index), &first);
        db.write_to_mountpoint().unwrap();
        assert!(!thumbs.join("F10_49.ithmb").exists());
        assert_eq!(std::fs::read(thumbs.join("F99_1.ithmb")).unwrap(), b"keep");
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photos.len(), 2);
        let ids = |db: &rpodlib::PhotoDb| {
            db.photo_albums[1]
                .members
                .iter()
                .map(|photo| photo.id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(
            ids(&loaded).as_bytes(),
            run_oracle("photo_album_remove_once", b"1")
        );
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: the C string stays live and the parsed handle is unique.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(rpodlib::ffi::rpodlib_photodb_remove_photo(handle, 1, 0), 1);
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let rewritten = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(
            ids(&rewritten).as_bytes(),
            run_oracle("photo_album_remove_once", b"2")
        );
        assert_eq!(rewritten.photo_albums[0].members.len(), 2);
        std::fs::remove_file(thumbs.join("F99_1.ithmb")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_detached_album_survives_writes_and_photo_renumbering() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-detached-album-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.byte_order = order;
        for artwork_size in [111, 222, 333] {
            let photo = Arc::new(rpodlib::Artwork {
                artwork_size,
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let album = db.create_album("Detached", -1);
        for index in [1, 2, 1] {
            db.album_add_photo(album, Arc::clone(&db.photos[index]), -1);
        }
        db.write_to_mountpoint().unwrap();
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: the string stays live; handles are used uniquely and freed.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let detached = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            assert!(!detached.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            let reattached = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
            let members = reattached.photo_albums[1]
                .members
                .iter()
                .map(|photo| photo.artwork_size.to_string())
                .collect::<Vec<_>>()
                .join(",");
            assert_eq!(members.as_bytes(), run_oracle("photo_detached_album", &[]));
            assert_eq!(
                reattached
                    .photos
                    .iter()
                    .map(|photo| photo.id)
                    .collect::<Vec<_>>(),
                vec![64, 65]
            );
            assert!(Arc::ptr_eq(
                &reattached.photo_albums[1].members[0],
                &reattached.photos[0]
            ));
            assert!(Arc::ptr_eq(
                &reattached.photo_albums[1].members[2],
                &reattached.photos[0]
            ));
            // Removing a photo while detached must not bind it to a different
            // photo that later receives the same on-disk ID.
            let detached = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            assert!(!detached.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
            std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                usize::MAX
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_album_count(handle), 1);
            assert_eq!(
                std::fs::read(root.join("Photos/Photo Database")).unwrap(),
                before
            );
            assert_eq!(
                std::fs::read(thumbs.join("F10_49.ithmb")).unwrap(),
                b"orphan"
            );
            // Failure retains ownership; remove both stale entries and retry.
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_count(detached),
                3
            );
            let live: Vec<_> = (0..4)
                .map(|i| {
                    rpodlib::ffi::rpodlib_photodb_owned_album_member_is_live(handle, detached, i)
                })
                .collect();
            assert_eq!(live, vec![0, 1, 0, 0]);
            let foreign = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!foreign.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_is_live(foreign, detached, 1),
                0
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_prune_stale(foreign, detached),
                usize::MAX
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_count(detached),
                3
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(foreign, detached, -1),
                usize::MAX
            );
            rpodlib::ffi::rpodlib_photodb_free(foreign);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_remove_member(detached, 9),
                0
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_remove_member(detached, 2),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_prune_stale(handle, detached),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_prune_stale(handle, detached),
                0
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_count(detached),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert!(!thumbs.join("F10_49.ithmb").exists());
            let recovered = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
            let values = recovered.photo_albums[1]
                .members
                .iter()
                .map(|photo| photo.artwork_size.to_string())
                .collect::<Vec<_>>()
                .join(",");
            assert_eq!(
                values.as_bytes(),
                run_oracle("photo_detached_album_recovery", &[])
            );
            assert!(Arc::ptr_eq(
                &recovered.photo_albums[1].members[0],
                &recovered.photos[0]
            ));
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn two_detached_albums_survive_interleaved_device_writes() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-two-detached-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.byte_order = order;
        for artwork_size in [111, 222, 333] {
            let photo = Arc::new(rpodlib::Artwork {
                artwork_size,
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let first = db.create_album("First", -1);
        for i in [1, 2] {
            db.album_add_photo(first, Arc::clone(&db.photos[i]), -1);
        }
        let second = db.create_album("Second", -1);
        for i in [2, 1, 2] {
            db.album_add_photo(second, Arc::clone(&db.photos[i]), -1);
        }
        db.write_to_mountpoint().unwrap();
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: the C string stays live and owned handles are consumed once.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let first = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            let second = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            assert!(!first.is_null() && !second.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, first, -1),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert_eq!(rpodlib::ffi::rpodlib_photodb_remove_album(handle, 1, 0), 1);
            std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert!(!thumbs.join("F10_49.ithmb").exists());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, second, -1),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photo_albums[1].name, "Second");
        let members = loaded.photo_albums[1]
            .members
            .iter()
            .map(|photo| photo.artwork_size.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            members.as_bytes(),
            run_oracle("photo_two_detached_albums", &[])
        );
        assert!(Arc::ptr_eq(
            &loaded.photo_albums[1].members[0],
            &loaded.photos[1]
        ));
        assert!(Arc::ptr_eq(
            &loaded.photo_albums[1].members[2],
            &loaded.photos[1]
        ));
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn ffi_detached_album_survives_committed_cleanup_failure() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-ffi-detached-cleanup-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.byte_order = order;
        for artwork_size in [111, 222, 333] {
            let photo = Arc::new(rpodlib::Artwork {
                artwork_size,
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let index = db.create_album("Detached", -1);
        for i in [1, 2, 1] {
            db.album_add_photo(index, Arc::clone(&db.photos[i]), -1);
        }
        db.write_to_mountpoint().unwrap();
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let orphan = thumbs.join("F10_49.ithmb");
        // SAFETY: the C string stays live and both owned handles are consumed.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let detached = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            assert!(!detached.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            std::fs::write(&orphan, b"orphan").unwrap();
            let removable = thumbs.join("F10_47.ithmb");
            std::fs::write(&removable, b"orphan").unwrap();
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&orphan)
                .unwrap();
            assert!(rpodlib::ffi::rpodlib_photodb_last_write_error(handle).is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                2
            );
            let first_message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!first_message.is_null());
            assert!(std::ffi::CStr::from_ptr(first_message)
                .to_string_lossy()
                .contains("F10_49.ithmb"));
            let committed = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
            assert_eq!(committed.photos.len(), 2);
            assert_eq!(committed.photo_albums.len(), 1);
            assert!(orphan.exists());
            assert!(!removable.exists());
            drop(locked);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                1
            );
            // Legacy API must still return 0 for a post-commit cleanup failure.
            let second_orphan = thumbs.join("F10_48.ithmb");
            std::fs::write(&second_orphan, b"orphan").unwrap();
            let locked_again = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&second_orphan)
                .unwrap();
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 0);
            let message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!message.is_null());
            assert!(std::ffi::CStr::from_ptr(message)
                .to_string_lossy()
                .contains("F10_48.ithmb"));
            rpodlib::ffi::rpodlib_string_free(message);
            assert!(second_orphan.exists());
            drop(locked_again);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                1
            );
            assert!(rpodlib::ffi::rpodlib_photodb_last_write_error(handle).is_null());
            assert!(std::ffi::CStr::from_ptr(first_message)
                .to_string_lossy()
                .contains("F10_49.ithmb"));
            rpodlib::ffi::rpodlib_string_free(first_message);
            assert!(!second_orphan.exists());
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        let members = loaded.photo_albums[1]
            .members
            .iter()
            .map(|photo| photo.artwork_size.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(members.as_bytes(), run_oracle("photo_detached_album", &[]));
        assert!(!orphan.exists());
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn ffi_prunes_detached_album_after_multiple_cleanup_failures() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-ffi-prune-cleanup-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.byte_order = order;
        for artwork_size in [111, 222, 333] {
            let photo = Arc::new(rpodlib::Artwork {
                artwork_size,
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let index = db.create_album("Detached", -1);
        for i in [1, 2, 1] {
            db.album_add_photo(index, Arc::clone(&db.photos[i]), -1);
        }
        db.write_to_mountpoint().unwrap();
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let orphan = thumbs.join("F10_49.ithmb");
        // SAFETY: the C string stays live and both owned handles are consumed.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let detached = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            assert!(!detached.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            // Delete a photo represented twice in the detached album.
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            // A pre-commit failure must leave the detached album recoverable.
            let database = root.join("Photos/Photo Database");
            let original_database = std::fs::read(&database).unwrap();
            std::fs::write(&database, b"corrupt").unwrap();
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                0
            );
            let failed_message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!failed_message.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_count(detached),
                3
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_is_live(handle, detached, 1),
                1
            );
            std::fs::write(&database, &original_database).unwrap();
            rpodlib::ffi::rpodlib_string_free(failed_message);
            std::fs::write(&orphan, b"orphan").unwrap();
            let another_orphan = thumbs.join("F10_46.ithmb");
            std::fs::write(&another_orphan, b"orphan").unwrap();
            let another_lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&another_orphan)
                .unwrap();
            let removable = thumbs.join("F10_47.ithmb");
            std::fs::write(&removable, b"orphan").unwrap();
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&orphan)
                .unwrap();
            let previous_error = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!previous_error.is_null());
            rpodlib::ffi::rpodlib_string_free(previous_error);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                2
            );
            let first_message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!first_message.is_null());
            assert!(std::ffi::CStr::from_ptr(first_message)
                .to_string_lossy()
                .contains("F10_49.ithmb"));
            assert!(std::ffi::CStr::from_ptr(first_message)
                .to_string_lossy()
                .contains("F10_46.ithmb"));
            let committed = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
            assert_eq!(committed.photos.len(), 1);
            assert_eq!(committed.photo_albums.len(), 1);
            assert!(orphan.exists());
            assert!(!removable.exists());
            drop(locked);
            drop(another_lock);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                usize::MAX
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_prune_stale(handle, detached),
                2
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_prune_stale(handle, detached),
                0
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                1
            );
            // Legacy API must still return 0 for a post-commit cleanup failure.
            let second_orphan = thumbs.join("F10_48.ithmb");
            std::fs::write(&second_orphan, b"orphan").unwrap();
            let locked_again = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(&second_orphan)
                .unwrap();
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 0);
            let message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!message.is_null());
            assert!(std::ffi::CStr::from_ptr(message)
                .to_string_lossy()
                .contains("F10_48.ithmb"));
            rpodlib::ffi::rpodlib_string_free(message);
            assert!(second_orphan.exists());
            drop(locked_again);
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                1
            );
            assert!(rpodlib::ffi::rpodlib_photodb_last_write_error(handle).is_null());
            assert!(std::ffi::CStr::from_ptr(first_message)
                .to_string_lossy()
                .contains("F10_49.ithmb"));
            rpodlib::ffi::rpodlib_string_free(first_message);
            assert!(!second_orphan.exists());
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        let members = loaded.photo_albums[1]
            .members
            .iter()
            .map(|photo| photo.artwork_size.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            members.as_bytes(),
            run_oracle("photo_detached_album_recovery", &[])
        );
        assert!(!orphan.exists());
        assert!(!thumbs.join("F10_46.ithmb").exists());
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn rust_detached_albums_follow_device_writes_and_renumbering() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-rust-detached-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        db.byte_order = order;
        for artwork_size in [111, 222, 333] {
            let photo = Arc::new(rpodlib::Artwork {
                artwork_size,
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let index = db.create_album("Detached", -1);
        for i in [1, 2, 1] {
            db.album_add_photo(index, Arc::clone(&db.photos[i]), -1);
        }
        db.write_to_mountpoint().unwrap();
        let detached = db.photo_albums.remove(1);
        let mut other = rpodlib::PhotoAlbum::new("Other detached");
        other.members.push(Arc::clone(&db.photos[2]));
        let mut detached = [detached, other];
        let removed = Arc::clone(&db.photos[0]);
        db.remove_photo(None, &removed);
        db.write_to_mountpoint_with_detached_albums(&mut detached)
            .unwrap();
        db.write_to_mountpoint_with_detached_albums(&mut detached)
            .unwrap();
        assert!(Arc::ptr_eq(&detached[0].members[0], &db.photos[0]));
        assert!(Arc::ptr_eq(&detached[0].members[2], &db.photos[0]));
        assert!(Arc::ptr_eq(&detached[1].members[0], &db.photos[1]));
        let [detached, _other] = detached;
        db.add_album(detached, -1);
        db.write_to_mountpoint().unwrap();
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        let values = loaded.photo_albums[1]
            .members
            .iter()
            .map(|photo| photo.artwork_size.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(values.as_bytes(), run_oracle("photo_detached_album", &[]));
        assert_eq!(loaded.byte_order, order);
        assert_eq!(
            loaded
                .photos
                .iter()
                .map(|photo| photo.id)
                .collect::<Vec<_>>(),
            vec![64, 65]
        );
        // A removed detached member must not follow the newly reused ID.
        let mut detached = db.photo_albums.remove(1);
        let removed = Arc::clone(&db.photos[0]);
        db.remove_photo(None, &removed);
        db.write_to_mountpoint_with_detached_albums(std::slice::from_mut(&mut detached))
            .unwrap();
        let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        std::fs::write(thumbs.join("F10_49.ithmb"), b"orphan").unwrap();
        db.add_album(detached, -1);
        assert!(db.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(thumbs.join("F10_49.ithmb")).unwrap(),
            b"orphan"
        );
        let detached = db.photo_albums.remove(1);
        let mut detached = db.try_add_album(detached, -1).unwrap_err();
        assert_eq!(db.photo_albums.len(), 1);
        assert_eq!(detached.members.len(), 3);
        assert_eq!(db.prune_detached_album(&mut detached), 2);
        assert_eq!(db.prune_detached_album(&mut detached), 0);
        assert_eq!(detached.members.len(), 1);
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        assert_eq!(db.try_add_album(detached, -1).unwrap(), 1);
        assert!(matches!(
            db.write_to_mountpoint_with_status().unwrap(),
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(!thumbs.join("F10_49.ithmb").exists());
        let recovered = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        let values = recovered.photo_albums[1]
            .members
            .iter()
            .map(|photo| photo.artwork_size.to_string())
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(
            values.as_bytes(),
            run_oracle("photo_detached_album_recovery", &[])
        );
        assert!(Arc::ptr_eq(
            &recovered.photo_albums[1].members[0],
            &recovered.photos[0]
        ));
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_recovery_note_endings_match_c_model() {
    use rpodlib::{
        PhotoDbRecoveryNoteEnding as Ending, PHOTO_DB_RECOVERY_NOTE_END_MARKER as END,
        PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER as TRUNCATED,
    };
    let mut marked = b"binary\0note".to_vec();
    marked.extend_from_slice(END);
    let mut truncated = b"partial\0note".to_vec();
    truncated.extend_from_slice(TRUNCATED);
    truncated.extend_from_slice(END);
    let mut trailing = truncated.clone();
    trailing.push(0);
    let mut cases = vec![
        Vec::new(),
        b"legacy\0note".to_vec(),
        END.to_vec(),
        TRUNCATED.to_vec(),
        marked,
        truncated.clone(),
        trailing,
    ];
    for cut in [1, END.len() / 2, END.len() - 1] {
        cases.push(END[..cut].to_vec());
    }
    for index in [0, TRUNCATED.len() / 2, TRUNCATED.len() - 1] {
        let mut altered = truncated.clone();
        let offset = altered.len() - END.len() - TRUNCATED.len() + index;
        altered[offset] ^= 1;
        cases.push(altered);
    }
    for input in cases {
        let actual = match Ending::classify(&input) {
            Ending::NoEndMarker => b"1".as_slice(),
            Ending::EndMarker => b"2".as_slice(),
            Ending::Truncated => b"3".as_slice(),
            _ => panic!("unknown recovery note ending"),
        };
        assert_eq!(actual, run_oracle("photo_recovery_note_ending", &input));
    }
}

#[test]
fn recovery_note_names_and_detached_retry_match_c_model() {
    assert_eq!(
        run_oracle(
            "photo_recovery_note_names",
            b"2\nRECOVERY.TXT\nrecovery.txt\n"
        ),
        b"2"
    );
    use std::io::Write;
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-note-name-model-{}-{suffix}",
            std::process::id()
        ));
        let photos = root.join("Photos");
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(Arc::clone(&photo));
        let mut detached = rpodlib::PhotoAlbum::new("detached");
        detached.members.extend([Arc::clone(&photo), photo]);
        let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
        queue.set(Some(&rpodlib::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        for names in [
            vec!["other.txt"],
            vec!["other.txt", "ReCoVeRy.TxT"],
            vec!["RECOVERY.TXT", "recovery.txt"],
        ] {
            let stage = photos.join(".rpodlib-photo-name-model");
            std::fs::create_dir(&stage).unwrap();
            let mut created = Vec::new();
            let mut unsupported_collision = false;
            for name in &names {
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(stage.join(name))
                {
                    Ok(mut file) => {
                        file.write_all(b"note bytes").unwrap();
                        created.push(stage.join(name));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        unsupported_collision = true;
                        break;
                    }
                    Err(error) => panic!("cannot create note fixture: {error}"),
                }
            }
            if !unsupported_collision {
                let mut input = format!("{}\n", names.len());
                for name in &names {
                    input.push_str(name);
                    input.push('\n');
                }
                let expected = run_oracle("photo_recovery_note_names", input.as_bytes());
                let entries = db.pending_recovery_entries().unwrap();
                assert_eq!(entries.len(), 1);
                let observed = match entries[0].read_note() {
                    Ok(None) => b"0".as_slice(),
                    Ok(Some(note)) => {
                        assert_eq!(note, b"note bytes");
                        b"1".as_slice()
                    }
                    Err(error) => {
                        assert!(error.to_string().contains("ambiguous recovery.txt names"));
                        b"2".as_slice()
                    }
                };
                assert_eq!(observed, expected);
                assert!(queue
                    .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                    .is_err());
                assert!(queue.is_pending());
                assert!(detached
                    .members
                    .iter()
                    .all(|member| Arc::ptr_eq(member, &db.photos[0])));
                assert!(!photos.join("Photo Database").exists());
            }
            for path in created {
                std::fs::remove_file(path).unwrap();
            }
            std::fs::remove_dir(stage).unwrap();
        }
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        assert!(detached
            .members
            .iter()
            .all(|member| Arc::ptr_eq(member, &db.photos[0])));
        assert_eq!(db.try_add_album(detached, -1).unwrap(), 1);
        db.write_to_mountpoint().unwrap();
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photo_albums[1].members.len(), 2);
        assert!(loaded.photo_albums[1]
            .members
            .iter()
            .all(|member| Arc::ptr_eq(member, &loaded.photos[0])));
        std::fs::remove_file(photos.join("Photo Database")).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn compiled_c_caller_exercises_photodb_write_status_and_errors() {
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
    let root = std::env::temp_dir().join(format!("rpod-photo-c-abi-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let executable = root.join(if cfg!(windows) {
        "photo_ffi_smoke.exe"
    } else {
        "photo_ffi_smoke"
    });
    let mut command = compiler.to_command();
    command.arg(manifest.join("tests/c_reference/photo_ffi_smoke.c"));
    if compiler.is_like_msvc() {
        command
            .arg("/nologo")
            .arg(format!("/I{}", manifest.join("include").display()))
            .arg(format!("/Fe{}", executable.display()));
    } else {
        command
            .arg("-I")
            .arg(manifest.join("include"))
            .arg("-o")
            .arg(&executable);
        if cfg!(target_os = "linux") {
            command.arg("-ldl");
        }
    }
    let compiled = command.current_dir(&root).output().unwrap();
    assert!(
        compiled.status.success(),
        "C caller compilation failed: {}{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );
    let libname = if cfg!(windows) {
        "rpodlib.dll"
    } else if cfg!(target_os = "macos") {
        "librpodlib.dylib"
    } else {
        "librpodlib.so"
    };
    let library = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .join(libname);
    assert!(
        library.is_file(),
        "Cargo did not build {}",
        library.display()
    );
    assert_eq!(run_oracle("photo_missing_database", b"1"), b"1");
    for (suffix, order) in [("le", "0"), ("be", "1")] {
        let mount = root.join(suffix);
        let device = mount.join("iPod_Control/Device");
        let thumbs = mount.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let result = Command::new(&executable)
            .arg(&library)
            .arg(&mount)
            .arg(order)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "C caller failed: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().replace('\r', ""),
            "initialized=1;complete=1;invalid=0\n"
        );
        let recovered = rpodlib::PhotoDb::parse_from_mountpoint(&mount).unwrap();
        assert_eq!(
            recovered.byte_order,
            if order == "0" {
                rpodlib::ByteOrder::Little
            } else {
                rpodlib::ByteOrder::Big
            }
        );
        assert_eq!(recovered.photo_albums.len(), 1);
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(mount.join("Photos/pHoTo dAtAbAsE")).unwrap();
        std::fs::remove_dir(mount.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
        std::fs::remove_dir(mount).unwrap();
    }
    for (suffix, order) in [
        ("seeded-le", rpodlib::ByteOrder::Little),
        ("seeded-be", rpodlib::ByteOrder::Big),
    ] {
        use std::sync::Arc;
        let mount = root.join(suffix);
        let device = mount.join("iPod_Control/Device");
        let thumbs = mount.join("Photos/Thumbs");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(mount.clone()));
        db.byte_order = order;
        for artwork_size in [111, 222, 333] {
            let photo = Arc::new(rpodlib::Artwork {
                artwork_size,
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: Vec::new(),
                    rotation: 0,
                }),
                ..Default::default()
            });
            db.photos.push(Arc::clone(&photo));
            db.photo_albums[0].members.push(photo);
        }
        let album = db.create_album("Detached", -1);
        for index in [1, 2, 1] {
            db.album_add_photo(album, Arc::clone(&db.photos[index]), -1);
        }
        db.write_to_mountpoint().unwrap();
        let result = Command::new(&executable)
            .arg(&library)
            .arg(&mount)
            .arg("0")
            .arg("seeded")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "seeded C caller failed: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().replace('\r', ""),
            "seeded=1\n"
        );
        let recovered = rpodlib::PhotoDb::parse_from_mountpoint(&mount).unwrap();
        assert_eq!(recovered.byte_order, order);
        assert_eq!(recovered.photos.len(), 1);
        assert_eq!(recovered.photo_albums.len(), 2);
        assert!(Arc::ptr_eq(
            &recovered.photo_albums[1].members[0],
            &recovered.photos[0]
        ));
        assert_eq!(
            recovered.photos[0].artwork_size.to_string().as_bytes(),
            run_oracle("photo_detached_album_recovery", &[])
        );
        assert_eq!(std::fs::read_dir(&thumbs).unwrap().count(), 0);
        let info = rpodlib::FlatSysInfo::read(&mount).unwrap();
        assert_eq!(info.get("TestKey"), Some("after"));
        assert_eq!(info.get("ModelNumStr"), Some("MA146"));
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(mount.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(mount.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
        std::fs::remove_dir(mount).unwrap();
    }
    for (suffix, order, arg) in [
        ("missing-le", rpodlib::ByteOrder::Little, "0"),
        ("missing-be", rpodlib::ByteOrder::Big, "1"),
    ] {
        let mount = root.join(suffix);
        let device = mount.join("iPod_Control/Device");
        let stage = mount.join("Photos/.rpodlib-photo-retained");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir_all(mount.join("Photos/Thumbs")).unwrap();
        let mut original = rpodlib::PhotoDb::create(None::<&str>);
        original.byte_order = order;
        std::fs::write(
            stage.join("previous"),
            rpodlib::artworkdb::serialize_photo_db(&original).unwrap(),
        )
        .unwrap();
        std::fs::write(stage.join("recovery.txt"), b"inspect retained backup").unwrap();
        let result = Command::new(&executable)
            .arg(&library)
            .arg(&mount)
            .arg(arg)
            .arg("missing-stage")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "recovery C caller failed: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().replace('\r', ""),
            "missing-stage=1\n"
        );
        let recovered = rpodlib::PhotoDb::parse_from_mountpoint(&mount).unwrap();
        assert_eq!(recovered.byte_order, order);
        assert_eq!(
            recovered.photo_albums.len().to_string().as_bytes(),
            run_oracle("photo_empty_parse_master", b"0 0")
        );
        assert_eq!(
            rpodlib::FlatSysInfo::read(&mount)
                .unwrap()
                .get("ModelNumStr"),
            Some("MA146")
        );
        assert!(recovered.pending_recovery_entries().unwrap().is_empty());
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
        std::fs::remove_file(mount.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(mount.join("Photos/Thumbs")).unwrap();
        std::fs::remove_dir(mount.join("Photos")).unwrap();
        std::fs::remove_dir(mount).unwrap();
    }
    for (suffix, order, arg) in [
        ("relocated-le", rpodlib::ByteOrder::Little, "0"),
        ("relocated-be", rpodlib::ByteOrder::Big, "1"),
    ] {
        let mount = root.join(suffix);
        let photos = mount.join("Photos");
        let device = mount.join("iPod_Control/Device");
        std::fs::create_dir_all(&photos).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        let mut seed = rpodlib::PhotoDb::create(None::<&str>);
        seed.byte_order = order;
        let photo = std::sync::Arc::new(rpodlib::Artwork {
            id: 64,
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        seed.photos.push(std::sync::Arc::clone(&photo));
        seed.photo_albums[0]
            .members
            .push(std::sync::Arc::clone(&photo));
        seed.photo_albums[0].album_id = 101;
        let mut detached = rpodlib::PhotoAlbum::new("Detached");
        detached.album_id = 102;
        detached
            .members
            .extend([std::sync::Arc::clone(&photo), photo]);
        seed.photo_albums.push(detached);
        std::fs::write(
            mount.join("seed.bin"),
            rpodlib::artworkdb::serialize_photo_db(&seed).unwrap(),
        )
        .unwrap();
        let result = Command::new(&executable)
            .arg(&library)
            .arg(&mount)
            .arg(arg)
            .arg("relocated")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "relocated C caller failed: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().replace('\r', ""),
            "relocated=1\n"
        );
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&mount).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photo_albums.len(), 2);
        assert_eq!(loaded.photo_albums[1].name, "Detached");
        assert_eq!(loaded.photos.len(), 1);
        assert_eq!(loaded.photo_albums[1].members.len(), 2);
        assert!(loaded.photo_albums[1]
            .members
            .iter()
            .all(|member| std::sync::Arc::ptr_eq(member, &loaded.photos[0])));
        assert!(loaded.pending_recovery_entries().unwrap().is_empty());
        assert_eq!(
            rpodlib::FlatSysInfo::read(&mount).unwrap().get("TestKey"),
            Some("relocated")
        );
        std::fs::remove_file(photos.join("Photo Database")).unwrap();
        std::fs::remove_dir(photos).unwrap();
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
        std::fs::remove_file(mount.join("seed.bin")).unwrap();
        std::fs::remove_dir(mount).unwrap();
    }
    std::fs::remove_file(executable).unwrap();
    let object = root.join("photo_ffi_smoke.obj");
    if object.exists() {
        std::fs::remove_file(object).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn photo_device_orphan_scan_matches_c() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-orphans-{}-{suffix}",
            std::process::id()
        ));
        let thumbs = root.join("Photos/Thumbs");
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let names = [
            "F10_0.ithmb",
            "F10_1.ithmb",
            "F10_49.ithmb",
            "F10_50.ithmb",
            "F11_1.ithmb",
            "F10_01.ithmb",
            "notes.txt",
        ];
        for name in names {
            std::fs::write(thumbs.join(name), b"DATA").unwrap();
        }
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    size: 4,
                    width: 2,
                    height: 1,
                    ..Default::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        });
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.file_formats.push((10, 4));
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(photo);
        let mut invalid = db.clone();
        invalid.photo_albums[0]
            .members
            .push(Arc::new(rpodlib::Artwork::default()));
        assert!(invalid.write_to_mountpoint().is_err());
        assert!(names.iter().all(|name| thumbs.join(name).exists()));
        db.write_to_mountpoint().unwrap();
        let observed: Vec<_> = names
            .iter()
            .map(|name| {
                if thumbs.join(name).exists() {
                    b'0'
                } else {
                    b'1'
                }
            })
            .collect();
        assert_eq!(observed, run_oracle("photo_orphan_scan", &[]));
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photos.len(), 1);
        let last = Arc::clone(&db.photos[0]);
        db.remove_photo(None, &last);
        db.write_to_mountpoint().unwrap();
        assert!(!thumbs.join("F10_1.ithmb").exists());
        assert!(rpodlib::PhotoDb::parse_from_mountpoint(&root)
            .unwrap()
            .photos
            .is_empty());
        std::fs::write(thumbs.join("F10_0.ithmb"), b"new orphan").unwrap();
        std::fs::write(device.join("SysInfoExtended"), b"invalid").unwrap();
        db.write_to_mountpoint().unwrap();
        assert!(thumbs.join("F10_0.ithmb").exists());
        for name in names {
            let path = thumbs.join(name);
            if path.exists() {
                std::fs::remove_file(path).unwrap();
            }
        }
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_empty_thumbnail_record_matches_c_on_mountpoint() {
    use std::sync::Arc;
    for (suffix, order, tag, big) in [
        ("le", rpodlib::ByteOrder::Little, b"mhii", b"0".as_slice()),
        ("be", rpodlib::ByteOrder::Big, b"iihm", b"1".as_slice()),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-empty-item-{}-{suffix}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(photo);
        db.write_to_mountpoint().unwrap();
        let bytes = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        let pos = bytes.windows(4).position(|window| window == tag).unwrap();
        assert_eq!(&bytes[pos..pos + 0x98], run_oracle("photo_empty_mhii", big));
        let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(
            parsed.photos[0]
                .thumbnail
                .as_ref()
                .unwrap()
                .ipod_items()
                .len(),
            0
        );
        assert!(Arc::ptr_eq(
            &parsed.photos[0],
            &parsed.photo_albums[0].members[0]
        ));
        assert!(!root.join("Photos/Thumbs").exists());
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_removals_retire_unreferenced_files_on_device() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-retire-{}-{suffix}", std::process::id()));
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let files = [
            thumbs.join("F10_1.ithmb"),
            thumbs.join("F11_1.ithmb"),
            thumbs.join("F99_1.ithmb"),
        ];
        for path in &files {
            std::fs::write(path, b"DATA").unwrap();
        }
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.file_formats.extend([(10, 4), (11, 4)]);
        for id in [10, 10, 11] {
            let photo = Arc::new(rpodlib::Artwork {
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: vec![rpodlib::IpodThumbItem {
                        filename: format!(":Thumbs:F{id}_1.ithmb"),
                        format_id: id,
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
        db.write_to_mountpoint().unwrap();
        let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        let mut invalid = db.clone();
        for _ in 0..2 {
            let photo = Arc::clone(&invalid.photos[0]);
            invalid.remove_photo(None, &photo);
        }
        invalid.photo_albums[0]
            .members
            .push(Arc::new(rpodlib::Artwork::default()));
        assert!(invalid.write_to_mountpoint().is_err());
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            before
        );
        assert!(files.iter().all(|path| path.exists()));
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: the mount string is live and the parsed handle is freed exactly once.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            assert!(files.iter().all(|path| path.exists()));
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            let deleted: Vec<u8> = files
                .iter()
                .map(|path| if path.exists() { b'0' } else { b'1' })
                .collect();
            assert_eq!(deleted, run_oracle("photo_retired_files", b"0 1"));
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_remove_photo(handle, usize::MAX, 0),
                1
            );
            assert_eq!(rpodlib::ffi::rpodlib_photodb_write_to_mountpoint(handle), 1);
            let deleted: Vec<u8> = files
                .iter()
                .map(|path| if path.exists() { b'0' } else { b'1' })
                .collect();
            assert_eq!(deleted, run_oracle("photo_retired_files", b"0 0"));
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert!(loaded.photos.is_empty());
        std::fs::remove_file(&files[2]).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_multiple_holes_match_c_compaction() {
    use std::sync::Arc;
    let root = std::env::temp_dir().join(format!("rpod-photo-holes-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    let old = thumbs.join("F10_1.ithmb");
    std::fs::write(&old, b"AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHH").unwrap();
    let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
    db.file_formats.push((10, 4));
    for offset in [4, 12, 24, 28, 28] {
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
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
    db.write_to_mountpoint().unwrap();
    let name = db.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0]
        .filename
        .strip_prefix(":Thumbs:")
        .unwrap();
    let path = thumbs.join(name);
    let mut observed = std::fs::read(&path).unwrap();
    let refs: Vec<u8> = db
        .photos
        .iter()
        .map(|photo| {
            let item = &photo.thumbnail.as_ref().unwrap().ipod_items()[0];
            observed[item.offset as usize]
        })
        .collect();
    observed.extend(refs);
    assert_eq!(observed, run_oracle("photo_merge_multiple", &[]));
    assert!(!old.exists());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(thumbs).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn photo_existing_merge_matches_c_referenced_images() {
    use std::sync::Arc;
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-merge-c-{}-{suffix}",
            std::process::id()
        ));
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let path = thumbs.join("F10_1.ithmb");
        let original = b"AAAABBBBCCCCDDDD";
        std::fs::write(&path, original).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.file_formats.push((10, 4));
        for offset in [0, 4, 8, 12, 12] {
            let photo = Arc::new(rpodlib::Artwork {
                thumbnail: Some(rpodlib::Thumb::Ipod {
                    items: vec![rpodlib::IpodThumbItem {
                        filename: ":Thumbs:F10_1.ithmb".into(),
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
        db.write_to_mountpoint().unwrap();
        let removed = Arc::clone(&db.photos[1]);
        db.remove_photo(None, &removed);
        let before = std::fs::read(root.join("Photos/Photo Database")).unwrap();
        let mut invalid = db.clone();
        invalid.photo_albums[0]
            .members
            .push(Arc::new(rpodlib::Artwork::default()));
        assert!(invalid.write_to_mountpoint().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(
            std::fs::read(root.join("Photos/Photo Database")).unwrap(),
            before
        );
        db.write_to_mountpoint().unwrap();
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert!(!path.exists());
        let name = loaded.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0]
            .filename
            .strip_prefix(":Thumbs:")
            .unwrap();
        let compacted_path = thumbs.join(name);
        let file = std::fs::read(&compacted_path).unwrap();
        assert_eq!(file, run_oracle("photo_merge_file", &[]));
        let referenced: Vec<u8> = loaded
            .photos
            .iter()
            .map(|photo| {
                let item = &photo.thumbnail.as_ref().unwrap().ipod_items()[0];
                file[item.offset as usize]
            })
            .collect();
        assert_eq!(referenced, run_oracle("photo_merge_refs", &[]));
        assert_eq!(
            loaded.photos[2].thumbnail.as_ref().unwrap().ipod_items()[0].offset,
            loaded.photos[3].thumbnail.as_ref().unwrap().ipod_items()[0].offset
        );
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_file(compacted_path).unwrap();
        std::fs::remove_dir(&thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn photo_host_timezone_matches_c_fallback() {
    use std::time::{Duration, UNIX_EPOCH};
    const CHILD: &str = "RPODLIB_PHOTO_HOST_TZ_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for zone in ["UTC0", "EST5", "JST-9", "EST5EDT"] {
            let result = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "photo_host_timezone_matches_c_fallback",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("TZ", zone)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "TZ={zone}: {}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
        return;
    }
    let c = run_oracle("host_timezone", &[]);
    let offset: i64 = std::str::from_utf8(&c).unwrap().parse().unwrap();
    let root = std::env::temp_dir().join(format!("rpod-photo-host-tz-{}", std::process::id()));
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&device).unwrap();
    let thumbs = root.join("Photos/Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    std::fs::write(thumbs.join("F10_1.ithmb"), [0u8; 4]).unwrap();
    let source = root.join("source");
    let file = std::fs::File::create(&source).unwrap();
    file.set_times(
        std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
    )
    .unwrap();
    drop(file);
    for mode in 0..3 {
        if mode == 1 {
            std::fs::write(device.join("Preferences"), [0u8; 3]).unwrap();
        }
        if mode == 2 {
            let mut prefs = vec![0u8; 2924];
            prefs[0xb22..0xb24].copy_from_slice(&540i16.to_le_bytes());
            std::fs::write(device.join("Preferences"), prefs).unwrap();
        }
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.add_pending_photo(rpodlib::Thumb::new_from_file(&source), -1)
            .unwrap();
        let expected = 1_700_000_000 + 2_082_844_800 + if mode == 2 { 3600 } else { offset };
        assert_eq!(db.photos[0].creation_date, expected);
        let mut photo = db.photos[0].as_ref().clone();
        photo.thumbnail = Some(rpodlib::Thumb::Ipod {
            items: vec![rpodlib::IpodThumbItem {
                filename: ":Thumbs:F10_1.ithmb".into(),
                format_id: 10,
                size: 4,
                width: 2,
                height: 1,
                ..Default::default()
            }],
            rotation: 0,
        });
        let photo = std::sync::Arc::new(photo);
        db.photos[0] = std::sync::Arc::clone(&photo);
        db.photo_albums[0].members[0] = photo;
        db.file_formats.push((10, 4));
        db.write_to_mountpoint().unwrap();
        assert_eq!(
            rpodlib::PhotoDb::parse_from_mountpoint(&root)
                .unwrap()
                .photos[0]
                .creation_date,
            expected
        );
    }
    std::fs::remove_file(device.join("Preferences")).unwrap();
    std::fs::remove_file(source).unwrap();
    std::fs::remove_file(thumbs.join("F10_1.ithmb")).unwrap();
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_dir(thumbs).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
#[allow(unsafe_code)]
fn pending_photo_timestamp_remains_uncommitted_after_remount_failure() {
    use std::ffi::CString;
    use std::time::{Duration, UNIX_EPOCH};
    let root = std::env::temp_dir().join(format!("rpod-photo-remount-time-{}", std::process::id()));
    let origin = root.join("origin");
    let destination = root.join("destination");
    for (mount, raw) in [(&origin, 540i16), (&destination, 600i16)] {
        let device = mount.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        let mut prefs = vec![0u8; 2924];
        prefs[0xb22..0xb24].copy_from_slice(&raw.to_le_bytes());
        std::fs::write(device.join("Preferences"), prefs).unwrap();
    }
    let stage = destination.join("Photos/.rpodlib-photo-remount");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join("RECOVERY.TXT"), b"inspect").unwrap();
    let source = root.join("source");
    let file = std::fs::File::create(&source).unwrap();
    file.set_times(
        std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
    )
    .unwrap();
    drop(file);
    let origin_c = CString::new(origin.to_str().unwrap()).unwrap();
    let destination_c = CString::new(destination.to_str().unwrap()).unwrap();
    let source_c = CString::new(source.to_str().unwrap()).unwrap();
    let expected_origin: i64 = std::str::from_utf8(&run_oracle("photo_timestamp", b"5 540"))
        .unwrap()
        .parse()
        .unwrap();
    let expected_destination: i64 = std::str::from_utf8(&run_oracle("photo_timestamp", b"5 600"))
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(expected_origin, expected_destination);
    // SAFETY: handles and input strings are valid and each handle is freed once.
    unsafe {
        let db = rpodlib::ffi::rpodlib_photodb_create(origin_c.as_ptr());
        let info = rpodlib::ffi::rpodlib_flat_sysinfo_new();
        assert!(!db.is_null() && !info.is_null());
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_add_photo_from_file(db, source_c.as_ptr(), -1, 0),
            0
        );
        let before = rpodlib::ffi::rpodlib_photodb_photo_at(db, 0);
        assert_eq!(
            rpodlib::ffi::rpodlib_artwork_creation_date(before),
            expected_origin
        );
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_set_pending_sysinfo(db, info),
            1
        );
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_set_mountpoint(db, destination_c.as_ptr()),
            1
        );
        assert_eq!(rpodlib::ffi::rpodlib_photodb_has_pending_sysinfo(db), 1);
        assert_eq!(
            rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(db),
            0
        );
        assert_eq!(rpodlib::ffi::rpodlib_photodb_has_pending_sysinfo(db), 1);
        let after = rpodlib::ffi::rpodlib_photodb_photo_at(db, 0);
        assert_eq!(
            rpodlib::ffi::rpodlib_artwork_creation_date(after),
            expected_origin
        );
        assert_ne!(
            rpodlib::ffi::rpodlib_artwork_creation_date(after),
            expected_destination
        );
        rpodlib::ffi::rpodlib_flat_sysinfo_free(info);
        rpodlib::ffi::rpodlib_photodb_free(db);
    }
    std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
    std::fs::remove_dir(stage).unwrap();
    std::fs::remove_dir(destination.join("Photos")).unwrap();
    std::fs::remove_file(source).unwrap();
    for mount in [origin, destination] {
        let device = mount.join("iPod_Control/Device");
        std::fs::remove_file(device.join("Preferences")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
        std::fs::remove_dir(mount).unwrap();
    }
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn remounted_pending_photo_timestamps_match_c_after_queued_retry() {
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};
    let expected: i64 = std::str::from_utf8(&run_oracle("photo_timestamp", b"5 600"))
        .unwrap()
        .parse()
        .unwrap();
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-remount-time-c-{}-{suffix}",
            std::process::id()
        ));
        let origin = root.join("origin");
        let destination = root.join("destination");
        for (mount, raw) in [(&origin, 540i16), (&destination, 600i16)] {
            let device = mount.join("iPod_Control/Device");
            std::fs::create_dir_all(&device).unwrap();
            let mut prefs = vec![0u8; 2924];
            prefs[0xb22..0xb24].copy_from_slice(&raw.to_le_bytes());
            std::fs::write(device.join("Preferences"), prefs).unwrap();
        }
        let source = root.join("source");
        let file = std::fs::File::create(&source).unwrap();
        file.set_times(
            std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        )
        .unwrap();
        drop(file);
        let thumbs = destination.join("Photos/Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        std::fs::write(thumbs.join("F10_1.ithmb"), b"AAAABBBB").unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(origin.clone()));
        db.byte_order = order;
        db.add_pending_photo(rpodlib::Thumb::new_from_file(&source), -1)
            .unwrap();
        db.add_pending_photo(rpodlib::Thumb::new_from_data([1u8]), -1)
            .unwrap();
        let memory_before = db.photos[1].creation_date;
        for index in 0..2 {
            let photo = Arc::make_mut(&mut db.photos[index]);
            photo.thumbnail = Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset: (index * 4) as u32,
                    size: 4,
                    width: 2,
                    height: 1,
                    ..Default::default()
                }],
                rotation: 0,
            });
            db.photo_albums[0].members[index] = Arc::clone(&db.photos[index]);
        }
        db.file_formats.push((10, 4));
        let mut independent = db.clone();
        let origin_thumbs = origin.join("Photos/Thumbs");
        std::fs::create_dir_all(&origin_thumbs).unwrap();
        std::fs::write(origin_thumbs.join("F10_1.ithmb"), b"AAAABBBB").unwrap();
        let mut detached = rpodlib::PhotoAlbum::new("detached");
        detached.members.extend([
            Arc::clone(&db.photos[0]),
            Arc::clone(&db.photos[1]),
            Arc::clone(&db.photos[0]),
        ]);
        let stage = destination.join("Photos/.rpodlib-photo-time-retry");
        std::fs::create_dir(&stage).unwrap();
        let mut note = b"truncated".to_vec();
        note.extend_from_slice(rpodlib::PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER);
        note.extend_from_slice(rpodlib::PHOTO_DB_RECOVERY_NOTE_END_MARKER);
        std::fs::write(stage.join("RECOVERY.TXT"), &note).unwrap();
        let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
        queue.set(Some(&rpodlib::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        db.mountpoint = Some(destination.clone());
        let entries = db.pending_recovery_entries().unwrap();
        let note = entries[0].read_note().unwrap().unwrap();
        assert_eq!(
            rpodlib::PhotoDbRecoveryNoteEnding::classify(&note),
            rpodlib::PhotoDbRecoveryNoteEnding::Truncated
        );
        assert!(queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .is_err());
        assert!(queue.is_pending());
        assert_eq!(db.photos[0].creation_date, expected - 3600);
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        // A cloned pending library can commit independently to the origin
        // while the destination remains blocked by its retained stage.
        let mut origin_queue = rpodlib::PhotoDbSysInfoQueue::default();
        origin_queue.set(Some(&rpodlib::FlatSysInfo::from_bytes(
            b"ModelNumStr: MA623\n",
        )));
        #[cfg(windows)]
        let orphan_lock = {
            use std::os::windows::fs::OpenOptionsExt;
            let orphan = origin_thumbs.join("F3004_49.ithmb");
            std::fs::write(&orphan, b"orphan").unwrap();
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(3)
                .open(orphan)
                .unwrap()
        };
        let origin_status = origin_queue
            .write_to_mountpoint(&mut independent, &mut [])
            .unwrap();
        let cleanup_failed = match origin_status.database {
            rpodlib::PhotoDbWriteStatus::Complete => false,
            rpodlib::PhotoDbWriteStatus::CommittedWithCleanupError(error) => {
                assert!(error.to_string().contains("F3004_49.ithmb"));
                true
            }
            _ => panic!("unknown PhotoDB write status"),
        };
        assert_eq!(cleanup_failed, cfg!(windows));
        assert_eq!(
            if cleanup_failed {
                b"2".as_slice()
            } else {
                b"1".as_slice()
            },
            run_oracle(
                "photo_post_commit_status",
                format!("{} 0", u8::from(cleanup_failed)).as_bytes()
            )
        );
        assert!(origin_status.sysinfo_error.is_none() && !origin_queue.is_pending());
        assert_eq!(
            independent.photos[0].creation_date.to_string().as_bytes(),
            run_oracle("photo_timestamp", b"5 540")
        );
        assert_eq!(independent.photos[1].creation_date, memory_before);
        assert!(independent
            .photos
            .iter()
            .all(|photo| photo.pending_photo_timestamp.is_none()));
        assert!(db
            .photos
            .iter()
            .all(|photo| photo.pending_photo_timestamp.is_some()));
        assert!(queue.is_pending());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        #[cfg(windows)]
        {
            drop(orphan_lock);
            let retry = origin_queue
                .write_to_mountpoint(&mut independent, &mut [])
                .unwrap();
            assert!(matches!(
                retry.database,
                rpodlib::PhotoDbWriteStatus::Complete
            ));
            assert!(retry.sysinfo_error.is_none() && !origin_queue.is_pending());
            assert_eq!(
                independent.photos[0].creation_date.to_string().as_bytes(),
                run_oracle("photo_timestamp", b"5 540")
            );
            assert!(!origin_thumbs.join("F3004_49.ithmb").exists());
            assert!(db
                .photos
                .iter()
                .all(|photo| photo.pending_photo_timestamp.is_some()));
        }
        std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_001_234)),
        )
        .unwrap();
        drop(file);
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        assert_eq!(db.photos[0].creation_date, expected);
        assert_eq!(db.photos[1].creation_date, memory_before + 3600);
        assert!(db
            .photos
            .iter()
            .all(|photo| photo.pending_photo_timestamp.is_none()));
        assert_eq!(db.try_add_album(detached, -1).unwrap(), 1);
        db.write_to_mountpoint().unwrap();
        let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&destination).unwrap();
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
        std::fs::remove_file(origin_thumbs.join("F10_1.ithmb")).unwrap();
        std::fs::remove_dir(origin_thumbs).unwrap();
        std::fs::remove_file(origin.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(origin.join("Photos")).unwrap();
        std::fs::remove_file(thumbs.join("F10_1.ithmb")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_file(destination.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(destination.join("Photos")).unwrap();
        std::fs::remove_file(&source).unwrap();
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
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn pending_timestamp_range_is_checked_for_each_destination() {
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};
    let seconds = u64::from(u32::MAX) - 2_082_844_800 - 5_400;
    let c_input = format!("{seconds} 3600");
    let expected: i64 =
        std::str::from_utf8(&run_oracle("photo_timestamp_custom", c_input.as_bytes()))
            .unwrap()
            .parse()
            .unwrap();
    assert_eq!(expected, i64::from(u32::MAX) - 1800);
    let lower = format!("{} 7200", -2_082_844_800i64 - 5400);
    assert_eq!(
        run_oracle("photo_timestamp_custom", lower.as_bytes()),
        b"1800"
    );
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-time-boundary-{}-{suffix}",
            std::process::id()
        ));
        let origin = root.join("origin");
        let destination = root.join("destination");
        for (mount, raw) in [(&origin, 600i16), (&destination, 540i16)] {
            let device = mount.join("iPod_Control/Device");
            let thumbs = mount.join("Photos/Thumbs");
            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(&thumbs).unwrap();
            let mut prefs = vec![0u8; 2924];
            prefs[0xb22..0xb24].copy_from_slice(&raw.to_le_bytes());
            std::fs::write(device.join("Preferences"), prefs).unwrap();
            std::fs::write(thumbs.join("F10_1.ithmb"), b"DATA").unwrap();
        }
        let source = root.join("source");
        let file = std::fs::File::create(&source).unwrap();
        file.set_times(
            std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(seconds)),
        )
        .unwrap();
        drop(file);
        let mut good = rpodlib::PhotoDb::create(Some(origin.clone()));
        good.byte_order = order;
        good.add_pending_photo(rpodlib::Thumb::new_from_file(&source), -1)
            .unwrap();
        assert_eq!(good.photos[0].creation_date, i64::from(u32::MAX) + 1800);
        {
            let photo = Arc::make_mut(&mut good.photos[0]);
            photo.thumbnail = Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset: 0,
                    size: 4,
                    width: 2,
                    height: 1,
                    ..Default::default()
                }],
                rotation: 0,
            });
        }
        good.photo_albums[0].members[0] = Arc::clone(&good.photos[0]);
        good.file_formats.push((10, 4));
        let mut bad = good.clone();
        let mut bad_album = rpodlib::PhotoAlbum::new("bad-detached");
        bad_album.members.push(Arc::clone(&bad.photos[0]));
        let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
        let mut bad_queue = rpodlib::PhotoDbSysInfoQueue::default();
        bad_queue.set(Some(&info));
        let error = bad_queue
            .write_to_mountpoint(&mut bad, std::slice::from_mut(&mut bad_album))
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("photo timestamp is out of range"));
        assert!(bad_queue.is_pending() && bad.photos[0].pending_photo_timestamp.is_some());
        assert!(Arc::ptr_eq(&bad_album.members[0], &bad.photos[0]));
        assert!(!origin.join("Photos/Photo Database").exists());
        assert!(!origin.join("iPod_Control/Device/SysInfo").exists());
        let stage = destination.join("Photos/.rpodlib-photo-boundary");
        std::fs::create_dir(&stage).unwrap();
        let mut note = b"inspect".to_vec();
        note.extend_from_slice(rpodlib::PHOTO_DB_RECOVERY_NOTE_TRUNCATED_MARKER);
        note.extend_from_slice(rpodlib::PHOTO_DB_RECOVERY_NOTE_END_MARKER);
        std::fs::write(stage.join("RECOVERY.TXT"), note).unwrap();
        good.mountpoint = Some(destination.clone());
        let mut good_album = rpodlib::PhotoAlbum::new("good-detached");
        good_album
            .members
            .extend([Arc::clone(&good.photos[0]), Arc::clone(&good.photos[0])]);
        let mut good_queue = rpodlib::PhotoDbSysInfoQueue::default();
        good_queue.set(Some(&info));
        assert!(good_queue
            .write_to_mountpoint(&mut good, std::slice::from_mut(&mut good_album))
            .is_err());
        assert!(good_queue.is_pending() && good.photos[0].pending_photo_timestamp.is_some());
        assert_eq!(
            rpodlib::PhotoDbRecoveryNoteEnding::classify(
                &good.pending_recovery_entries().unwrap()[0]
                    .read_note()
                    .unwrap()
                    .unwrap()
            ),
            rpodlib::PhotoDbRecoveryNoteEnding::Truncated
        );
        std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
        std::fs::remove_dir(stage).unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(UNIX_EPOCH + Duration::from_secs(seconds + 10_000)),
        )
        .unwrap();
        drop(file);
        let status = good_queue
            .write_to_mountpoint(&mut good, std::slice::from_mut(&mut good_album))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none() && !good_queue.is_pending());
        assert_eq!(good.photos[0].creation_date, expected);
        assert!(good.photos[0].pending_photo_timestamp.is_none());
        assert!(Arc::ptr_eq(&good_album.members[0], &good.photos[0]));
        assert_eq!(good.try_add_album(good_album, -1).unwrap(), 1);
        good.write_to_mountpoint().unwrap();
        let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&destination).unwrap();
        assert_eq!(parsed.byte_order, order);
        assert_eq!(parsed.photos[0].creation_date, expected);
        assert_eq!(parsed.photo_albums[1].members.len(), 2);
        assert!(parsed.photo_albums[1]
            .members
            .iter()
            .all(|member| Arc::ptr_eq(member, &parsed.photos[0])));
        // Retry the untouched clone after correcting the origin timezone.
        let mut prefs = vec![0u8; 2924];
        prefs[0xb22..0xb24].copy_from_slice(&540i16.to_le_bytes());
        std::fs::write(origin.join("iPod_Control/Device/Preferences"), prefs).unwrap();
        let status = bad_queue
            .write_to_mountpoint(&mut bad, std::slice::from_mut(&mut bad_album))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none() && !bad_queue.is_pending());
        assert_eq!(bad.photos[0].creation_date, expected);
        assert!(Arc::ptr_eq(&bad_album.members[0], &bad.photos[0]));
        std::fs::remove_file(source).unwrap();
        for mount in [origin, destination] {
            let photos = mount.join("Photos");
            std::fs::remove_file(photos.join("Thumbs/F10_1.ithmb")).unwrap();
            std::fs::remove_dir(photos.join("Thumbs")).unwrap();
            std::fs::remove_file(photos.join("Photo Database")).unwrap();
            std::fs::remove_dir(photos).unwrap();
            let device = mount.join("iPod_Control/Device");
            std::fs::remove_file(device.join("SysInfo")).unwrap();
            std::fs::remove_file(device.join("Preferences")).unwrap();
            std::fs::remove_dir(device).unwrap();
            std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
            std::fs::remove_dir(mount).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn colliding_sysinfo_defers_queued_install_until_the_name_is_repaired() {
    use std::sync::Arc;

    let root =
        std::env::temp_dir().join(format!("rpod-photo-sysinfo-model-{}", std::process::id()));
    let device = root.join("iPod_Control/Device");
    let photos = root.join("Photos");
    std::fs::create_dir_all(&device).unwrap();
    std::fs::create_dir_all(&photos).unwrap();
    let first = device.join("sYsInFo");
    let second = device.join("SysInfo");
    let original = b"ModelNumStr: MA146\n";
    std::fs::write(&first, original).unwrap();
    let collision = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&second)
    {
        Ok(mut file) => {
            file.write_all(b"ModelNumStr: MA497\n").unwrap();
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(error) => panic!("could not create SysInfo collision fixture: {error}"),
    };
    let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
    let photo = Arc::new(rpodlib::Artwork {
        thumbnail: Some(rpodlib::Thumb::Ipod {
            rotation: 0,
            items: Vec::new(),
        }),
        ..Default::default()
    });
    db.photos.push(Arc::clone(&photo));
    db.photo_albums[0].members.push(Arc::clone(&photo));
    let mut detached = rpodlib::PhotoAlbum::new("detached");
    detached.members.extend([Arc::clone(&photo), photo]);

    let database = photos.join("Photo Database");
    if collision {
        assert_eq!(
            run_oracle("photo_case_name_match", b"SysInfo sYsInFo"),
            b"1"
        );
        let error = db.write_to_mountpoint().unwrap_err();
        assert!(error.to_string().contains("ambiguous SysInfo names"));
        assert!(!database.exists());
    }
    let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
    queue.set(Some(&rpodlib::FlatSysInfo::from_bytes(
        b"ModelNumStr: MA623\n",
    )));
    let status = queue
        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
        .unwrap();
    assert!(matches!(
        status.database,
        rpodlib::PhotoDbWriteStatus::Complete
    ));
    assert!(database.is_file());
    assert_eq!(status.sysinfo_committed, !collision);
    assert_eq!(queue.is_pending(), collision);
    let status_code = if status.sysinfo_error.is_some() {
        b'3'
    } else {
        b'1'
    };
    let input = if collision { b"0 1" } else { b"0 0" };
    assert_eq!(run_oracle("photo_post_commit_status", input), [status_code]);
    assert!(detached
        .members
        .iter()
        .all(|member| Arc::ptr_eq(member, &db.photos[0])));
    if collision {
        assert!(status
            .sysinfo_error
            .unwrap()
            .to_string()
            .contains("ambiguous SysInfo names"));
        assert_eq!(std::fs::read(&first).unwrap(), original);
        assert_eq!(std::fs::read(&second).unwrap(), b"ModelNumStr: MA497\n");
        std::fs::remove_file(second).unwrap();
        let retry = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(retry.sysinfo_committed && retry.sysinfo_error.is_none());
        assert!(!queue.is_pending());
    }
    assert_eq!(std::fs::read(&first).unwrap(), b"ModelNumStr: MA623\n");
    let device_names: Vec<_> = std::fs::read_dir(&device)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(device_names, [std::ffi::OsString::from("sYsInFo")]);
    db.try_add_album(detached, -1).unwrap();
    db.write_to_mountpoint().unwrap();
    let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
    assert_eq!(parsed.photo_albums[1].members.len(), 2);
    assert!(parsed.photo_albums[1]
        .members
        .iter()
        .all(|member| Arc::ptr_eq(member, &parsed.photos[0])));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pending_lower_timestamp_boundary_survives_cloned_device_retries() {
    use std::sync::Arc;
    use std::time::{Duration, UNIX_EPOCH};

    for (bias, fractional) in [(5400i64, false), (7200, false), (5400, true), (7200, true)] {
        let seconds = -2_082_844_800i64 - bias;
        let provisional = 3600 - bias;
        let final_value = 7200 - bias;
        let expected = run_oracle(
            "photo_timestamp_custom",
            format!("{seconds} 7200").as_bytes(),
        );
        assert_eq!(expected, final_value.to_string().as_bytes());
        // libgpod casts negative values; device writes instead reject them.
        assert_eq!(
            run_oracle(
                "photo_timestamp_custom",
                format!("{seconds} 3600").as_bytes()
            ),
            (provisional as u32).to_string().as_bytes()
        );

        for (suffix, order) in [
            ("le", rpodlib::ByteOrder::Little),
            ("be", rpodlib::ByteOrder::Big),
        ] {
            let root = std::env::temp_dir().join(format!(
                "rpod-photo-lower-boundary-{}-{suffix}-{bias}-{fractional}",
                std::process::id()
            ));
            let origin = root.join("origin");
            let destination = root.join("destination");
            for (mount, raw) in [(&origin, 540i16), (&destination, 600i16)] {
                let device = mount.join("iPod_Control/Device");
                let thumbs = mount.join("Photos/Thumbs");
                std::fs::create_dir_all(&device).unwrap();
                std::fs::create_dir_all(&thumbs).unwrap();
                let mut prefs = vec![0u8; 2924];
                prefs[0xb22..0xb24].copy_from_slice(&raw.to_le_bytes());
                std::fs::write(device.join("Preferences"), prefs).unwrap();
                std::fs::write(thumbs.join("F10_1.ithmb"), b"DATA").unwrap();
            }
            let source = root.join("source");
            let file = std::fs::File::create(&source).unwrap();
            let source_time = UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
                + if fractional {
                    Duration::from_millis(750)
                } else {
                    Duration::ZERO
                };
            file.set_times(std::fs::FileTimes::new().set_modified(source_time))
                .unwrap();
            drop(file);
            let mut good = rpodlib::PhotoDb::create(Some(origin.clone()));
            good.byte_order = order;
            good.add_pending_photo(rpodlib::Thumb::new_from_file(&source), -1)
                .unwrap();
            assert_eq!(good.photos[0].creation_date, provisional);
            Arc::make_mut(&mut good.photos[0]).thumbnail = Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset: 0,
                    size: 4,
                    width: 2,
                    height: 1,
                    ..Default::default()
                }],
                rotation: 0,
            });
            good.photo_albums[0].members[0] = Arc::clone(&good.photos[0]);
            good.file_formats.push((10, 4));
            let mut bad = good.clone();
            let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
            let mut bad_album = rpodlib::PhotoAlbum::new("bad-detached");
            bad_album.members.push(Arc::clone(&bad.photos[0]));
            let mut bad_queue = rpodlib::PhotoDbSysInfoQueue::default();
            bad_queue.set(Some(&info));
            let error = bad_queue
                .write_to_mountpoint(&mut bad, std::slice::from_mut(&mut bad_album))
                .unwrap_err();
            assert!(error
                .to_string()
                .contains("photo timestamp is out of range"));
            assert!(bad_queue.is_pending() && bad.photos[0].pending_photo_timestamp.is_some());
            assert!(Arc::ptr_eq(&bad_album.members[0], &bad.photos[0]));
            assert!(!origin.join("Photos/Photo Database").exists());

            good.mountpoint = Some(destination.clone());
            let mut detached = rpodlib::PhotoAlbum::new("detached");
            detached
                .members
                .extend([Arc::clone(&good.photos[0]), Arc::clone(&good.photos[0])]);
            let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
            queue.set(Some(&info));
            let stage = destination.join("Photos/.rpodlib-photo-lower-boundary");
            std::fs::create_dir(&stage).unwrap();
            std::fs::write(stage.join("RECOVERY.TXT"), b"inspect").unwrap();
            assert!(queue
                .write_to_mountpoint(&mut good, std::slice::from_mut(&mut detached))
                .is_err());
            assert!(queue.is_pending() && good.photos[0].pending_photo_timestamp.is_some());
            std::fs::remove_file(stage.join("RECOVERY.TXT")).unwrap();
            std::fs::remove_dir(stage).unwrap();
            let status = queue
                .write_to_mountpoint(&mut good, std::slice::from_mut(&mut detached))
                .unwrap();
            assert!(matches!(
                status.database,
                rpodlib::PhotoDbWriteStatus::Complete
            ));
            assert!(status.sysinfo_error.is_none() && !queue.is_pending());
            assert_eq!(
                good.photos[0].creation_date.to_string().as_bytes(),
                expected
            );
            assert!(Arc::ptr_eq(&detached.members[0], &good.photos[0]));
            good.try_add_album(detached, -1).unwrap();
            good.write_to_mountpoint().unwrap();
            let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&destination).unwrap();
            assert_eq!(parsed.byte_order, order);
            assert_eq!(parsed.photos[0].creation_date, final_value);
            assert_eq!(parsed.photo_albums[1].members.len(), 2);
            assert!(parsed.photo_albums[1]
                .members
                .iter()
                .all(|member| Arc::ptr_eq(member, &parsed.photos[0])));

            // The rejected clone retains its original source timestamp and queue.
            assert_eq!(bad.photos[0].creation_date, provisional);
            let mut prefs = vec![0u8; 2924];
            prefs[0xb22..0xb24].copy_from_slice(&600i16.to_le_bytes());
            std::fs::write(origin.join("iPod_Control/Device/Preferences"), prefs).unwrap();
            let status = bad_queue
                .write_to_mountpoint(&mut bad, std::slice::from_mut(&mut bad_album))
                .unwrap();
            assert!(matches!(
                status.database,
                rpodlib::PhotoDbWriteStatus::Complete
            ));
            assert!(status.sysinfo_error.is_none() && !bad_queue.is_pending());
            assert_eq!(bad.photos[0].creation_date, final_value);
            assert!(Arc::ptr_eq(&bad_album.members[0], &bad.photos[0]));
            std::fs::remove_file(source).unwrap();
            for mount in [origin, destination] {
                let photos = mount.join("Photos");
                std::fs::remove_file(photos.join("Thumbs/F10_1.ithmb")).unwrap();
                std::fs::remove_dir(photos.join("Thumbs")).unwrap();
                std::fs::remove_file(photos.join("Photo Database")).unwrap();
                std::fs::remove_dir(photos).unwrap();
                let device = mount.join("iPod_Control/Device");
                std::fs::remove_file(device.join("SysInfo")).unwrap();
                std::fs::remove_file(device.join("Preferences")).unwrap();
                std::fs::remove_dir(device).unwrap();
                std::fs::remove_dir(mount.join("iPod_Control")).unwrap();
                std::fs::remove_dir(mount).unwrap();
            }
            std::fs::remove_dir(root).unwrap();
        }
    }
}

#[test]
fn edited_photo_timestamp_boundaries_preserve_queued_retries() {
    use std::sync::Arc;

    let info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\n");
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        for field in ["creation", "digitized"] {
            for value in [-1, 0, 1, i64::from(u32::MAX), i64::from(u32::MAX) + 1] {
                let expected =
                    run_oracle("photo_raw_timestamp_in_range", value.to_string().as_bytes())
                        == b"1";
                let root = std::env::temp_dir().join(format!(
                    "rpod-photo-raw-boundary-{}-{suffix}-{field}-{value}",
                    std::process::id()
                ));
                let photos = root.join("Photos");
                let device = root.join("iPod_Control/Device");
                std::fs::create_dir_all(&photos).unwrap();
                std::fs::create_dir_all(&device).unwrap();
                let mut db = rpodlib::PhotoDb::create(None::<&str>);
                db.byte_order = order;
                db.add_pending_photo(rpodlib::Thumb::new_from_data([1u8]), -1)
                    .unwrap();
                let original = db.clone();
                {
                    let photo = Arc::make_mut(&mut db.photos[0]);
                    if field == "creation" {
                        photo.creation_date = value;
                    } else {
                        photo.digitized_date = value;
                    }
                    // Invalid values must fail before attempting to decode this image.
                    if expected {
                        photo.thumbnail = Some(rpodlib::Thumb::Ipod {
                            items: Vec::new(),
                            rotation: 0,
                        });
                    }
                }
                db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
                db.mountpoint = Some(root.clone());
                let mut detached = rpodlib::PhotoAlbum::new("detached");
                detached
                    .members
                    .extend([Arc::clone(&db.photos[0]), Arc::clone(&db.photos[0])]);
                let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
                queue.set(Some(&info));
                let result =
                    queue.write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached));
                assert_eq!(result.is_ok(), expected, "{suffix} {field} {value}");
                if !expected {
                    assert!(result
                        .unwrap_err()
                        .to_string()
                        .contains(&format!("photo {field} timestamp is out of range")));
                    assert!(queue.is_pending());
                    assert!(db.photos[0].pending_photo_timestamp.is_some());
                    assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
                    assert!(!photos.join("Thumbs").exists());
                    assert!(!photos.join("Photo Database").exists());
                    assert!(!device.join("SysInfo").exists());
                    let photo = Arc::make_mut(&mut db.photos[0]);
                    if field == "creation" {
                        photo.creation_date = 123;
                    } else {
                        photo.digitized_date = 123;
                    }
                    photo.thumbnail = Some(rpodlib::Thumb::Ipod {
                        items: Vec::new(),
                        rotation: 0,
                    });
                    db.photo_albums[0].members[0] = Arc::clone(&db.photos[0]);
                    detached.members = vec![Arc::clone(&db.photos[0]), Arc::clone(&db.photos[0])];
                    queue
                        .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
                        .unwrap();
                }
                assert!(!queue.is_pending());
                assert!(db.photos[0].pending_photo_timestamp.is_none());
                assert!(original.photos[0].pending_photo_timestamp.is_some());
                assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
                db.try_add_album(detached, -1).unwrap();
                db.write_to_mountpoint().unwrap();
                let parsed = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
                let actual = if field == "creation" {
                    parsed.photos[0].creation_date
                } else {
                    parsed.photos[0].digitized_date
                };
                assert_eq!(actual, if expected { value } else { 123 });
                let bytes = std::fs::read(photos.join("Photo Database")).unwrap();
                let (tag, big_endian) = match order {
                    rpodlib::ByteOrder::Little => (b"mhii", 0),
                    rpodlib::ByteOrder::Big => (b"iihm", 1),
                };
                let record = bytes.windows(4).position(|window| window == tag).unwrap();
                let dates = format!(
                    "{big_endian} {} {}",
                    db.photos[0].creation_date, db.photos[0].digitized_date,
                );
                assert_eq!(
                    &bytes[record + 40..record + 48],
                    run_oracle("photo_mhii_dates", dates.as_bytes()),
                );
                assert_eq!(parsed.byte_order, order);
                assert_eq!(parsed.photo_albums[1].members.len(), 2);
                assert!(parsed.photo_albums[1]
                    .members
                    .iter()
                    .all(|member| Arc::ptr_eq(member, &parsed.photos[0])));
                std::fs::remove_file(photos.join("Photo Database")).unwrap();
                std::fs::remove_dir(&photos).unwrap();
                std::fs::remove_file(device.join("SysInfo")).unwrap();
                std::fs::remove_dir(&device).unwrap();
                std::fs::remove_dir(root.join("iPod_Control")).unwrap();
                std::fs::remove_dir(root).unwrap();
            }
        }
    }
}

#[test]
fn photo_file_timestamp_matches_c_device_time() {
    use std::time::{Duration, UNIX_EPOCH};
    let root = std::env::temp_dir().join(format!("rpod-photo-c-time-{}", std::process::id()));
    let device = root.join("iPod_Control/Device");
    std::fs::create_dir_all(&device).unwrap();
    let source = root.join("source.png");
    let file = std::fs::File::create(&source).unwrap();
    file.set_times(
        std::fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
    )
    .unwrap();
    drop(file);
    for (generation, raw, len, offset) in [
        (4, 21i16, 2892, 0xb10),
        (4, 25, 2892, 0xb10),
        (4, 26, 2892, 0xb10),
        (4, 27, 2892, 0xb10),
        (5, 0, 2924, 0xb22),
        (5, 540, 2924, 0xb22),
        (5, 1020, 2924, 0xb22),
    ] {
        let mut prefs = vec![0u8; len];
        prefs[offset..offset + 2].copy_from_slice(&raw.to_le_bytes());
        std::fs::write(device.join("Preferences"), prefs).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.add_pending_photo(rpodlib::Thumb::new_from_file(&source), -1)
            .unwrap();
        assert_eq!(
            db.photos[0].creation_date.to_string().as_bytes(),
            run_oracle("photo_timestamp", format!("{generation} {raw}").as_bytes()),
            "generation {generation}, raw offset {raw}"
        );
    }
    std::fs::remove_file(source).unwrap();
    std::fs::remove_file(device.join("Preferences")).unwrap();
    std::fs::remove_dir(&device).unwrap();
    std::fs::remove_dir(root.join("iPod_Control")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn big_endian_photo_filename_matches_c_reference() {
    use std::sync::Arc;
    let photo = Arc::new(rpodlib::Artwork {
        id: 64,
        thumbnail: Some(rpodlib::Thumb::Ipod {
            items: vec![rpodlib::IpodThumbItem {
                filename: ":Thumbs:F10_1.ithmb".into(),
                format_id: 10,
                size: 16,
                width: 4,
                height: 2,
                ..Default::default()
            }],
            rotation: 0,
        }),
        ..Default::default()
    });
    let mut db = rpodlib::PhotoDb::create(None::<&str>);
    db.byte_order = rpodlib::ByteOrder::Big;
    db.photos.push(Arc::clone(&photo));
    db.photo_albums[0].members.push(photo);
    db.photo_albums[0].album_id = 101;
    db.photo_albums[0].prev_album_id = 100;
    db.file_formats.push((10, 16));
    let bytes = rpodlib::serialize_photo_db(&db).unwrap();
    assert_eq!(bytes, run_oracle("photobe_full", &[]));
    let offset = bytes
        .windows(4)
        .enumerate()
        .find(|(i, tag)| *tag == b"dohm" && bytes.get(i + 12..i + 14) == Some(&[0, 3]))
        .unwrap()
        .0;
    let len = u32::from_be_bytes(bytes[offset + 8..offset + 12].try_into().unwrap()) as usize;
    assert_eq!(
        &bytes[offset..offset + len],
        run_oracle("photobe_filename", &[])
    );
    let parsed = rpodlib::parse_photo_db(&bytes).unwrap();
    assert_eq!(parsed.byte_order, rpodlib::ByteOrder::Big);
    assert_eq!(
        parsed.photos[0].thumbnail.as_ref().unwrap().ipod_items()[0].filename,
        ":Thumbs:F10_1.ithmb"
    );
}

#[test]
fn photo_mountpoint_ids_match_c_assignment() {
    use std::sync::Arc;
    let root = std::env::temp_dir().join(format!("rpod-photo-c-{}", std::process::id()));
    let thumbs = root.join("Photos/Thumbs");
    std::fs::create_dir_all(&thumbs).unwrap();
    std::fs::write(thumbs.join("F10_1.ithmb"), [0u8; 32]).unwrap();
    let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
    db.file_formats.push((10, 16));
    for offset in [0, 16] {
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset,
                    size: 16,
                    width: 4,
                    height: 2,
                    ..Default::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(photo);
    }
    db.create_album("Trips", -1);
    db.photo_albums[1].members = db.photos.clone();
    db.create_album("Favorites", -1);
    db.photo_albums[2].members.push(Arc::clone(&db.photos[0]));
    db.write_to_mountpoint().unwrap();
    let mut ids = String::new();
    for photo in &db.photos {
        ids.push_str(&format!("{} ", photo.id));
    }
    for album in &db.photo_albums {
        ids.push_str(&format!("{} {} ", album.album_id, album.prev_album_id));
    }
    assert_eq!(ids.as_bytes(), run_oracle("photoids", &[]));
    std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
    std::fs::remove_file(thumbs.join("F10_1.ithmb")).unwrap();
    std::fs::remove_dir(&thumbs).unwrap();
    std::fs::remove_dir(root.join("Photos")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn compressed_itunescdb_envelope_matches_c_zlib_behavior() {
    let mut db = ItunesDb::new();
    db.tracks.push(Track {
        id: 1,
        dbid: 42,
        title: Some("A differential fixture".into()),
        ..Track::default()
    });
    let input = db.serialize().unwrap();
    let rust = rpodlib::compress_itunescdb(&input).unwrap();
    let c = run_oracle("compress", &input);
    let header = u32::from_le_bytes(input[4..8].try_into().unwrap()) as usize;
    let mut expected_header = input[..header].to_vec();
    expected_header[0xa8] = 1;
    for output in [&rust, &c] {
        assert_eq!(
            u32::from_le_bytes(output[8..12].try_into().unwrap()) as usize,
            output.len()
        );
        let mut actual_header = output[..header].to_vec();
        actual_header[8..12].copy_from_slice(&expected_header[8..12]);
        assert_eq!(actual_header, expected_header);
        let mut body = Vec::new();
        flate2::read::ZlibDecoder::new(&output[header..])
            .read_to_end(&mut body)
            .unwrap();
        assert_eq!(body, input[header..]);
        assert_eq!(
            ItunesDb::parse(output).unwrap().tracks[0].title.as_deref(),
            Some("A differential fixture")
        );
    }
    assert!(DeviceCapabilities::new(IpodGeneration::Touch1).supports_compressed_itunesdb());
}

#[test]
fn case_repaired_photo_thumbnail_write_matches_c_name_model() {
    use std::sync::Arc;
    assert_eq!(
        run_oracle("photo_case_name_match", b"F10_1.ithmb f10_1.ITHMB"),
        b"1"
    );
    assert_eq!(
        run_oracle("photo_case_name_match", b"F10_1.ithmb f10_2.ithmb"),
        b"0"
    );
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root =
            std::env::temp_dir().join(format!("rpod-photo-case-c-{}-{suffix}", std::process::id()));
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let source = thumbs.join("f10_1.ITHMB");
        std::fs::write(&source, b"slot").unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.file_formats.push((10, 4));
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
                    offset: 0,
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
        assert!(matches!(
            db.write_to_mountpoint_with_status().unwrap(),
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert_eq!(loaded.photos.len(), 1);
        assert_eq!(std::fs::read(&source).unwrap(), b"slot");
        std::fs::remove_file(source).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn case_collision_failure_preserves_detached_album_for_retry() {
    use std::sync::Arc;
    if filesystem_is_case_insensitive(&std::env::temp_dir()) {
        eprintln!("skipping: case-collision fixtures need a case-sensitive filesystem");
        return;
    }
    assert_eq!(
        run_oracle("photo_case_name_match", b"F10_1.ithmb f10_1.ITHMB"),
        b"1"
    );
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-case-recovery-{}-{suffix}",
            std::process::id()
        ));
        let thumbs = root.join("Photos/Thumbs");
        std::fs::create_dir_all(&thumbs).unwrap();
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ImageSpecifications</key><array><dict><key>FormatId</key><integer>10</integer><key>RenderWidth</key><integer>2</integer><key>RenderHeight</key><integer>1</integer><key>PixelFormat</key><string>4C353635</string></dict></array></dict></plist>"#).unwrap();
        let first = thumbs.join("F10_1.ithmb");
        let orphan = thumbs.join("F10_49.ithmb");
        let orphan_conflict = thumbs.join("f10_49.ITHMB");
        let conflicting = thumbs.join("f10_1.ITHMB");
        std::fs::write(&first, b"slot").unwrap();
        let notes_upper = thumbs.join("NOTES");
        let notes_lower = thumbs.join("notes");
        std::fs::write(&notes_upper, b"one").unwrap();
        std::fs::write(&notes_lower, b"two").unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        db.file_formats.push((10, 4));
        let photo = Arc::new(rpodlib::Artwork {
            artwork_size: 333,
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: vec![rpodlib::IpodThumbItem {
                    filename: ":Thumbs:F10_1.ithmb".into(),
                    format_id: 10,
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
        db.photo_albums[0].members.push(Arc::clone(&photo));
        let album = db.create_album("Detached", -1);
        db.album_add_photo(album, photo, -1);
        db.write_to_mountpoint().unwrap();
        let database = root.join("Photos/Photo Database");
        let original = std::fs::read(&database).unwrap();
        let mount = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: the C string outlives the handle, and owned objects are consumed once.
        unsafe {
            let handle = rpodlib::ffi::rpodlib_photodb_parse_from_mountpoint(mount.as_ptr());
            assert!(!handle.is_null());
            let detached = rpodlib::ffi::rpodlib_photodb_album_unlink(handle, 1);
            assert!(!detached.is_null());
            std::fs::write(&conflicting, b"other").unwrap();
            std::fs::write(&orphan, b"orphan-a").unwrap();
            std::fs::write(&orphan_conflict, b"orphan-b").unwrap();
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                0
            );
            let message = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!message.is_null());
            let text = std::ffi::CStr::from_ptr(message).to_string_lossy();
            assert!(text.contains("F10_1.ithmb") && text.contains("f10_1.ITHMB"));
            assert!(text.contains("F10_49.ithmb") && text.contains("f10_49.ITHMB"));
            assert_eq!(std::fs::read(&orphan).unwrap(), b"orphan-a");
            assert_eq!(std::fs::read(&orphan_conflict).unwrap(), b"orphan-b");
            assert_eq!(std::fs::read(&database).unwrap(), original);
            assert_eq!(std::fs::read(&first).unwrap(), b"slot");
            assert_eq!(std::fs::read(&conflicting).unwrap(), b"other");
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_is_live(handle, detached, 0),
                1
            );
            std::fs::remove_file(&conflicting).unwrap();
            std::fs::remove_file(&orphan_conflict).unwrap();
            let database_conflict = root.join("Photos/photo database");
            std::fs::write(&database_conflict, &original).unwrap();
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                0
            );
            let database_error = rpodlib::ffi::rpodlib_photodb_last_write_error(handle);
            assert!(!database_error.is_null());
            assert!(std::ffi::CStr::from_ptr(database_error)
                .to_string_lossy()
                .contains("ambiguous Photo Database names"));
            rpodlib::ffi::rpodlib_string_free(database_error);
            assert_eq!(std::fs::read(&database).unwrap(), original);
            assert_eq!(std::fs::read(&database_conflict).unwrap(), original);
            assert!(orphan.exists());
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_owned_album_member_is_live(handle, detached, 0),
                1
            );
            std::fs::remove_file(database_conflict).unwrap();
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_album_add(handle, detached, -1),
                1
            );
            assert_eq!(
                rpodlib::ffi::rpodlib_photodb_write_to_mountpoint_status(handle),
                1
            );
            assert!(rpodlib::ffi::rpodlib_photodb_last_write_error(handle).is_null());
            assert!(!orphan.exists());
            rpodlib::ffi::rpodlib_string_free(message);
            rpodlib::ffi::rpodlib_photodb_free(handle);
        }
        let recovered = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(recovered.byte_order, order);
        assert!(Arc::ptr_eq(
            &recovered.photo_albums[1].members[0],
            &recovered.photos[0]
        ));
        assert_eq!(
            recovered.photos[0].artwork_size.to_string().as_bytes(),
            run_oracle("photo_detached_album_recovery", &[])
        );
        assert_eq!(std::fs::read(&notes_upper).unwrap(), b"one");
        assert_eq!(std::fs::read(&notes_lower).unwrap(), b"two");
        std::fs::remove_file(notes_upper).unwrap();
        std::fs::remove_file(notes_lower).unwrap();
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(database).unwrap();
        std::fs::remove_dir(thumbs).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_file(device.join("SysInfoExtended")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn changed_photo_sysinfo_drives_formats_matching_c() {
    let expected = run_oracle("photo_changed_sysinfo_formats", &[]);
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-sysinfo-c-{}-{suffix}",
            std::process::id()
        ));
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("SysInfo"), b"ModelNumStr: MA146\n").unwrap();
        let mut info = rpodlib::FlatSysInfo::read(&root).unwrap();
        info.set("ModelNumStr", Some("MA623"));
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        let status = db
            .write_to_mountpoint_with_sysinfo_and_status(&info)
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none());
        let actual = db
            .file_formats
            .iter()
            .map(|(id, size)| format!("{id}:{size}\n"))
            .collect::<String>();
        assert_eq!(actual.as_bytes(), expected);
        assert_eq!(
            rpodlib::FlatSysInfo::read(&root)
                .unwrap()
                .get("ModelNumStr"),
            Some("MA623")
        );
        assert_eq!(
            rpodlib::PhotoDb::parse_from_mountpoint(&root)
                .unwrap()
                .byte_order,
            order
        );
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_file(root.join("Photos/Photo Database")).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn queued_sysinfo_survives_failures_and_refreshes_detached_album() {
    use std::sync::Arc;
    let expected = run_oracle("photo_changed_sysinfo_formats", &[]);
    for (suffix, order) in [
        ("le", rpodlib::ByteOrder::Little),
        ("be", rpodlib::ByteOrder::Big),
    ] {
        let root = std::env::temp_dir().join(format!(
            "rpod-photo-queued-sysinfo-{}-{suffix}",
            std::process::id()
        ));
        std::fs::create_dir_all(root.join("Photos")).unwrap();
        let mut db = rpodlib::PhotoDb::create(Some(root.clone()));
        db.byte_order = order;
        let photo = Arc::new(rpodlib::Artwork {
            thumbnail: Some(rpodlib::Thumb::Ipod {
                items: Vec::new(),
                rotation: 0,
            }),
            ..Default::default()
        });
        db.photos.push(Arc::clone(&photo));
        db.photo_albums[0].members.push(Arc::clone(&photo));
        let mut detached = rpodlib::PhotoAlbum::new("detached");
        detached.members.push(photo);
        let mut info = rpodlib::FlatSysInfo::from_bytes(b"ModelNumStr: MA623\nTestKey: queued\n");
        let mut queue = rpodlib::PhotoDbSysInfoQueue::default();
        queue.set(Some(&info));
        info.set("TestKey", Some("changed later"));
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_some());
        assert!(queue.is_pending());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        let formats = db
            .file_formats
            .iter()
            .map(|(id, size)| format!("{id}:{size}\n"))
            .collect::<String>();
        assert_eq!(formats.as_bytes(), expected);
        let device = root.join("iPod_Control/Device");
        std::fs::create_dir_all(&device).unwrap();
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        let installed = rpodlib::FlatSysInfo::read(&root).unwrap();
        assert_eq!(installed.get("TestKey"), Some("queued"));
        queue.set(Some(&info));
        let database = root.join("Photos/Photo Database");
        let before = std::fs::read(&database).unwrap();
        std::fs::write(&database, b"corrupt").unwrap();
        assert!(queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .is_err());
        assert!(queue.is_pending());
        assert!(Arc::ptr_eq(&detached.members[0], &db.photos[0]));
        assert_eq!(
            rpodlib::FlatSysInfo::read(&root).unwrap().get("TestKey"),
            Some("queued")
        );
        std::fs::write(&database, &before).unwrap();
        let status = queue
            .write_to_mountpoint(&mut db, std::slice::from_mut(&mut detached))
            .unwrap();
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        assert_eq!(
            rpodlib::FlatSysInfo::read(&root).unwrap().get("TestKey"),
            Some("changed later")
        );
        assert_eq!(db.try_add_album(detached, -1).unwrap(), 1);
        let status = queue.write_to_mountpoint(&mut db, &mut []).unwrap();
        assert!(matches!(
            status.database,
            rpodlib::PhotoDbWriteStatus::Complete
        ));
        assert!(status.sysinfo_error.is_none() && !queue.is_pending());
        let loaded = rpodlib::PhotoDb::parse_from_mountpoint(&root).unwrap();
        assert_eq!(loaded.byte_order, order);
        assert!(Arc::ptr_eq(
            &loaded.photo_albums[1].members[0],
            &loaded.photos[0]
        ));
        std::fs::remove_file(device.join("SysInfo")).unwrap();
        std::fs::remove_dir(device).unwrap();
        std::fs::remove_dir(root.join("iPod_Control")).unwrap();
        std::fs::remove_file(database).unwrap();
        std::fs::remove_dir(root.join("Photos")).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}

#[test]
fn ipod_preview_selection_and_scaling_match_c() {
    use rpodlib::{IpodThumbItem, Thumb};
    use std::fmt::Write as _;

    let sizes = [(80, 80), (160, 90), (90, 160), (80, 80), (320, 240)];
    let mut input = format!("{}\n", sizes.len());
    let mut items = Vec::new();
    for (width, height) in sizes {
        writeln!(input, "{width} {height}").unwrap();
        items.push(IpodThumbItem {
            width,
            height,
            ..Default::default()
        });
    }
    let thumb = Thumb::Ipod { items, rotation: 0 };
    let bounds = [-1, 0, 40, 79, 80, 81, 90, 129, 160, 241, 400];
    let mut expected = String::new();
    for width in bounds {
        for height in bounds {
            writeln!(input, "{width} {height}").unwrap();
            let p = thumb.ipod_size_plan(width, height).unwrap();
            writeln!(expected, "{},{},{}", p.index, p.width, p.height).unwrap();
        }
    }
    let c = run_oracle("ipod_preview", input.as_bytes());
    assert_eq!(std::str::from_utf8(&c).unwrap().replace('\r', ""), expected);
}

#[test]
fn ithmb_yuv_pixels_match_c() {
    let data: Vec<u8> = (0..32).map(|i| (i * 73 + 19) as u8).collect();
    let caps = DeviceCapabilities::new(IpodGeneration::Touch1);
    let mut format = caps.photo_formats().remove(0);
    format.width = 4;
    format.height = 4;
    let item = rpodlib::IpodThumbItem {
        format_id: format.format_id,
        width: 4,
        height: 4,
        size: 32,
        ..Default::default()
    };
    for (mode, formats) in [
        ("decode_uyvy", [ThumbFormat::UyvyLe, ThumbFormat::UyvyBe]),
        ("decode_i420", [ThumbFormat::I420Le, ThumbFormat::I420Be]),
    ] {
        let expected = run_oracle(mode, &data);
        for encoding in formats {
            format.format = encoding;
            let image = item.image_item(&format).unwrap();
            assert_eq!(image.decode_ithmb(&data).unwrap().pixels, expected);
        }
    }
}
