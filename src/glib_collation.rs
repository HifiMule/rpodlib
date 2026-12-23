//! Narrow, dynamically loaded GLib collation boundary.

use std::ffi::CString;
use std::path::Path;

type Collate = unsafe extern "C" fn(*const std::ffi::c_char, *const std::ffi::c_char) -> i32;

pub(crate) struct GlibCollator {
    // The library must outlive the copied function pointer.
    _library: libloading::Library,
    collate: Collate,
}

pub(crate) fn load_trusted_library(path: &Path) -> Result<libloading::Library, String> {
    if !path.is_absolute() {
        return Err("library path must be absolute".into());
    }
    // SAFETY: this explicitly loads the caller-configured trusted GLib
    // library. The handle is retained for the function pointer's lifetime.
    #[cfg(not(windows))]
    let library = unsafe { libloading::Library::new(path) }.map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let library: libloading::Library = {
        use libloading::os::windows::{
            Library, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
        };
        // SAFETY: the absolute path identifies the trusted library and
        // its dependency search includes only its directory and safe defaults.
        unsafe {
            Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        }
        .map_err(|e| e.to_string())?
        .into()
    };
    Ok(library)
}

impl GlibCollator {
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        let library = load_trusted_library(path)?;
        // SAFETY: GLib's public g_utf8_collate symbol has this C ABI and
        // signature. The symbol is copied only while the library remains held.
        let collate =
            *unsafe { library.get::<Collate>(b"g_utf8_collate\0") }.map_err(|e| e.to_string())?;
        Ok(Self {
            _library: library,
            collate,
        })
    }

    pub(crate) fn compare(&self, left: &str, right: &str) -> std::cmp::Ordering {
        fn c_text(value: &str) -> CString {
            let prefix = value.split('\0').next().unwrap_or("");
            CString::new(prefix).expect("prefix cannot contain a NUL byte")
        }
        let left = c_text(left);
        let right = c_text(right);
        // SAFETY: both pointers are valid NUL-terminated UTF-8 strings for the
        // duration of the call, and the library remains loaded in self.
        let value = unsafe { (self.collate)(left.as_ptr(), right.as_ptr()) };
        value.cmp(&0)
    }
}
