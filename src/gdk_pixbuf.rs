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

//! Narrow GdkPixbuf decoding and scaling bridge.
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, OnceLock};

use crate::image::{thumbnail_scale_plan, OwnedThumbnailPixels, PixelLayout};
use crate::{ArtworkFormat, ErrorKind, Result};

type Ptr = *mut c_void;
type FileLoad = unsafe extern "C" fn(*const c_char, *mut Ptr) -> Ptr;
type FileAtSize = unsafe extern "C" fn(*const c_char, c_int, c_int, *mut Ptr) -> Ptr;
type LoaderSetSize = unsafe extern "C" fn(Ptr, c_int, c_int);
type LoaderNew = unsafe extern "C" fn() -> Ptr;
type LoaderWrite = unsafe extern "C" fn(Ptr, *const u8, usize, *mut Ptr) -> c_int;
type LoaderClose = unsafe extern "C" fn(Ptr, *mut Ptr) -> c_int;
type GetObject = unsafe extern "C" fn(Ptr) -> Ptr;
type GetInt = unsafe extern "C" fn(Ptr) -> c_int;
type GetSize = unsafe extern "C" fn(Ptr) -> usize;
type GetPixels = unsafe extern "C" fn(Ptr) -> *const u8;
type GetOption = unsafe extern "C" fn(Ptr, *const c_char) -> *const c_char;
type Rotate = unsafe extern "C" fn(Ptr, c_int) -> Ptr;
type ScaleSimple = unsafe extern "C" fn(Ptr, c_int, c_int, c_int) -> Ptr;
type PixbufFromData = unsafe extern "C" fn(
    *const u8,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    Option<unsafe extern "C" fn(*mut u8, Ptr)>,
    Ptr,
) -> Ptr;
type PixbufNew = unsafe extern "C" fn(c_int, c_int, c_int, c_int, c_int) -> Ptr;
type Fill = unsafe extern "C" fn(Ptr, u32);
type Scale = unsafe extern "C" fn(Ptr, Ptr, c_int, c_int, c_int, c_int, f64, f64, f64, f64, c_int);
type Unref = unsafe extern "C" fn(Ptr);

fn image_error(error: impl std::fmt::Display) -> crate::Error {
    crate::Error::parse(ErrorKind::Image, error.to_string())
}

fn load_process_library(path: &Path) -> Result<Arc<libloading::Library>> {
    // GLib interns static strings and registers types from GdkPixbuf. Those
    // references can outlive a processor, so keep its libraries loaded.
    static LIBRARIES: OnceLock<Mutex<HashMap<PathBuf, Arc<libloading::Library>>>> = OnceLock::new();
    let mut libraries = LIBRARIES
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| image_error("unable to lock GdkPixbuf library cache"))?;
    if let Some(library) = libraries.get(path) {
        return Ok(Arc::clone(library));
    }
    let library = Arc::new(crate::glib_collation::load_trusted_library(path).map_err(image_error)?);
    libraries.insert(path.to_owned(), Arc::clone(&library));
    Ok(library)
}

/// Decodes and transforms images with the same GdkPixbuf operations used by
/// libgpod. Both library paths must identify trusted, ABI-compatible libraries.
pub struct GdkThumbnailProcessor {
    _gdk: Arc<libloading::Library>,
    _gobject: Arc<libloading::Library>,
    loader_new: LoaderNew,
    loader_write: LoaderWrite,
    loader_close: LoaderClose,
    loader_get_pixbuf: GetObject,
    get_width: GetInt,
    get_height: GetInt,
    get_channels: GetInt,
    get_stride: GetInt,
    get_byte_length: GetSize,
    get_pixels: GetPixels,
    get_option: GetOption,
    rotate: Rotate,
    scale_simple: ScaleSimple,
    pixbuf_new: PixbufNew,
    fill: Fill,
    scale: Scale,
    unref: Unref,
}

struct Object<'a> {
    ptr: NonNull<c_void>,
    unref: Unref,
    _library: PhantomData<&'a GdkThumbnailProcessor>,
}
impl Drop for Object<'_> {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns one GObject reference and drops it once;
        // the processor and its dynamically loaded library outlive the wrapper.
        unsafe { (self.unref)(self.ptr.as_ptr()) }
    }
}

impl GdkThumbnailProcessor {
    /// Load the GdkPixbuf/GObject pair explicitly configured by the host.
    /// The environment is treated as trusted executable-library configuration.
    pub(crate) fn from_environment() -> Result<Self> {
        let gdk = std::env::var_os("RPODLIB_GDK_PIXBUF_PATH").ok_or_else(|| {
            image_error("RPODLIB_GDK_PIXBUF_PATH is required for pending artwork")
        })?;
        let gobject = std::env::var_os("RPODLIB_GOBJECT_PATH")
            .ok_or_else(|| image_error("RPODLIB_GOBJECT_PATH is required for pending artwork"))?;
        // SAFETY: the two environment variables are explicit trusted runtime
        // configuration and must identify matching GdkPixbuf/GObject libraries.
        unsafe { Self::load(Path::new(&gdk), Path::new(&gobject)) }
    }

    /// Load GdkPixbuf and matching GObject shared libraries by absolute path.
    /// The libraries remain loaded for the lifetime of the process.
    ///
    /// # Safety
    /// Both paths must point to trusted, mutually ABI-compatible GdkPixbuf and
    /// GObject libraries exporting the documented C interfaces.
    pub unsafe fn load(gdk_path: &Path, gobject_path: &Path) -> Result<Self> {
        let gdk = load_process_library(gdk_path)?;
        let gobject = load_process_library(gobject_path)?;
        macro_rules! symbol {
            ($library:expr, $name:literal, $ty:ty) => {{
                // SAFETY: names and C signatures are the documented stable
                // GdkPixbuf/GObject ABI; both handles remain owned by Self.
                *unsafe { $library.get::<$ty>(concat!($name, "\0").as_bytes()) }
                    .map_err(image_error)?
            }};
        }
        Ok(Self {
            loader_new: symbol!(gdk, "gdk_pixbuf_loader_new", LoaderNew),
            loader_write: symbol!(gdk, "gdk_pixbuf_loader_write", LoaderWrite),
            loader_close: symbol!(gdk, "gdk_pixbuf_loader_close", LoaderClose),
            loader_get_pixbuf: symbol!(gdk, "gdk_pixbuf_loader_get_pixbuf", GetObject),
            get_width: symbol!(gdk, "gdk_pixbuf_get_width", GetInt),
            get_height: symbol!(gdk, "gdk_pixbuf_get_height", GetInt),
            get_channels: symbol!(gdk, "gdk_pixbuf_get_n_channels", GetInt),
            get_stride: symbol!(gdk, "gdk_pixbuf_get_rowstride", GetInt),
            get_byte_length: symbol!(gdk, "gdk_pixbuf_get_byte_length", GetSize),
            get_pixels: symbol!(gdk, "gdk_pixbuf_get_pixels", GetPixels),
            get_option: symbol!(gdk, "gdk_pixbuf_get_option", GetOption),
            rotate: symbol!(gdk, "gdk_pixbuf_rotate_simple", Rotate),
            scale_simple: symbol!(gdk, "gdk_pixbuf_scale_simple", ScaleSimple),
            pixbuf_new: symbol!(gdk, "gdk_pixbuf_new", PixbufNew),
            fill: symbol!(gdk, "gdk_pixbuf_fill", Fill),
            scale: symbol!(gdk, "gdk_pixbuf_scale", Scale),
            unref: symbol!(gobject, "g_object_unref", Unref),
            _gdk: gdk,
            _gobject: gobject,
        })
    }

    fn owned(&self, pointer: Ptr) -> Result<Object<'_>> {
        Ok(Object {
            ptr: NonNull::new(pointer).ok_or_else(|| image_error("GdkPixbuf operation failed"))?,
            unref: self.unref,
            _library: PhantomData,
        })
    }

    pub(crate) fn preview_encoded(
        &self,
        thumb: &crate::Thumb,
        size: Option<(i32, i32)>,
        rgb_only: bool,
        max_rgb_bytes: Option<usize>,
    ) -> Result<OwnedThumbnailPixels> {
        let object = match thumb {
            crate::Thumb::File { filename, .. } => self.load_file(filename, size)?,
            crate::Thumb::Memory { data, .. } => {
                let (loader, original) = self.load_encoded(data, size)?;
                return self.copy_pixels(&loader, original, rgb_only, max_rgb_bytes);
            }
            crate::Thumb::Pixbuf { .. } | crate::Thumb::Ipod { .. } => {
                return Err(image_error("expected encoded thumbnail"))
            }
        };
        self.copy_pixels(&object, object.ptr, rgb_only, max_rgb_bytes)
    }

    /// Copy the active RGB or RGBA bytes from a borrowed GdkPixbuf.
    ///
    /// # Safety
    /// `pixbuf` must be a live GObject from the configured library pair.
    /// If it is a GdkPixbuf, its pixels must remain readable and stable.
    pub(crate) unsafe fn snapshot_pixbuf(&self, pixbuf: NonNull<c_void>) -> Result<crate::Thumb> {
        // SAFETY: the caller supplies a live GType instance from the matching
        // library pair. These signatures are the GdkPixbuf and GObject ABI.
        let is_pixbuf = unsafe {
            let pixbuf_type = self
                ._gdk
                .get::<unsafe extern "C" fn() -> usize>(b"gdk_pixbuf_get_type\0")
                .map_err(image_error)?;
            let is_a = self
                ._gobject
                .get::<unsafe extern "C" fn(Ptr, usize) -> c_int>(b"g_type_check_instance_is_a\0")
                .map_err(image_error)?;
            is_a(pixbuf.as_ptr(), pixbuf_type()) != 0
        };
        if !is_pixbuf {
            return Err(image_error("expected a GdkPixbuf"));
        }
        // SAFETY: the configured GObject library owns the live input object.
        // g_object_ref increments its reference count for the temporary owner.
        let owner = self.owned(unsafe {
            let object_ref = self
                ._gobject
                .get::<GetObject>(b"g_object_ref\0")
                .map_err(image_error)?;
            object_ref(pixbuf.as_ptr())
        })?;
        let pixels = self.copy_pixels(&owner, owner.ptr, false, None)?;
        // SAFETY: owner retains a live pixbuf and stride was validated above.
        let stride = unsafe { (self.get_stride)(owner.ptr.as_ptr()) } as usize;
        let size = stride
            .checked_mul(pixels.height)
            .ok_or_else(|| image_error("pixbuf size overflow"))?;
        let rotation = self.exif_rotation(&owner, owner.ptr);
        crate::Thumb::new_from_pixels_with_metadata(pixels, size, rotation)
    }

    /// Scale validated packed source pixels using GdkPixbuf's bilinear filter.
    pub(crate) fn scale_pixbuf(
        &self,
        pixels: &OwnedThumbnailPixels,
        width: i32,
        height: i32,
    ) -> Result<OwnedThumbnailPixels> {
        self.scale_pixbuf_with_layout(pixels, width, height, false, None)
    }

    pub(crate) fn scale_pixbuf_rgb(
        &self,
        pixels: &OwnedThumbnailPixels,
        width: i32,
        height: i32,
        max_rgb_bytes: Option<usize>,
    ) -> Result<OwnedThumbnailPixels> {
        self.scale_pixbuf_with_layout(pixels, width, height, true, max_rgb_bytes)
    }

    fn scale_pixbuf_with_layout(
        &self,
        pixels: &OwnedThumbnailPixels,
        width: i32,
        height: i32,
        rgb_only: bool,
        max_rgb_bytes: Option<usize>,
    ) -> Result<OwnedThumbnailPixels> {
        let source = self.borrow_pixels(pixels)?;
        // SAFETY: the source is live, both target dimensions are validated,
        // and interpolation mode 2 is GDK_INTERP_BILINEAR.
        let scaled =
            self.owned(unsafe { (self.scale_simple)(source.ptr.as_ptr(), width, height, 2) })?;
        self.copy_pixels(&scaled, scaled.ptr, rgb_only, max_rgb_bytes)
    }

    fn borrow_pixels<'a>(&'a self, pixels: &'a OwnedThumbnailPixels) -> Result<Object<'a>> {
        let source_width = i32::try_from(pixels.width)
            .map_err(|_| image_error("pixbuf source width exceeds GdkPixbuf limits"))?;
        let source_height = i32::try_from(pixels.height)
            .map_err(|_| image_error("pixbuf source height exceeds GdkPixbuf limits"))?;
        let has_alpha = pixels.layout == PixelLayout::Rgba;
        let stride = source_width
            .checked_mul(if has_alpha { 4 } else { 3 })
            .ok_or_else(|| image_error("pixbuf source stride exceeds GdkPixbuf limits"))?;
        if stride <= 0
            || source_height <= 0
            || (stride as usize).checked_mul(source_height as usize) != Some(pixels.pixels.len())
        {
            return Err(image_error("invalid packed pixbuf source"));
        }
        // SAFETY: the source pixels are validated packed RGB(A) and outlive
        // both local GdkPixbuf objects. The source is only read and no destroy
        // callback is installed, so GdkPixbuf never frees the Rust buffer.
        self.owned(unsafe {
            let create = self
                ._gdk
                .get::<PixbufFromData>(b"gdk_pixbuf_new_from_data\0")
                .map_err(image_error)?;
            create(
                pixels.pixels.as_ptr(),
                0,
                i32::from(has_alpha),
                8,
                source_width,
                source_height,
                stride,
                None,
                ptr::null_mut(),
            )
        })
    }

    fn load_file(&self, path: &Path, size: Option<(i32, i32)>) -> Result<Object<'_>> {
        #[cfg(unix)]
        let bytes = {
            use std::os::unix::ffi::OsStrExt;
            path.as_os_str().as_bytes()
        };
        #[cfg(not(unix))]
        let bytes = path
            .to_str()
            .ok_or_else(|| image_error("invalid image path"))?
            .as_bytes();
        let name = std::ffi::CString::new(bytes).map_err(image_error)?;
        // SAFETY: these symbols have the GdkPixbuf C signatures below. The
        // path lives through the call, and a successful result is owned.
        let pointer = unsafe {
            if let Some((width, height)) = size {
                let load = if cfg!(windows) {
                    self._gdk
                        .get::<FileAtSize>(b"gdk_pixbuf_new_from_file_at_size_utf8\0")
                        .or_else(|_| self._gdk.get(b"gdk_pixbuf_new_from_file_at_size\0"))
                } else {
                    self._gdk.get(b"gdk_pixbuf_new_from_file_at_size\0")
                }
                .map_err(image_error)?;
                load(name.as_ptr(), width, height, ptr::null_mut())
            } else {
                let load = if cfg!(windows) {
                    self._gdk
                        .get::<FileLoad>(b"gdk_pixbuf_new_from_file_utf8\0")
                        .or_else(|_| self._gdk.get(b"gdk_pixbuf_new_from_file\0"))
                } else {
                    self._gdk.get(b"gdk_pixbuf_new_from_file\0")
                }
                .map_err(image_error)?;
                load(name.as_ptr(), ptr::null_mut())
            }
        };
        self.owned(pointer)
    }

    fn load_encoded(
        &self,
        encoded: &[u8],
        size: Option<(i32, i32)>,
    ) -> Result<(Object<'_>, NonNull<c_void>)> {
        // SAFETY: constructors have no arguments; owned() checks for null and
        // ensures each resulting GObject reference is released exactly once.
        let loader = self.owned(unsafe { (self.loader_new)() })?;
        if let Some((w, h)) = size {
            // SAFETY: a live loader, positive bounds and the GdkPixbuf C ABI.
            unsafe {
                let set_size = self
                    ._gdk
                    .get::<LoaderSetSize>(b"gdk_pixbuf_loader_set_size\0")
                    .map_err(image_error)?;
                set_size(loader.ptr.as_ptr(), w, h);
            }
        }
        // SAFETY: encoded is a valid borrowed slice, the loader remains alive,
        // and a null GError** requests status-only error handling.
        let written = unsafe {
            (self.loader_write)(
                loader.ptr.as_ptr(),
                encoded.as_ptr(),
                encoded.len(),
                ptr::null_mut(),
            )
        };
        // SAFETY: close the live loader once even if the decoder rejected the input.
        let closed = unsafe { (self.loader_close)(loader.ptr.as_ptr(), ptr::null_mut()) };
        if written == 0 || closed == 0 {
            return Err(image_error("unable to decode thumbnail image"));
        }
        // SAFETY: the loader is valid and owns the returned pixbuf until it is dropped.
        let original = NonNull::new(unsafe { (self.loader_get_pixbuf)(loader.ptr.as_ptr()) })
            .ok_or_else(|| image_error("image decoder returned no pixels"))?;
        Ok((loader, original))
    }

    /// Decode an image and apply libgpod's EXIF/right-angle rotation and
    /// bilinear fit or center crop for the specified artwork format.
    pub fn decode_and_transform(
        &self,
        encoded: &[u8],
        rotation: u32,
        format: &ArtworkFormat,
    ) -> Result<OwnedThumbnailPixels> {
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(image_error("rotation must be 0, 90, 180 or 270"));
        }
        let (loader, original) = self.load_encoded(encoded, None)?;
        let angle = if rotation == 0 {
            self.exif_rotation(&loader, original)
        } else {
            rotation
        };
        self.transform_pixbuf(&loader, original, angle, format)
    }

    /// Transform any pending thumbnail for a device format.
    pub(crate) fn transform_thumb(
        &self,
        thumb: &crate::Thumb,
        format: &ArtworkFormat,
    ) -> Result<OwnedThumbnailPixels> {
        match thumb {
            crate::Thumb::File { filename, rotation } => {
                self.decode_and_transform(&std::fs::read(filename)?, *rotation, format)
            }
            crate::Thumb::Memory { data, rotation } => {
                self.decode_and_transform(data, *rotation, format)
            }
            crate::Thumb::Pixbuf { pixels, rotation } => {
                if !matches!(rotation, 0 | 90 | 180 | 270) {
                    return Err(image_error("rotation must be 0, 90, 180 or 270"));
                }
                let source = self.borrow_pixels(&pixels.image)?;
                let angle = if *rotation == 0 {
                    pixels.exif_rotation
                } else {
                    *rotation
                };
                self.transform_pixbuf(&source, source.ptr, angle, format)
            }
            crate::Thumb::Ipod { .. } => Err(image_error("on-iPod thumbnails are already encoded")),
        }
    }

    fn exif_rotation(&self, _owner: &Object<'_>, source: NonNull<c_void>) -> u32 {
        // SAFETY: the owner keeps the source live, and Gdk returns a borrowed
        // NUL-terminated option string or null.
        let orientation = unsafe { (self.get_option)(source.as_ptr(), c"orientation".as_ptr()) };
        if orientation.is_null() {
            return 0;
        }
        // SAFETY: GdkPixbuf guarantees that the option is NUL terminated.
        match unsafe { CStr::from_ptr(orientation) }.to_bytes().first() {
            Some(b'3') => 180,
            Some(b'6') => 270,
            Some(b'8') => 90,
            _ => 0,
        }
    }

    fn transform_pixbuf(
        &self,
        _owner: &Object<'_>,
        original: NonNull<c_void>,
        angle: u32,
        format: &ArtworkFormat,
    ) -> Result<OwnedThumbnailPixels> {
        let rotated = if angle == 0 {
            None
        } else {
            // SAFETY: original is live, and angle is a valid GdkPixbufRotation.
            Some(self.owned(unsafe { (self.rotate)(original.as_ptr(), angle as c_int) })?)
        };
        let source = rotated
            .as_ref()
            .map_or(original.as_ptr(), |value| value.ptr.as_ptr());
        // SAFETY: source is either the loader-owned pixbuf or the owned rotated
        // pixbuf; both remain live for all subsequent reads.
        let (width, height, channels) = unsafe {
            (
                (self.get_width)(source),
                (self.get_height)(source),
                (self.get_channels)(source),
            )
        };
        if width <= 0 || height <= 0 || !matches!(channels, 3 | 4) {
            return Err(image_error("unsupported decoded pixel layout"));
        }
        let target_width =
            u32::try_from(format.width).map_err(|_| image_error("invalid target width"))?;
        let target_height =
            u32::try_from(format.height).map_err(|_| image_error("invalid target height"))?;
        let plan = thumbnail_scale_plan(
            width as u32,
            height as u32,
            target_width,
            target_height,
            format.crop,
        )?;
        let scaled = if format.crop {
            // SAFETY: dimensions are validated by thumbnail_scale_plan, and
            // colorspace=RGB, bits=8 and alpha match the decoded source.
            let output = self.owned(unsafe {
                (self.pixbuf_new)(
                    0,
                    i32::from(channels == 4),
                    8,
                    plan.width as i32,
                    plan.height as i32,
                )
            })?;
            // SAFETY: source and destination are live, dimensions fit the
            // destination, and the interpolation enum 2 is bilinear.
            unsafe {
                (self.fill)(output.ptr.as_ptr(), 0xffff_ffff);
                (self.scale)(
                    source,
                    output.ptr.as_ptr(),
                    0,
                    0,
                    plan.width as i32,
                    plan.height as i32,
                    f64::from(plan.offset_x),
                    f64::from(plan.offset_y),
                    plan.scale_x,
                    plan.scale_y,
                    2,
                );
            }
            output
        } else {
            // SAFETY: source is live, output dimensions are valid, and 2 is
            // GDK_INTERP_BILINEAR. owned() validates and owns the returned ref.
            self.owned(unsafe {
                (self.scale_simple)(source, plan.width as i32, plan.height as i32, 2)
            })?
        };
        self.copy_pixels(&scaled, scaled.ptr, false, None)
    }

    fn copy_pixels(
        &self,
        _owner: &Object<'_>,
        source: NonNull<c_void>,
        rgb_only: bool,
        max_rgb_bytes: Option<usize>,
    ) -> Result<OwnedThumbnailPixels> {
        // SAFETY: the loader or pixbuf owner remains alive until the copy completes.
        let (width, height, channels) = unsafe {
            (
                (self.get_width)(source.as_ptr()),
                (self.get_height)(source.as_ptr()),
                (self.get_channels)(source.as_ptr()),
            )
        };
        if width <= 0 || height <= 0 || !matches!(channels, 3 | 4) {
            return Err(image_error("invalid preview dimensions or channels"));
        }
        let (width, height) = (width as usize, height as usize);
        let scaled_ptr = source.as_ptr();
        // SAFETY: the caller retains a live pixbuf and getters only borrow it.
        let (stride, byte_len, pixels) = unsafe {
            (
                (self.get_stride)(scaled_ptr),
                (self.get_byte_length)(scaled_ptr),
                (self.get_pixels)(scaled_ptr),
            )
        };
        let row_len = width
            .checked_mul(channels as usize)
            .ok_or_else(|| image_error("thumbnail row overflow"))?;
        let stride =
            usize::try_from(stride).map_err(|_| image_error("invalid thumbnail stride"))?;
        let required = (height - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(row_len))
            .ok_or_else(|| image_error("thumbnail length overflow"))?;
        if pixels.is_null()
            || stride < row_len
            || required > byte_len
            || required > isize::MAX as usize
        {
            return Err(image_error("invalid GdkPixbuf pixel buffer"));
        }
        let strip_alpha = rgb_only && channels == 4;
        let output_row = if strip_alpha { width * 3 } else { row_len };
        let output_len = output_row
            .checked_mul(height)
            .ok_or_else(|| image_error("thumbnail size overflow"))?;
        if max_rgb_bytes.is_some_and(|max| output_len > max) {
            return Err(image_error("thumbnail exceeds batch RGB byte budget"));
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(output_len)
            .map_err(|_| image_error("unable to allocate thumbnail"))?;
        for row in 0..height {
            // SAFETY: byte_len and stride checks above bound each active row;
            // the source pixbuf stays alive while the row is copied.
            let bytes = unsafe { std::slice::from_raw_parts(pixels.add(row * stride), row_len) };
            if strip_alpha {
                for pixel in bytes.chunks_exact(4) {
                    output.extend_from_slice(&pixel[..3]);
                }
            } else {
                output.extend_from_slice(bytes);
            }
        }
        Ok(OwnedThumbnailPixels {
            pixels: output,
            width,
            height,
            layout: if channels == 4 && !strip_alpha {
                PixelLayout::Rgba
            } else {
                PixelLayout::Rgb
            },
        })
    }
}
