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

use super::{adb_err, parse_photo_db, reclaim::thumbnail_format};
use crate::sqlite::{
    COMPANION_DIRECTORY, COMPANION_FILES, DEVICE_WRITE_BACKUP_DIR, DEVICE_WRITE_STAGE_PREFIX,
    LOCATIONS_CHECKPOINT,
};
use crate::{ItunesDb, Result, Thumb};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

struct Restore {
    source: PathBuf,
    destination: PathBuf,
    length: u64,
    already_restored: bool,
}

type BackupFiles = BTreeMap<String, (String, PathBuf, u64)>;
type DirectoryFiles = HashMap<String, Vec<PathBuf>>;
const RECOVERY_SCRATCH: &str = ".rpodlib-restore.tmp";

fn directory(path: &Path) -> Result<PathBuf> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(adb_err(format!("{} must be a directory", path.display())));
    }
    Ok(path.canonicalize()?)
}

fn metadata(path: &Path) -> Result<Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Err(adb_err(format!(
            "{} must be a regular file",
            path.display()
        )));
    }
    Ok(metadata)
}

fn directory_files(directory: &Path) -> Result<DirectoryFiles> {
    let mut files = DirectoryFiles::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            files
                .entry(name.to_ascii_lowercase())
                .or_default()
                .push(entry.path());
        }
    }
    Ok(files)
}

fn matching_file(entries: &DirectoryFiles, name: &str) -> Result<Option<PathBuf>> {
    match entries.get(name).map(Vec::as_slice) {
        Some([path]) => Ok(Some(path.clone())),
        Some(_) => Err(adb_err(format!("ambiguous file name: {name}"))),
        None => Ok(None),
    }
}

fn identical(source: &Path, destination: &Path, length: u64) -> Result<bool> {
    if metadata(destination)?.len() != length {
        return Ok(false);
    }
    let mut source = File::open(source)?;
    let mut destination = File::open(destination)?;
    let mut left = vec![0; 64 * 1024];
    let mut right = vec![0; left.len()];
    let mut remaining = length;
    while remaining != 0 {
        let count = remaining.min(left.len() as u64) as usize;
        source.read_exact(&mut left[..count])?;
        destination.read_exact(&mut right[..count])?;
        if left[..count] != right[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

fn plan_restore(
    files: &DirectoryFiles,
    directory: &Path,
    key: &str,
    (name, source, length): (String, PathBuf, u64),
    kind: &str,
) -> Result<Restore> {
    let present = matching_file(files, key)?;
    if let Some(path) = &present {
        if !identical(&source, path, length)? {
            return Err(adb_err(format!(
                "cannot replace existing {kind} {}",
                path.display()
            )));
        }
    }
    Ok(Restore {
        source,
        already_restored: present.is_some(),
        destination: present.unwrap_or_else(|| directory.join(name)),
        length,
    })
}

fn prospective_database(
    sources: &mut BackupFiles,
    files: &DirectoryFiles,
    directory: &Path,
    key: &str,
) -> Result<(Option<PathBuf>, Option<Restore>)> {
    if let Some(source) = sources.remove(key) {
        let plan = plan_restore(files, directory, key, source, "database")?;
        Ok((Some(plan.source.clone()), Some(plan)))
    } else {
        let path = matching_file(files, key)?;
        if let Some(path) = &path {
            metadata(path)?;
        }
        Ok((path, None))
    }
}

fn is_generated_stage(stage: &Path) -> bool {
    let Some((pid, sequence)) = stage
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_prefix(DEVICE_WRITE_STAGE_PREFIX))
        .and_then(|name| name.split_once('-'))
    else {
        return false;
    };
    [pid, sequence]
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn remove_empty_directory(path: &Path) -> Result<()> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn remove_staged_files(
    stage: &Path,
    unlink: &mut impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<()> {
    let entries = fs::read_dir(stage)?.collect::<std::io::Result<Vec<_>>>()?;
    for entry in entries {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let kind = entry.file_type()?;
        if kind.is_file()
            && (matches!(name.as_str(), "iTunesDB" | "iTunesCDB" | "iTunesSD")
                || COMPANION_FILES.contains(&name.as_str())
                || name == LOCATIONS_CHECKPOINT)
        {
            unlink(&entry.path())?;
        } else if kind.is_dir() && name == "artwork" {
            let artwork = entry.path();
            let entries = fs::read_dir(&artwork)?.collect::<std::io::Result<Vec<_>>>()?;
            for entry in entries {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if entry.file_type()?.is_file()
                    && (name == "ArtworkDB"
                        || (name.starts_with('F')
                            && thumbnail_format(&name.to_ascii_lowercase()).is_some()))
                {
                    unlink(&entry.path())?;
                }
            }
            #[cfg(unix)]
            File::open(&artwork)?.sync_all()?;
            remove_empty_directory(&artwork)?;
        }
    }
    Ok(())
}

/// Restore retained device databases, companions and .ithmb files.
/// The caller must have exclusive access to the device. Returns the number
/// of backups recovered, including copies already at their destinations.
pub fn recover_artwork_backups(mountpoint: &Path, backup: &Path) -> Result<usize> {
    recover_artwork_backups_with_file_ops(
        mountpoint,
        backup,
        |source, target| fs::rename(source, target),
        |source| fs::remove_file(source),
        remove_empty_directory,
    )
}

pub(crate) fn recover_artwork_backups_with_file_ops(
    mountpoint: &Path,
    backup: &Path,
    mut publish: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    mut unlink: impl FnMut(&Path) -> std::io::Result<()>,
    remove_stage: impl FnOnce(&Path) -> Result<()>,
) -> Result<usize> {
    let mountpoint = mountpoint.canonicalize()?;
    let itunes = crate::paths::get_itunes_dir(&mountpoint)
        .ok_or_else(|| adb_err("iTunes directory not found"))?;
    let itunes = directory(&itunes)?;
    if !itunes.starts_with(&mountpoint) || itunes == mountpoint {
        return Err(adb_err("iTunes must be inside the mount"));
    }
    let parent = backup
        .parent()
        .ok_or_else(|| adb_err("invalid backup path"))?;
    let stage = directory(parent)?;
    if backup.file_name() != Some(OsStr::new(DEVICE_WRITE_BACKUP_DIR))
        || stage.parent() != Some(itunes.as_path())
        || stage
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(COMPANION_DIRECTORY))
    {
        return Err(adb_err(
            "select a .rpodlib-backup directory in an iTunes staging directory",
        ));
    }
    let backup = directory(&stage.join(DEVICE_WRITE_BACKUP_DIR))?;

    let mut sources = BackupFiles::new();
    let mut interrupted_copy = None;
    for entry in fs::read_dir(&backup)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| adb_err("unsupported backup filename"))?;
        let key = name.to_ascii_lowercase();
        let source = entry.path();
        let length = metadata(&source)?.len();
        if key == RECOVERY_SCRATCH {
            if interrupted_copy.replace(source).is_some() {
                return Err(adb_err(
                    "ambiguous recovery scratch files differ only in case",
                ));
            }
            continue;
        }
        if sources.insert(key, (name, source, length)).is_some() {
            return Err(adb_err("ambiguous backups differ only in case"));
        }
    }

    let artwork = matching_file(&directory_files(itunes.parent().unwrap())?, "artwork")?
        .map(|path| directory(&path))
        .transpose()?;
    let entries = artwork
        .as_deref()
        .map(directory_files)
        .transpose()?
        .unwrap_or_default();
    let itunes_entries = directory_files(&itunes)?;
    let (artwork_path, artwork_restore) = match &artwork {
        Some(artwork) => prospective_database(&mut sources, &entries, artwork, "artworkdb")?,
        None if sources.contains_key("artworkdb") => {
            return Err(adb_err("Artwork directory not found"));
        }
        None => (None, None),
    };
    let (cdb_path, cdb_restore) =
        prospective_database(&mut sources, &itunes_entries, &itunes, "itunescdb")?;
    let (db_path, db_restore) =
        prospective_database(&mut sources, &itunes_entries, &itunes, "itunesdb")?;

    let retained_companions: Vec<_> = COMPANION_FILES
        .into_iter()
        .chain([LOCATIONS_CHECKPOINT])
        .filter_map(|name| {
            let key = name.to_ascii_lowercase();
            sources
                .remove(&key)
                .map(|(_, path, length)| (key, (name.to_owned(), path, length)))
        })
        .collect();
    let mut companions = Vec::new();
    let mut library = None;
    let mut create_library = None;
    if !retained_companions.is_empty() {
        let path = matching_file(&itunes_entries, &COMPANION_DIRECTORY.to_ascii_lowercase())?;
        let (path, files) = match path {
            Some(path) => {
                let path = directory(&path)?;
                let files = directory_files(&path)?;
                (path, files)
            }
            None => {
                let path = itunes.join(COMPANION_DIRECTORY);
                create_library = Some(path.clone());
                (path, DirectoryFiles::new())
            }
        };
        for (key, source) in retained_companions {
            companions.push(plan_restore(&files, &path, &key, source, "companion")?);
        }
        library = Some(path);
    }
    if let Some(source) = sources.remove("itunessd") {
        companions.push(plan_restore(
            &itunes_entries,
            &itunes,
            "itunessd",
            source,
            "companion",
        )?);
    }

    let itunes_db = match (&cdb_path, &db_path) {
        (Some(cdb), _) => {
            if let Some(restore) = db_restore.as_ref().filter(|restore| restore.length != 0) {
                // Preserve the fallback catalog. The mounted reader follows
                // artwork links from iTunesCDB whenever it is present.
                ItunesDb::parse_file(&restore.source)?;
            }
            let bytes = fs::read(cdb)?;
            if cdb_restore.is_some() && bytes.get(0xa8) != Some(&1) {
                return Err(adb_err("retained iTunesCDB has no compressed payload"));
            }
            Some(ItunesDb::parse(&bytes)?)
        }
        (None, Some(db)) => Some(ItunesDb::parse_file(db)?),
        (None, None) if artwork_path.is_some() || !sources.is_empty() => {
            return Err(adb_err("no iTunes database or retained backup"));
        }
        (None, None) => None,
    };
    let photos = match artwork_path {
        Some(path) => parse_photo_db(&fs::read(path)?)?.photos,
        None => Vec::new(),
    };
    let mut ids = HashSet::new();
    for record in &photos {
        if record.id == 0 || !ids.insert(record.id) {
            return Err(adb_err(
                "ArtworkDB contains invalid or duplicate artwork IDs",
            ));
        }
    }
    if itunes_db
        .iter()
        .flat_map(|db| &db.tracks)
        .any(|track| track.mhii_link != 0 && !ids.contains(&track.mhii_link))
    {
        return Err(adb_err("iTunesDB contains a link missing from ArtworkDB"));
    }

    let mut live_ends: HashMap<String, u64> = HashMap::new();
    for item in photos
        .iter()
        .filter_map(|record| record.thumbnail.as_ref())
        .flat_map(Thumb::ipod_items)
    {
        let name = item
            .filename
            .strip_prefix(':')
            .map(str::to_ascii_lowercase)
            .filter(|name| thumbnail_format(name).is_some())
            .ok_or_else(|| {
                adb_err(format!(
                    "unrecognized ArtworkDB thumbnail path: {}",
                    item.filename
                ))
            })?;
        if item.size == 0 {
            return Err(adb_err(format!("zero-length thumbnail in {name}")));
        }
        let end = u64::from(item.offset) + u64::from(item.size);
        live_ends
            .entry(name)
            .and_modify(|previous| *previous = (*previous).max(end))
            .or_insert(end);
    }
    for (name, end) in &live_ends {
        let length = if let Some((_, _, length)) = sources.get(name) {
            *length
        } else {
            let existing = matching_file(&entries, name)?
                .ok_or_else(|| adb_err(format!("no file or backup for live thumbnail {name}")))?;
            metadata(&existing)?.len()
        };
        if *end > length {
            return Err(adb_err(format!("live thumbnail range exceeds {name}")));
        }
    }

    let mut restore = Vec::new();
    for (key, (name, source, length)) in sources {
        if thumbnail_format(&key).is_none() {
            return Err(adb_err(format!(
                "restore unrecognized backup manually before continuing recovery: {name}"
            )));
        }
        if !live_ends.contains_key(&key) {
            return Err(adb_err(format!(
                "backup {name} has no reference in the current ArtworkDB"
            )));
        }
        restore.push(plan_restore(
            &entries,
            artwork
                .as_deref()
                .ok_or_else(|| adb_err("Artwork directory not found"))?,
            &key,
            (name, source, length),
            "thumbnail",
        )?);
    }
    // Install live slots and companions before publishing the main databases.
    restore.extend(companions);
    restore.extend(artwork_restore);
    restore.extend(db_restore);
    restore.extend(cdb_restore);

    if let Some(path) = interrupted_copy {
        fs::remove_file(path)?;
    }
    if let Some(path) = &create_library {
        fs::create_dir(path)?;
    }
    // Keep an incomplete copy under the write guard. Only publish a synced,
    // complete file. Already published files remain usable on the next run.
    let scratch = backup.join(RECOVERY_SCRATCH);
    let mut buffer = vec![0; 64 * 1024];
    for file in &restore {
        if file.already_restored {
            OpenOptions::new()
                .write(true)
                .open(&file.destination)?
                .sync_all()?;
            continue;
        }
        let mut input = File::open(&file.source)?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&scratch)?;
        let mut remaining = file.length;
        while remaining != 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            let chunk = &mut buffer[..count];
            input.read_exact(chunk)?;
            if chunk.iter().all(|&byte| byte == 0) {
                output.seek(SeekFrom::Current(count as i64))?;
            } else {
                output.write_all(chunk)?;
            }
            remaining -= count as u64;
        }
        if input.read(&mut buffer[..1])? != 0 {
            return Err(adb_err(format!(
                "backup changed during recovery: {}",
                file.source.display()
            )));
        }
        output.set_len(file.length)?;
        output.sync_all()?;
        drop(output);
        // Recovery requires exclusive access. Recheck the destination before
        // the same-filesystem rename so an unexpected file blocks publication.
        match fs::symlink_metadata(&file.destination) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                return Err(adb_err(format!(
                    "destination appeared during recovery: {}",
                    file.destination.display()
                )));
            }
        }
        publish(&scratch, &file.destination)?;
    }
    #[cfg(unix)]
    for directory in artwork.iter().chain(library.iter()).chain([&itunes]) {
        File::open(directory)?.sync_all()?;
    }
    // Discard the failed write's staged output only after the old files are
    // durable. Keep the write guard in place while staged files are removed.
    let generated = is_generated_stage(&stage);
    if generated {
        remove_staged_files(&stage, &mut unlink)?;
        #[cfg(unix)]
        File::open(&stage)?.sync_all()?;
    }
    // Keep every backup until all destinations have been restored. If backup
    // cleanup stops partway, identical destinations make recovery repeatable.
    for file in &restore {
        unlink(&file.source)?;
    }
    #[cfg(unix)]
    File::open(&backup)?.sync_all()?;
    fs::remove_dir(&backup)?;
    #[cfg(unix)]
    File::open(&stage)?.sync_all()?;
    if generated {
        remove_stage(&stage)?;
        #[cfg(unix)]
        File::open(&itunes)?.sync_all()?;
    }
    Ok(restore.len())
}
