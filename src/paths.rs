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

use std::fs;
use std::path::{Path, PathBuf};

/// Convert a filesystem-style path to libgpod's iTunesDB path form.
///
/// Mirrors `itdb_filename_fs2ipod()`: both `/` and the platform separator
/// become `:`, so Unix-style paths convert correctly on Windows too.
pub fn filename_fs_to_ipod(filename: &str) -> String {
    #[cfg(windows)]
    {
        filename.replace(['/', '\\'], ":")
    }
    #[cfg(not(windows))]
    {
        filename.replace('/', ":")
    }
}

/// Convert libgpod's iTunesDB path form to a filesystem-style path.
///
/// Mirrors `itdb_filename_ipod2fs()`: `:` becomes `/`, which every supported
/// platform's filesystem API accepts as a separator.
pub fn filename_ipod_to_fs(ipod_file: &str) -> String {
    ipod_file.replace(':', "/")
}

/// Resolve a path component-by-component using libgpod's case-repair behavior.
///
/// Exact matches are preferred. When an exact path does not exist, the current
/// directory is scanned for a case-insensitive component match.
pub fn resolve_path<I, S>(root: impl AsRef<Path>, components: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut good_path = root.as_ref().to_path_buf();

    for component in components {
        let component = component.as_ref();
        if component.is_empty() {
            continue;
        }

        let test_path = good_path.join(component);
        if test_path.exists() {
            good_path = test_path;
            continue;
        }

        let matching_component = find_case_insensitive_component(&good_path, component)?;
        good_path.push(matching_component);
        if !good_path.exists() {
            return None;
        }
    }

    good_path.exists().then_some(good_path)
}

pub fn get_path(dir: impl AsRef<Path>, file: &str) -> Option<PathBuf> {
    resolve_path(dir, [file])
}

pub fn get_control_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    let mountpoint = mountpoint.as_ref();
    [
        &["iTunes_Control"][..],
        &["iPod_Control"][..],
        &["iTunes", "iTunes_Control"][..],
    ]
    .into_iter()
    .find_map(|components| resolve_path(mountpoint, components))
}

pub fn get_itunes_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_dir(mountpoint, "iTunes")
}

pub fn get_music_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_dir(mountpoint, "Music")
}

pub fn get_device_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_dir(mountpoint, "Device")
}

pub fn get_artwork_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_dir(mountpoint, "Artwork")
}

pub fn get_photos_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    resolve_path(mountpoint, ["Photos"])
}

pub fn get_photos_thumb_dir(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_photos_dir(mountpoint).and_then(|photos_dir| get_path(photos_dir, "Thumbs"))
}

pub fn get_itunesdb_path(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_itunes_dir(mountpoint).and_then(|itunes_dir| {
        get_path(&itunes_dir, "iTunesCDB").or_else(|| get_path(itunes_dir, "iTunesDB"))
    })
}

pub fn get_itunescdb_path(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_itunes_dir(mountpoint).and_then(|itunes_dir| get_path(itunes_dir, "iTunesCDB"))
}

pub fn get_itunessd_path(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_itunes_dir(mountpoint).and_then(|itunes_dir| get_path(itunes_dir, "iTunesSD"))
}

pub fn get_artworkdb_path(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_artwork_dir(mountpoint).and_then(|artwork_dir| get_path(artwork_dir, "ArtworkDB"))
}

pub fn get_photodb_path(mountpoint: impl AsRef<Path>) -> Option<PathBuf> {
    get_photos_dir(mountpoint).and_then(|photos_dir| get_path(photos_dir, "Photo Database"))
}

/// Count consecutive `Fnn` entries below `iPod_Control/Music`.
pub fn musicdirs_number_by_mountpoint(mountpoint: impl AsRef<Path>) -> usize {
    let Some(music_dir) = get_music_dir(mountpoint) else {
        return 0;
    };

    (0..)
        .take_while(|dir_num| {
            let dir_name = format!("F{dir_num:02}");
            get_path(&music_dir, &dir_name).is_some()
        })
        .count()
}

fn get_dir(mountpoint: impl AsRef<Path>, dir: &str) -> Option<PathBuf> {
    get_control_dir(mountpoint).and_then(|control_dir| resolve_path(control_dir, [dir]))
}

fn find_case_insensitive_component(dir: &Path, component: &str) -> Option<String> {
    let component_key = component.to_lowercase();

    for entry in fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else {
            continue;
        };
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.to_lowercase() == component_key {
            return Some(file_name.to_owned());
        }
    }

    None
}

// ---------------------------------------------------------------------------
// DeviceFs-generic path helpers (for AFC / iPhone)
// ---------------------------------------------------------------------------

use crate::device_fs::DeviceFs;

/// Join a device path with a component using `/` separator.
fn fs_join(base: &str, component: &str) -> String {
    if base.is_empty() || base == "/" {
        format!("/{component}")
    } else {
        format!("{base}/{component}")
    }
}

/// Resolve a path component-by-component against a [`DeviceFs`] using
/// libgpod's case-repair behavior.
///
/// Exact matches are preferred. When an exact path does not exist, the
/// current directory is scanned for a case-insensitive component match.
/// Returns the resolved absolute device path, or `None` if not found.
pub fn resolve_path_fs<I, S>(fs: &dyn DeviceFs, root: &str, components: I) -> Option<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut good_path = root.to_string();

    for component in components {
        let component = component.as_ref();
        if component.is_empty() {
            continue;
        }

        let test_path = fs_join(&good_path, component);
        if fs.exists(&test_path) {
            good_path = test_path;
            continue;
        }

        // Case-insensitive repair: list the current directory and find a match.
        let matching = find_case_insensitive_component_fs(fs, &good_path, component)?;
        good_path = fs_join(&good_path, &matching);
        if !fs.exists(&good_path) {
            return None;
        }
    }

    fs.exists(&good_path).then_some(good_path)
}

/// Find a case-insensitive match for `component` in directory `dir` on a
/// [`DeviceFs`].
fn find_case_insensitive_component_fs(
    fs: &dyn DeviceFs,
    dir: &str,
    component: &str,
) -> Option<String> {
    let key = component.to_lowercase();
    let entries = fs.list_dir(dir).ok()?;
    for entry in entries {
        if entry.to_lowercase() == key {
            return Some(entry);
        }
    }
    None
}

/// Get a single file/dir path under `dir` on a [`DeviceFs`], with case repair.
pub fn get_path_fs(fs: &dyn DeviceFs, dir: &str, file: &str) -> Option<String> {
    resolve_path_fs(fs, dir, [file])
}

/// Find the control directory (`iTunes_Control` / `iPod_Control` /
/// `iTunes/iTunes_Control`) on a [`DeviceFs`], in libgpod priority order.
pub fn get_control_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    for components in [
        &["iTunes_Control"][..],
        &["iPod_Control"][..],
        &["iTunes", "iTunes_Control"][..],
    ] {
        if let Some(p) = resolve_path_fs(fs, mountpoint, components) {
            return Some(p);
        }
    }
    None
}

fn get_dir_fs(fs: &dyn DeviceFs, mountpoint: &str, dir: &str) -> Option<String> {
    let control = get_control_dir_fs(fs, mountpoint)?;
    resolve_path_fs(fs, &control, [dir])
}

/// Get the `iTunes` directory on a [`DeviceFs`].
pub fn get_itunes_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_dir_fs(fs, mountpoint, "iTunes")
}

/// Get the `Music` directory on a [`DeviceFs`].
pub fn get_music_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_dir_fs(fs, mountpoint, "Music")
}

/// Get the `Device` directory on a [`DeviceFs`].
pub fn get_device_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_dir_fs(fs, mountpoint, "Device")
}

/// Get the `Artwork` directory on a [`DeviceFs`].
pub fn get_artwork_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_dir_fs(fs, mountpoint, "Artwork")
}

/// Get the `Photos` directory on a [`DeviceFs`].
pub fn get_photos_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    resolve_path_fs(fs, mountpoint, ["Photos"])
}

/// Get the `Photos/Thumbs` directory on a [`DeviceFs`].
pub fn get_photos_thumb_dir_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_photos_dir_fs(fs, mountpoint).and_then(|p| get_path_fs(fs, &p, "Thumbs"))
}

/// Get the iTunesDB/iTunesCDB path on a [`DeviceFs`]. Prefers `iTunesCDB`.
pub fn get_itunesdb_path_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_itunes_dir_fs(fs, mountpoint).and_then(|dir| {
        get_path_fs(fs, &dir, "iTunesCDB").or_else(|| get_path_fs(fs, &dir, "iTunesDB"))
    })
}

/// Get the `iTunesCDB` path on a [`DeviceFs`].
pub fn get_itunescdb_path_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_itunes_dir_fs(fs, mountpoint).and_then(|dir| get_path_fs(fs, &dir, "iTunesCDB"))
}

/// Get the `iTunesSD` path on a [`DeviceFs`].
pub fn get_itunessd_path_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_itunes_dir_fs(fs, mountpoint).and_then(|dir| get_path_fs(fs, &dir, "iTunesSD"))
}

/// Get the `ArtworkDB` path on a [`DeviceFs`].
pub fn get_artworkdb_path_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_artwork_dir_fs(fs, mountpoint).and_then(|dir| get_path_fs(fs, &dir, "ArtworkDB"))
}

/// Get the `Photo Database` path on a [`DeviceFs`].
pub fn get_photodb_path_fs(fs: &dyn DeviceFs, mountpoint: &str) -> Option<String> {
    get_photos_dir_fs(fs, mountpoint).and_then(|dir| get_path_fs(fs, &dir, "Photo Database"))
}

/// Count consecutive `Fnn` entries below the Music directory on a [`DeviceFs`].
pub fn musicdirs_number_fs(fs: &dyn DeviceFs, mountpoint: &str) -> usize {
    let Some(music_dir) = get_music_dir_fs(fs, mountpoint) else {
        return 0;
    };
    (0..)
        .take_while(|n| {
            let name = format!("F{n:02}");
            get_path_fs(fs, &music_dir, &name).is_some()
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::{
        filename_fs_to_ipod, filename_ipod_to_fs, get_artworkdb_path, get_control_dir,
        get_device_dir, get_itunescdb_path, get_itunesdb_path, get_itunessd_path, get_music_dir,
        get_path, get_photodb_path, get_photos_thumb_dir, musicdirs_number_by_mountpoint,
        resolve_path,
    };
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempMount {
        root: PathBuf,
    }

    impl TempMount {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "rpodlib-paths-{}-{unique}-{counter}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            Self { root }
        }

        fn path(&self, components: &[&str]) -> PathBuf {
            components
                .iter()
                .fold(self.root.clone(), |path, component| path.join(component))
        }

        fn mkdir(&self, components: &[&str]) -> PathBuf {
            let path = self.path(components);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn touch(&self, components: &[&str]) -> PathBuf {
            let path = self.path(components);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, b"").unwrap();
            path
        }
    }

    impl Drop for TempMount {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn assert_same_path(left: &Path, right: &Path) {
        assert_eq!(left, right);
    }

    #[test]
    fn filename_conversion_matches_libgpod_colon_format() {
        assert_eq!(
            filename_fs_to_ipod("/iPod_Control/Music/F00/test.MP3"),
            ":iPod_Control:Music:F00:test.MP3"
        );
        assert_eq!(
            filename_ipod_to_fs(":iPod_Control:Music:F00:test.MP3"),
            "/iPod_Control/Music/F00/test.MP3"
        );
    }

    #[test]
    fn resolve_path_uses_libgpod_exact_then_case_repair_order() {
        let mount = TempMount::new();
        let expected = mount.mkdir(&["iPod_Control", "Music", "F00"]);
        let requested = mount.path(&["ipod_control", "music", "f00"]);

        let resolved = resolve_path(&mount.root, ["ipod_control", "music", "f00"]).unwrap();
        let expected = if requested.exists() {
            requested
        } else {
            expected
        };
        assert_same_path(&resolved, &expected);
    }

    #[test]
    fn resolve_path_skips_empty_components_and_requires_existing_root() {
        let mount = TempMount::new();
        assert_eq!(resolve_path(&mount.root, ["", ""]).unwrap(), mount.root);
        assert!(resolve_path(mount.root.join("missing"), ["iPod_Control"]).is_none());
    }

    #[test]
    fn get_path_returns_none_for_missing_files() {
        let mount = TempMount::new();
        mount.mkdir(&["iPod_Control"]);

        assert!(get_path(mount.path(&["iPod_Control"]), "missing").is_none());
    }

    #[test]
    fn control_dir_order_matches_libgpod() {
        let mount = TempMount::new();
        let itunes_control = mount.mkdir(&["iTunes_Control"]);
        mount.mkdir(&["iPod_Control"]);
        mount.mkdir(&["iTunes", "iTunes_Control"]);

        assert_eq!(get_control_dir(&mount.root).unwrap(), itunes_control);
    }

    #[test]
    fn standard_device_paths_follow_libgpod_rules() {
        let mount = TempMount::new();
        mount.mkdir(&["iPod_Control", "iTunes"]);
        mount.mkdir(&["iPod_Control", "Music"]);
        mount.mkdir(&["iPod_Control", "Artwork"]);
        let device_dir = mount.mkdir(&["iPod_Control", "Device"]);
        mount.mkdir(&["Photos", "Thumbs"]);
        let cdb = mount.touch(&["iPod_Control", "iTunes", "iTunesCDB"]);
        mount.touch(&["iPod_Control", "iTunes", "iTunesDB"]);
        let sd = mount.touch(&["iPod_Control", "iTunes", "iTunesSD"]);
        let artworkdb = mount.touch(&["iPod_Control", "Artwork", "ArtworkDB"]);
        let photodb = mount.touch(&["Photos", "Photo Database"]);

        assert_eq!(get_itunesdb_path(&mount.root).unwrap(), cdb);
        assert_eq!(get_itunescdb_path(&mount.root).unwrap(), cdb);
        assert_eq!(get_itunessd_path(&mount.root).unwrap(), sd);
        assert_eq!(get_artworkdb_path(&mount.root).unwrap(), artworkdb);
        assert_eq!(get_photodb_path(&mount.root).unwrap(), photodb);
        assert_eq!(
            get_photos_thumb_dir(&mount.root).unwrap(),
            mount.path(&["Photos", "Thumbs"])
        );
        assert_eq!(get_device_dir(&mount.root).unwrap(), device_dir);
    }

    #[test]
    fn music_dir_uses_control_dir_and_case_repair() {
        let mount = TempMount::new();
        let music_dir = mount.mkdir(&["iPod_Control", "Music"]);

        assert_eq!(get_music_dir(&mount.root).unwrap(), music_dir);
    }

    #[test]
    fn musicdirs_number_counts_consecutive_case_insensitive_entries() {
        let mount = TempMount::new();
        mount.mkdir(&["iPod_Control", "Music", "f00"]);
        mount.mkdir(&["iPod_Control", "Music", "F01"]);
        mount.mkdir(&["iPod_Control", "Music", "F03"]);

        assert_eq!(musicdirs_number_by_mountpoint(&mount.root), 2);
    }

    #[test]
    fn musicdirs_number_is_zero_without_music_dir() {
        let mount = TempMount::new();

        assert_eq!(musicdirs_number_by_mountpoint(&mount.root), 0);
    }

    // -----------------------------------------------------------------------
    // DeviceFs-generic path tests (using LocalFs against temp dirs)
    // -----------------------------------------------------------------------

    mod fs_tests {
        use super::super::*;
        use crate::device_fs::{DeviceFs, LocalFs};
        use std::sync::atomic::{AtomicU64, Ordering};

        static FS_COUNTER: AtomicU64 = AtomicU64::new(0);

        struct TempRoot {
            root: String,
        }

        impl TempRoot {
            fn new() -> Self {
                let n = FS_COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("rpodlib-paths-fs-{}-{n}", std::process::id()));
                std::fs::create_dir_all(&path).unwrap();
                Self {
                    root: path.to_string_lossy().into_owned(),
                }
            }
        }

        impl Drop for TempRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn resolve_path_fs_exact_match() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            std::fs::create_dir_all(format!("{}/iPod_Control/Music", tmp.root)).unwrap();
            let resolved = resolve_path_fs(&fs, &tmp.root, ["iPod_Control", "Music"]).unwrap();
            assert!(resolved.ends_with("iPod_Control/Music"));
        }

        #[test]
        fn resolve_path_fs_case_repair() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            std::fs::create_dir_all(format!("{}/iPod_Control", tmp.root)).unwrap();
            let resolved = resolve_path_fs(&fs, &tmp.root, ["ipod_control"]).unwrap();
            assert!(resolved.to_lowercase().ends_with("ipod_control"));
        }

        #[test]
        fn resolve_path_fs_missing_returns_none() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            assert!(resolve_path_fs(&fs, &tmp.root, ["nonexistent"]).is_none());
        }

        #[test]
        fn get_control_dir_fs_priority_order() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            std::fs::create_dir_all(format!("{}/iTunes_Control", tmp.root)).unwrap();
            std::fs::create_dir_all(format!("{}/iPod_Control", tmp.root)).unwrap();
            let cd = get_control_dir_fs(&fs, &tmp.root).unwrap();
            assert!(cd.ends_with("iTunes_Control"));
        }

        #[test]
        fn get_itunesdb_path_fs_prefers_cdb() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            let dir = format!("{}/iPod_Control/iTunes", tmp.root);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(format!("{dir}/iTunesCDB"), b"").unwrap();
            std::fs::write(format!("{dir}/iTunesDB"), b"").unwrap();
            let p = get_itunesdb_path_fs(&fs, &tmp.root).unwrap();
            assert!(p.ends_with("iTunesCDB"));
        }

        #[test]
        fn musicdirs_number_fs_counts_consecutive() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            let music = format!("{}/iPod_Control/Music", tmp.root);
            std::fs::create_dir_all(format!("{music}/F00")).unwrap();
            std::fs::create_dir_all(format!("{music}/F01")).unwrap();
            std::fs::create_dir_all(format!("{music}/F03")).unwrap();
            assert_eq!(musicdirs_number_fs(&fs, &tmp.root), 2);
        }

        #[test]
        fn get_path_fs_returns_none_for_missing() {
            let fs = LocalFs::new();
            let tmp = TempRoot::new();
            assert!(get_path_fs(&fs, &tmp.root, "missing").is_none());
        }
    }
}
