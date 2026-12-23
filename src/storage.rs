//! Filesystem capacity for a mounted device.

use std::path::Path;

/// Capacity and free bytes as reported by the host filesystem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StorageInfo {
    pub capacity: u64,
    pub free: u64,
}

/// Query the filesystem containing `mountpoint`, matching libgpod's
/// `itdb_device_get_storage_info` platform-specific free-space semantics.
#[cfg(unix)]
pub fn storage_info(mountpoint: impl AsRef<Path>) -> std::io::Result<StorageInfo> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(mountpoint.as_ref().as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL terminated and info points to writable statvfs storage.
    if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized the output structure.
    let info = unsafe { info.assume_init() };
    let block_size = if info.f_frsize > 0 {
        info.f_frsize
    } else {
        info.f_bsize
    } as u64;
    Ok(StorageInfo {
        capacity: (info.f_blocks as u64).saturating_mul(block_size),
        free: (info.f_bfree as u64).saturating_mul(block_size),
    })
}

#[cfg(windows)]
pub fn storage_info(mountpoint: impl AsRef<Path>) -> std::io::Result<StorageInfo> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            path: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let mut path: Vec<u16> = mountpoint.as_ref().as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path contains NUL",
        ));
    }
    path.push(0);
    let (mut free, mut capacity) = (0, 0);
    // SAFETY: path is NUL terminated; both output pointers are valid and the optional third is null.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            &mut capacity,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(StorageInfo { capacity, free })
}

#[cfg(not(any(unix, windows)))]
pub fn storage_info(_mountpoint: impl AsRef<Path>) -> std::io::Result<StorageInfo> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "filesystem capacity is unsupported",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_existing_filesystem_and_rejects_missing_path() {
        let root = std::env::temp_dir();
        let info = storage_info(&root).unwrap();
        assert!(info.capacity > 0);
        assert!(info.free <= info.capacity);
        assert!(storage_info(
            root.join(format!("rpodlib-missing-storage-{}", std::process::id()))
                .join("missing")
        )
        .is_err());
    }
}
