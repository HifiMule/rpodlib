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

/// Query capacity and free space of one numbered music directory
/// (`iPod_Control/Music/F<index>`) on a mounted device, in the spirit of
/// libgpod's per-directory storage accounting. `index` is zero-based and
/// must be below [`crate::paths::musicdirs_number_by_mountpoint`].
pub fn music_dir_storage_info(
    mountpoint: impl AsRef<Path>,
    index: usize,
) -> std::io::Result<StorageInfo> {
    let mountpoint = mountpoint.as_ref();
    let music_dir = crate::paths::get_music_dir(mountpoint).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "music directory not found on mountpoint",
        )
    })?;
    if index >= crate::paths::musicdirs_number_by_mountpoint(mountpoint) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("music directory F{index:02} does not exist"),
        ));
    }
    storage_info(music_dir.join(format!("F{index:02}")))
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

    #[test]
    fn music_dir_storage_info_rejects_missing_music_dir_and_bad_index() {
        let root = std::env::temp_dir();
        assert!(music_dir_storage_info(&root, 0).is_err());

        let device = std::env::temp_dir().join(format!("rpodlib-storage-{}", std::process::id()));
        let music = device.join("iPod_Control").join("Music");
        std::fs::create_dir_all(music.join("F00")).unwrap();
        let info = music_dir_storage_info(&device, 0).unwrap();
        assert!(info.capacity > 0);
        assert!(music_dir_storage_info(&device, 1).is_err());
        let _ = std::fs::remove_dir_all(&device);
    }
}
