use std::fs;
use std::path::{Path, PathBuf};

/// Convert a filesystem-style path to libgpod's iTunesDB path form.
///
/// Mirrors `itdb_filename_fs2ipod()`: platform path separators become `:`.
pub fn filename_fs_to_ipod(filename: &str) -> String {
    filename.replace(std::path::MAIN_SEPARATOR, ":")
}

/// Convert libgpod's iTunesDB path form to a filesystem-style path.
///
/// Mirrors `itdb_filename_ipod2fs()`: `:` becomes the platform path separator.
pub fn filename_ipod_to_fs(ipod_file: &str) -> String {
    ipod_file.replace(':', std::path::MAIN_SEPARATOR_STR)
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
}
