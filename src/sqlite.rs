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

//! Building blocks for libgpod's SQLite companion databases.
//!
//! Provides staged SQLite creation, post-processing, signing and installation
//! for the automatic compressed mountpoint writer.

use crate::itunesdb::ItunesDb;
use std::fmt::Write;

pub(crate) const COMPANION_FILES: [&str; 5] = [
    "Dynamic.itdb",
    "Extras.itdb",
    "Genius.itdb",
    "Library.itdb",
    "Locations.itdb",
];
pub(crate) const LOCATIONS_CHECKPOINT: &str = "Locations.itdb.cbk";
pub(crate) const COMPANION_DIRECTORY: &str = "iTunes Library.itlp";
pub(crate) const DEVICE_WRITE_BACKUP_DIR: &str = ".rpodlib-backup";
pub(crate) const DEVICE_WRITE_STAGE_PREFIX: &str = ".rpodlib-stage-";

fn sqlite_error(error: impl std::fmt::Display) -> crate::Error {
    crate::Error::parse(
        crate::ErrorKind::ItunesDb,
        format!("SQLite companion database: {error}"),
    )
}

/// Build the signed `Locations.itdb.cbk` companion for a staged Locations
/// database. Hash58 devices use the Hash72 companion format, as in libgpod.
/// `hash_info` is required for Hash58 and Hash72 devices.
pub fn build_locations_cbk(
    locations: &[u8],
    checksum: crate::device::ChecksumType,
    uuid: &[u8; 20],
    hash_info: Option<&std::path::Path>,
) -> crate::Result<Vec<u8>> {
    let mut block_hashes = Vec::new();
    for block in locations.chunks_exact(1024) {
        block_hashes.extend_from_slice(&crate::hash::sha1_digest(block));
    }
    if block_hashes.is_empty() {
        return Err(sqlite_error(
            "Locations.itdb must contain at least one full 1024-byte block",
        ));
    }
    let digest = crate::hash::sha1_digest(&block_hashes);
    let signature = match checksum {
        crate::device::ChecksumType::Hash58 | crate::device::ChecksumType::Hash72 => {
            let path = hash_info
                .ok_or_else(|| sqlite_error("HashInfo is required for companion signing"))?;
            crate::hash::hash72_compute_hash_for_sha1(&digest, uuid, path)?.to_vec()
        }
        crate::device::ChecksumType::HashAb => {
            crate::hash::hash_ab_generate(&digest, uuid)?.to_vec()
        }
        _ => return Err(sqlite_error("unsupported companion checksum type")),
    };
    let mut output = signature;
    output.extend_from_slice(&digest);
    output.extend_from_slice(&block_hashes);
    Ok(output)
}

/// Create the five unsigned SQLite companion files in an existing staging
/// directory. Existing files are never overwritten. The caller must sign and
/// install the complete set separately. On failure, files created by this call
/// are removed.
pub fn create_companion_databases(
    directory: &std::path::Path,
    db: &ItunesDb,
    ids: &crate::itunesdb::PreparedWriteIds,
    orders: &[LibraryTrackOrder],
    iphone_family: bool,
) -> crate::Result<()> {
    let library = format!(
        "{}{}{}{}{}{}",
        LIBRARY_DATABASE_SCHEMA_SQL,
        library_metadata_sql(db)?,
        library_items_and_groups_sql(db, ids, orders)?,
        library_audio_format_sql(db),
        library_video_sql(db),
        ""
    );
    let scripts = [
        dynamic_database_sql(db),
        extras_database_sql(db),
        GENIUS_DATABASE_SQL.to_owned(),
        library,
        locations_database_sql(db, iphone_family),
    ];
    let mut created = Vec::new();
    let result = (|| {
        for (name, script) in COMPANION_FILES.iter().zip(&scripts) {
            let path = directory.join(name);
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            created.push(path.clone());
            let conn = rusqlite::Connection::open(&path).map_err(sqlite_error)?;
            conn.execute_batch(script).map_err(sqlite_error)?;
            conn.close().map_err(|(_, e)| sqlite_error(e))?;
        }
        Ok(())
    })();
    if result.is_err() {
        for path in created {
            let _ = std::fs::remove_file(path);
        }
    }
    result
}

/// Execute ordered device SQL against the staged companion set in one
/// transaction. `iPhoneSortKey` and `iPhoneSortSection` are registered on the
/// Library connection; the other databases use libgpod's attachment names.
pub fn postprocess_companion_databases(
    directory: &std::path::Path,
    commands: &[&str],
) -> crate::Result<()> {
    use rusqlite::functions::FunctionFlags;
    use rusqlite::types::ValueRef;
    for name in COMPANION_FILES {
        if !directory.join(name).is_file() {
            return Err(sqlite_error(format!("missing {name}")));
        }
    }
    let mut conn =
        rusqlite::Connection::open(directory.join("Library.itdb")).map_err(sqlite_error)?;
    conn.create_scalar_function(
        "iPhoneSortKey",
        1,
        FunctionFlags::SQLITE_UTF8,
        |ctx| match ctx.get_raw(0) {
            ValueRef::Null => Ok(Some(iphone_sort_key(None))),
            ValueRef::Text(bytes) => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|error| rusqlite::Error::UserFunctionError(Box::new(error)))?;
                Ok(Some(iphone_sort_key(Some(text))))
            }
            _ => Ok(None),
        },
    )
    .map_err(sqlite_error)?;
    conn.create_scalar_function("iPhoneSortSection", 1, FunctionFlags::SQLITE_UTF8, |ctx| {
        let value = match ctx.get_raw(0) {
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(bytes),
            _ => None,
        };
        Ok(iphone_sort_section(value))
    })
    .map_err(sqlite_error)?;
    for name in [
        "Dynamic.itdb",
        "Extras.itdb",
        "Genius.itdb",
        "Locations.itdb",
    ] {
        let path = directory.join(name);
        let path = path
            .to_str()
            .ok_or_else(|| sqlite_error("non-UTF-8 companion path"))?;
        conn.execute(&format!("ATTACH DATABASE ?1 AS \"{name}\""), [path])
            .map_err(sqlite_error)?;
    }
    let transaction = conn.transaction().map_err(sqlite_error)?;
    for command in commands {
        transaction.execute_batch(command).map_err(sqlite_error)?;
    }
    transaction.commit().map_err(sqlite_error)?;
    Ok(())
}

/// Post-process a staged set and create its signed `Locations.itdb.cbk`.
/// Existing signature files are never overwritten. The caller owns cleanup
/// of the staging directory if any step fails.
pub fn finish_companion_databases(
    directory: &std::path::Path,
    commands: &[&str],
    checksum: crate::device::ChecksumType,
    uuid: &[u8; 20],
    hash_info: Option<&std::path::Path>,
) -> crate::Result<()> {
    use std::io::Write as IoWrite;
    let cbk_path = directory.join("Locations.itdb.cbk");
    // Reserve the signature filename before mutating any staged databases.
    let mut cbk = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&cbk_path)?;
    let result = (|| {
        postprocess_companion_databases(directory, commands)?;
        let locations = std::fs::read(directory.join("Locations.itdb"))?;
        let data = build_locations_cbk(&locations, checksum, uuid, hash_info)?;
        cbk.write_all(&data)?;
        cbk.flush()?;
        Ok(())
    })();
    drop(cbk);
    if result.is_err() {
        let _ = std::fs::remove_file(cbk_path);
    }
    result
}

/// Build a signed compressed database and its signed companions in an empty,
/// caller-owned staging directory. The supplied comparator must match the
/// device's libgpod collation. No device files are installed by this call.
pub fn create_compressed_device_stage<F>(
    staging: &std::path::Path,
    db: &ItunesDb,
    checksum: crate::device::ChecksumType,
    firewire_guid: &str,
    hash_info: Option<&std::path::Path>,
    commands: &[&str],
    iphone_family: bool,
    compare: F,
) -> crate::Result<()>
where
    F: Fn(&str, &str) -> std::cmp::Ordering,
{
    use std::io::Write as IoWrite;
    if std::fs::read_dir(staging)?.next().is_some() {
        return Err(sqlite_error("staging directory must be empty"));
    }
    let uuid = crate::hash::hex_uuid_from_str(firewire_guid)?;
    let timezone = db
        .mountpoint
        .as_ref()
        .map_or(0, crate::tzinfo::timezone_for_mountpoint);
    let (binary, ids) = db.serialize_prepared_with_timezone(timezone)?;
    let mut compressed = crate::zlib::compress_itunescdb(&binary)?;
    match checksum {
        crate::device::ChecksumType::Hash58 => {
            crate::hash::write_hash58(&mut compressed, firewire_guid)?;
        }
        crate::device::ChecksumType::Hash72 => {
            let path = hash_info
                .ok_or_else(|| sqlite_error("HashInfo is required for database signing"))?;
            crate::hash::write_hash72(&mut compressed, &uuid, path)?;
        }
        crate::device::ChecksumType::HashAb => {
            crate::hash::write_hash_ab(&mut compressed, &uuid)?;
        }
        _ => {
            return Err(sqlite_error(
                "unsupported compressed database checksum type",
            ))
        }
    }
    let orders = library_sort_orders_by(db, compare);
    let result = (|| {
        create_companion_databases(staging, db, &ids, &orders, iphone_family)?;
        finish_companion_databases(staging, commands, checksum, &uuid, hash_info)?;
        for (name, data) in [("iTunesCDB", compressed.as_slice()), ("iTunesDB", &[][..])] {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staging.join(name))?;
            file.write_all(data)?;
            file.flush()?;
        }
        Ok(())
    })();
    if result.is_err() {
        for name in
            COMPANION_FILES
                .into_iter()
                .chain(["Locations.itdb.cbk", "iTunesCDB", "iTunesDB"])
        {
            let _ = std::fs::remove_file(staging.join(name));
        }
    }
    result
}

/// Install a completed staged companion set under `iTunes Library.itlp`.
///
/// The staging directory must be a direct child of `itunes_directory` so all
/// renames stay on the same filesystem. Existing companion files are backed up
/// and restored if a rename fails. A process or power interruption can still
/// leave a partially installed set; the backup directory is kept in staging
/// if rollback cannot complete.
pub fn install_staged_companions(
    staging: &std::path::Path,
    itunes_directory: &std::path::Path,
) -> crate::Result<()> {
    install_staged_set(staging, itunes_directory, false, false, false, None)
}

/// Install a complete set made by [`create_compressed_device_stage`], including
/// `iTunesCDB` and the empty `iTunesDB`, with rollback on rename failures.
/// A process or power interruption can still leave a partially installed set.
pub fn install_staged_device_write(
    staging: &std::path::Path,
    itunes_directory: &std::path::Path,
) -> crate::Result<()> {
    install_staged_set(staging, itunes_directory, true, false, false, None)
}

/// Upload a locally staged companion set to an iPhone over a
/// [`crate::device_fs::DeviceFs`] (e.g. [`crate::AfcFs`]).
///
/// `staging` is the local staging directory (as produced by
/// [`create_compressed_device_stage`]). `device_itunes_dir` is the absolute
/// device path of the `iTunes_Control/iTunes` directory (e.g.
/// `/iTunes_Control/iTunes`). All companion files plus `iTunesCDB` and the
/// empty `iTunesDB` are uploaded into `device_itunes_dir/iTunes Library.itlp`
/// (created if missing). On failure, files already uploaded are removed from
/// the device.
///
/// This is the AFC-friendly alternative to [`install_staged_device_write`]:
/// the heavy SQLite work happens locally, then the finished files are pushed
/// to the device via [`crate::device_fs::DeviceFs::write`].
pub fn install_staged_to_device_fs(
    staging: &std::path::Path,
    fs: &dyn crate::device_fs::DeviceFs,
    device_itunes_dir: &str,
) -> crate::Result<()> {
    let destination = format!("{device_itunes_dir}/{COMPANION_DIRECTORY}");
    fs.create_dir_all(&destination)
        .map_err(crate::Error::from)?;

    let files: Vec<&str> = COMPANION_FILES
        .into_iter()
        .chain([LOCATIONS_CHECKPOINT, "iTunesCDB", "iTunesDB"])
        .collect();

    let mut uploaded: Vec<String> = Vec::new();
    let result: crate::Result<()> = (|| {
        for name in &files {
            let local = staging.join(name);
            if !local.is_file() {
                return Err(sqlite_error(format!("staged {name} is not a regular file")));
            }
            let data = std::fs::read(&local)?;
            let device_path = format!("{destination}/{name}");
            fs.write(&device_path, &data).map_err(crate::Error::from)?;
            uploaded.push(device_path);
        }
        Ok(())
    })();

    if result.is_err() {
        for path in uploaded {
            let _ = fs.remove_file(&path);
        }
    }
    result
}

pub(crate) struct ArtworkInstall<'a> {
    pub directory: &'a std::path::Path,
    pub filenames: &'a [&'a str],
    pub expected_database: Option<&'a [u8]>,
    pub retired: &'a [crate::artworkdb::reclaim::RetiredThumbnail],
}

/// Render a path for error messages, stripping the extended-length (`\\?\`)
/// prefix that `canonicalize()` produces on Windows so messages match the
/// paths callers actually supplied.
fn display_path(path: &std::path::Path) -> String {
    let text = path.display().to_string();
    #[cfg(windows)]
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
    }
    text
}

/// A retained backup directory marks a device write that still needs recovery.
pub(crate) fn reject_pending_device_recovery(
    itunes_directory: &std::path::Path,
) -> crate::Result<()> {
    let mut pending = None;
    for entry in std::fs::read_dir(itunes_directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let backup = entry.path().join(DEVICE_WRITE_BACKUP_DIR);
        match std::fs::symlink_metadata(&backup) {
            Ok(_) => {
                if pending.as_ref().is_none_or(|previous| &backup < previous) {
                    pending = Some(backup);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    if let Some(backup) = pending {
        return Err(sqlite_error(format!(
            "device write recovery required before retrying (backup: {})",
            display_path(&backup)
        )));
    }
    Ok(())
}

pub(crate) fn install_staged_device_write_with_artwork(
    staging: &std::path::Path,
    itunes_directory: &std::path::Path,
    artwork: ArtworkInstall<'_>,
) -> crate::Result<()> {
    install_staged_set(staging, itunes_directory, true, false, false, Some(artwork))
}

pub(crate) fn install_staged_uncompressed_with_artwork(
    staging: &std::path::Path,
    itunes_directory: &std::path::Path,
    shuffle: bool,
    artwork: ArtworkInstall<'_>,
) -> crate::Result<()> {
    install_staged_set(
        staging,
        itunes_directory,
        false,
        true,
        shuffle,
        Some(artwork),
    )
}

fn install_staged_set(
    staging: &std::path::Path,
    itunes_directory: &std::path::Path,
    include_main: bool,
    uncompressed: bool,
    shuffle: bool,
    artwork: Option<ArtworkInstall<'_>>,
) -> crate::Result<()> {
    install_staged_set_with_backup_rename(
        staging,
        itunes_directory,
        include_main,
        uncompressed,
        shuffle,
        artwork,
        |source, target| std::fs::rename(source, target),
    )
}

pub(crate) fn install_staged_set_with_backup_rename(
    staging: &std::path::Path,
    itunes_directory: &std::path::Path,
    include_main: bool,
    uncompressed: bool,
    shuffle: bool,
    artwork: Option<ArtworkInstall<'_>>,
    mut rename_backup: impl FnMut(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> crate::Result<()> {
    let staging = staging.canonicalize()?;
    let itunes = itunes_directory.canonicalize()?;
    if staging.parent() != Some(itunes.as_path())
        || staging
            .file_name()
            .is_some_and(|name| name == COMPANION_DIRECTORY)
    {
        return Err(sqlite_error(
            "staging must be a separate direct child of the iTunes directory",
        ));
    }
    reject_pending_device_recovery(&itunes)?;
    let mut files: Vec<(&str, bool)> = if uncompressed {
        Vec::new()
    } else {
        COMPANION_FILES
            .into_iter()
            .chain([LOCATIONS_CHECKPOINT])
            .map(|name| (name, true))
            .collect()
    };
    if include_main {
        files.extend([("iTunesCDB", false), ("iTunesDB", false)]);
    } else if uncompressed {
        files.push(("iTunesDB", false));
        if shuffle {
            files.push(("iTunesSD", false));
        }
    }
    for (name, _) in &files {
        if !std::fs::symlink_metadata(staging.join(name))?
            .file_type()
            .is_file()
        {
            return Err(sqlite_error(format!("staged {name} is not a regular file")));
        }
    }
    let artwork_paths = if let Some(ref plan) = artwork {
        let directory = plan.directory.canonicalize()?;
        if directory.parent() != itunes.parent() {
            return Err(sqlite_error(
                "artwork and iTunes directories must share a control directory",
            ));
        }
        let staged = staging.join("artwork");
        if !std::fs::symlink_metadata(&staged)?.file_type().is_dir() {
            return Err(sqlite_error("staged artwork is not a directory"));
        }
        let existing = crate::paths::get_path(&directory, "ArtworkDB");
        match (plan.expected_database, existing.as_ref()) {
            (Some(expected), Some(path))
                if std::fs::symlink_metadata(path)?.file_type().is_file()
                    && std::fs::read(path)? == expected => {}
            (None, None) => {}
            _ => return Err(sqlite_error("ArtworkDB changed since staging")),
        }
        let target = existing.unwrap_or_else(|| directory.join("ArtworkDB"));
        let source = staged.join("ArtworkDB");
        if !std::fs::symlink_metadata(&source)?.file_type().is_file() {
            return Err(sqlite_error("staged ArtworkDB is not a regular file"));
        }
        let mut thumbnails = Vec::new();
        for name in plan.filenames {
            let bare = name
                .strip_prefix(':')
                .ok_or_else(|| sqlite_error("invalid staged thumbnail name"))?;
            if bare.contains(['/', '\\', ':']) || bare == "." || bare == ".." {
                return Err(sqlite_error("invalid staged thumbnail name"));
            }
            let source = staged.join(bare);
            if !std::fs::symlink_metadata(&source)?.file_type().is_file() {
                return Err(sqlite_error("staged thumbnail is not a regular file"));
            }
            if crate::paths::get_path(&directory, bare).is_some() {
                return Err(sqlite_error(format!("thumbnail {bare} already exists")));
            }
            thumbnails.push((source, directory.join(bare)));
        }
        for file in plan.retired {
            file.checked_path(&directory)?;
        }
        Some((source, target, thumbnails))
    } else {
        None
    };
    let destination = itunes.join(COMPANION_DIRECTORY);
    let created_destination = if uncompressed {
        false
    } else {
        match std::fs::create_dir(&destination) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if !std::fs::symlink_metadata(&destination)?
                    .file_type()
                    .is_dir()
                {
                    return Err(sqlite_error("iTunes Library.itlp is not a directory"));
                }
                false
            }
            Err(error) => return Err(error.into()),
        }
    };
    let backup = staging.join(DEVICE_WRITE_BACKUP_DIR);
    if let Err(error) = std::fs::create_dir(&backup) {
        if created_destination {
            let _ = std::fs::remove_dir(&destination);
        }
        return Err(error.into());
    }
    // (source, destination, backup, had_previous, installed, copied)
    let mut moved: Vec<(
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
        bool,
        bool,
        bool,
    )> = Vec::new();
    let install_result: std::io::Result<()> = (|| {
        if let Some((source_db, target_db, thumbnails)) = &artwork_paths {
            for (source, target) in thumbnails {
                let mut input = std::fs::File::open(source)?;
                let mut output = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(target)?;
                moved.push((
                    source.clone(),
                    target.clone(),
                    std::path::PathBuf::new(),
                    false,
                    true,
                    true,
                ));
                std::io::copy(&mut input, &mut output)?;
                output.sync_all()?;
            }
            let expected = artwork.as_ref().and_then(|plan| plan.expected_database);
            let previous = match expected {
                Some(expected) => {
                    if std::fs::read(target_db)? != expected {
                        return Err(std::io::Error::other(
                            "ArtworkDB changed during installation",
                        ));
                    }
                    std::fs::rename(target_db, backup.join("ArtworkDB"))?;
                    true
                }
                None => {
                    match std::fs::symlink_metadata(target_db) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::AlreadyExists,
                                "ArtworkDB appeared during installation",
                            ))
                        }
                        Err(error) => return Err(error),
                    }
                    false
                }
            };
            moved.push((
                source_db.clone(),
                target_db.clone(),
                backup.join("ArtworkDB"),
                previous,
                false,
                false,
            ));
            std::fs::rename(source_db, target_db)?;
            moved.last_mut().unwrap().4 = true;
        }
        for &(name, companion) in &files {
            let target = if companion {
                destination.join(name)
            } else {
                itunes.join(name)
            };
            let previous = match std::fs::symlink_metadata(&target) {
                Ok(meta) if meta.file_type().is_file() => {
                    std::fs::rename(&target, backup.join(name))?;
                    true
                }
                Ok(_) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("{name} is not a regular file"),
                    ))
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error),
            };
            let source = staging.join(name);
            moved.push((
                source.clone(),
                target.clone(),
                backup.join(name),
                previous,
                false,
                false,
            ));
            std::fs::rename(&source, &target)?;
            moved.last_mut().unwrap().4 = true;
        }
        if let (Some(plan), Some((_, target_db, _))) = (&artwork, &artwork_paths) {
            // Both databases now point at staged thumbnail files. Renaming
            // the obsolete files last keeps them available during rollback.
            let directory = target_db.parent().unwrap();
            for file in plan.retired {
                let target = file.checked_path(directory)?;
                // Keep the original basename so manual recovery can put a
                // retained backup back where the old ArtworkDB expects it.
                let previous = backup.join(target.file_name().unwrap());
                rename_backup(&target, &previous)?;
                moved.push((
                    std::path::PathBuf::new(),
                    target,
                    previous,
                    true,
                    false,
                    false,
                ));
            }
        }
        Ok(())
    })();
    if let Err(error) = install_result {
        let mut rollback_error = None;
        for (source, target, previous, had_previous, installed, copied) in moved.into_iter().rev() {
            if installed {
                let undo = if copied {
                    std::fs::remove_file(&target)
                } else {
                    std::fs::rename(&target, source)
                };
                if let Err(e) = undo {
                    rollback_error.get_or_insert(e);
                }
            }
            if had_previous {
                if let Err(e) = rename_backup(&previous, &target) {
                    rollback_error.get_or_insert_with(|| {
                        std::io::Error::other(format!("restoring {}: {e}", target.display()))
                    });
                }
            }
        }
        if rollback_error.is_none() {
            let _ = std::fs::remove_dir(&backup);
            if created_destination {
                let _ = std::fs::remove_dir(&destination);
            }
        }
        return Err(sqlite_error(match rollback_error {
            Some(rollback) => format!(
                "installation failed: {error}; rollback failed: {rollback}; backups remain in {}",
                backup.display()
            ),
            None => format!("installation failed: {error}; previous files restored"),
        }));
    }
    for (source, _, previous, had_previous, _, copied) in moved {
        if had_previous {
            std::fs::remove_file(previous)?;
        }
        if copied {
            std::fs::remove_file(source)?;
        }
    }
    std::fs::remove_dir(backup)?;
    if artwork_paths.is_some() {
        std::fs::remove_dir(staging.join("artwork"))?;
    }
    Ok(())
}

/// Schema for a new `Library.itdb`, transcribed from libgpod's
/// `Library_create`.
pub const LIBRARY_DATABASE_SCHEMA_SQL: &str = include_str!("sqlite_library_schema.sql");

/// SQL for the library metadata, genres, playlists and playlist memberships.
///
/// Execute after [`LIBRARY_DATABASE_SCHEMA_SQL`]. Track, album, artist and
/// composer rows still need to be generated separately, so this is not a
/// complete `Library.itdb` writer. A master playlist is required by libgpod.
pub fn library_metadata_sql(db: &ItunesDb) -> crate::Result<String> {
    use std::collections::{HashMap, HashSet};

    let master = db
        .playlists
        .iter()
        .rfind(|playlist| playlist.is_master)
        .ok_or_else(|| {
            crate::Error::parse(
                crate::ErrorKind::ItunesDb,
                "Library.itdb requires a master playlist",
            )
        })?;
    let tracks: HashMap<_, _> = db.tracks.iter().map(|track| (track.id, track)).collect();
    let mut sql = String::from("BEGIN TRANSACTION;\n");
    writeln!(
        sql,
        "INSERT INTO version_info VALUES(1,{},{},0,0,0,{});",
        if db.version >= 0x28 { 2 } else { 1 },
        db.version as i32,
        db.platform
    )
    .unwrap();

    let mut genres = HashSet::new();
    for genre in db.tracks.iter().filter_map(|track| track.genre.as_deref()) {
        let genre = genre.split('\0').next().unwrap_or("");
        if genres.insert(genre) {
            write!(sql, "INSERT INTO genre_map VALUES({},", genres.len()).unwrap();
            write_sql_text(&mut sql, genre);
            sql.push_str(",0);\n");
        }
    }
    for (position, playlist) in db.playlists.iter().enumerate() {
        let mut media_kinds = 0u32;
        let mut member_position = 0usize;
        for id in &playlist.track_ids {
            if let Some(track) = tracks.get(id) {
                writeln!(
                    sql,
                    "INSERT INTO item_to_container VALUES({},{},{},NULL);",
                    track.dbid as i64, playlist.id as i64, member_position
                )
                .unwrap();
                member_position += 1;
                media_kinds |= track.media_type;
            }
        }
        let timestamp = playlist
            .timestamp
            .wrapping_sub(978_307_200)
            .wrapping_sub(i64::from(db.tz_offset)) as i32;
        write!(sql, "INSERT INTO container (pid,distinguished_kind,date_created,date_modified,name,name_order,parent_pid,media_kinds,workout_template_id,is_hidden,smart_is_folder) VALUES({},{},{},{},",
            playlist.id as i64, if playlist.is_podcast { 11 } else { 0 }, timestamp, timestamp).unwrap();
        write_sql_text(&mut sql, &playlist.name);
        writeln!(
            sql,
            ",{position},0,{},0,{},0);",
            media_kinds as i32,
            u8::from(playlist.is_master || playlist.is_podcast)
        )
        .unwrap();
    }
    write!(
        sql,
        "INSERT INTO db_info VALUES({},{},NULL,0,0,",
        db.pid as i64, master.id as i64
    )
    .unwrap();
    if let Some(cuid) = db.genius_cuid.as_deref() {
        write_sql_text(&mut sql, cuid);
    } else {
        sql.push_str("NULL");
    }
    sql.push_str(",NULL,NULL);\nCOMMIT;\n");
    Ok(sql)
}

fn write_sql_text(sql: &mut String, text: &str) {
    sql.push_str("CAST(X'");
    for byte in text.split('\0').next().unwrap_or("").as_bytes() {
        write!(sql, "{byte:02x}").unwrap();
    }
    sql.push_str("' AS TEXT)");
}

/// SQL for the Library audio-format and location-kind rows.
/// Execute after the Library schema has been created.
pub fn library_audio_format_sql(db: &ItunesDb) -> String {
    let mut sql = String::from("BEGIN TRANSACTION;\n");
    for track in &db.tracks {
        if let Some(filetype) = track.filetype.as_deref() {
            write!(
                sql,
                "INSERT OR IGNORE INTO location_kind_map VALUES({},",
                track.media_type as i32
            )
            .unwrap();
            write_sql_text(&mut sql, filetype);
            sql.push_str(");\n");
        }
        let audio_format = match track.filetype_marker {
            0x4d50_3320 => 301,
            0x4d34_4120 | 0x4d34_5220 | 0x4d50_3420 => 502,
            _ => 0,
        };
        writeln!(
            sql,
            "INSERT INTO avformat_info VALUES({},0,{},{},{},0,{},{},{},{},0,0,{});",
            track.dbid as i64,
            audio_format,
            track.bitrate as i32,
            track.sample_rate,
            track.gapless_track_flag,
            track.pregap as i32,
            track.postgap as i32,
            track.gapless_data as i32,
            track.sound_check as i32
        )
        .unwrap();
    }
    sql.push_str("COMMIT;\n");
    sql
}

/// Assign the IDs returned by `ItunesDb::serialize_prepared` to Library item
/// rows. The caller must create the item rows first and use IDs from the same
/// serialization of this unchanged database.
pub fn library_group_id_updates_sql(
    db: &ItunesDb,
    ids: &crate::itunesdb::PreparedWriteIds,
) -> crate::Result<String> {
    let n = db.tracks.len();
    if ids.album_sql_ids.len() != n
        || ids.artist_sql_ids.len() != n
        || ids.composer_sql_ids.len() != n
        || !ids
            .track_dbids
            .iter()
            .copied()
            .eq(db.tracks.iter().map(|track| track.dbid))
    {
        return Err(crate::Error::parse(
            crate::ErrorKind::ItunesDb,
            "prepared ID count does not match tracks",
        ));
    }
    let mut sql = String::from("BEGIN TRANSACTION;\n");
    for (index, track) in db.tracks.iter().enumerate() {
        writeln!(
            sql,
            "UPDATE item SET album_pid={},artist_pid={},composer_pid={} WHERE pid={};",
            ids.album_sql_ids[index] as i64,
            ids.artist_sql_ids[index] as i64,
            ids.composer_sql_ids[index] as i64,
            track.dbid as i64
        )
        .unwrap();
    }
    sql.push_str("COMMIT;\n");
    Ok(sql)
}

/// SQL for libgpod's Library video metadata rows.
/// Execute after the Library schema has been created.
pub fn library_video_sql(db: &ItunesDb) -> String {
    let mut sql = String::from("BEGIN TRANSACTION;\n");
    for track in db
        .tracks
        .iter()
        .filter(|track| track.media_type & (2 | 32 | 64) != 0)
    {
        write!(
            sql,
            "INSERT INTO video_info VALUES({},0,0,0,0,0,0,0,{},0,0,0,0,0,0,",
            track.dbid as i64, track.season_number as i32
        )
        .unwrap();
        write_optional_sql_text(&mut sql, track.tvshow.as_deref());
        // libgpod binds sort_series_name to the item statement by mistake;
        // the video statement's value remains NULL.
        sql.push_str(",NULL,");
        write_optional_sql_text(&mut sql, track.tvepisode.as_deref());
        write!(
            sql,
            ",{},",
            (track.season_number.wrapping_shl(16) | track.episode_number) as i32
        )
        .unwrap();
        write_optional_sql_text(&mut sql, track.tvnetwork.as_deref());
        sql.push_str(",NULL,NULL);\n");
    }
    sql.push_str("COMMIT;\n");
    sql
}

fn write_optional_sql_text(sql: &mut String, text: Option<&str>) {
    match text {
        Some(text) => write_sql_text(sql, text),
        None => sql.push_str("NULL"),
    }
}

/// Per-track sort ranks computed with the device's collation rules.
/// Values correspond to libgpod's eight Library ordering columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryTrackOrder {
    pub title: u32,
    pub artist: u32,
    pub album: u32,
    pub genre: u32,
    pub composer: u32,
    pub album_artist: u32,
    pub album_by_artist: u32,
    pub series_name: u32,
}

/// A locale-aware comparator for Library ordering. The `C` and `POSIX`
/// locales use byte ordering; other locales use ICU's collation data.
/// ICU and GLib may differ across platforms or locale-data versions.
enum CollationBackend {
    Binary,
    Icu(icu_collator::CollatorBorrowed<'static>),
    Glib(crate::glib_collation::GlibCollator),
}

pub struct LibraryCollator(CollationBackend);

impl LibraryCollator {
    /// Create a collator from a BCP-47 or POSIX-style locale name.
    pub fn new(locale: &str) -> crate::Result<Self> {
        let name = locale
            .split(['.', '@'])
            .next()
            .unwrap_or("")
            .replace('_', "-");
        if name.eq_ignore_ascii_case("C") || name.eq_ignore_ascii_case("POSIX") {
            return Ok(Self(CollationBackend::Binary));
        }
        let locale: icu_locale::Locale = name
            .parse()
            .map_err(|e| sqlite_error(format!("invalid collation locale: {e}")))?;
        let collator = icu_collator::Collator::try_new(locale.into(), Default::default())
            .map_err(sqlite_error)?;
        Ok(Self(CollationBackend::Icu(collator)))
    }

    /// Use a trusted GLib shared library and its current process locale.
    pub fn from_glib(path: &std::path::Path) -> crate::Result<Self> {
        if !path.is_absolute() {
            return Err(sqlite_error("GLib library path must be absolute"));
        }
        let collator = crate::glib_collation::GlibCollator::load(path).map_err(sqlite_error)?;
        Ok(Self(CollationBackend::Glib(collator)))
    }

    /// Use GLib when `RPODLIB_GLIB_PATH` is set; otherwise use ICU for the
    /// supplied host locale. A configured but invalid GLib path is an error.
    pub fn for_host(locale: &str) -> crate::Result<Self> {
        match std::env::var_os("RPODLIB_GLIB_PATH") {
            Some(path) => Self::from_glib(std::path::Path::new(&path)),
            None => Self::new(locale),
        }
    }

    /// Compare strings using the configured locale.
    pub fn compare(&self, left: &str, right: &str) -> std::cmp::Ordering {
        match &self.0 {
            CollationBackend::Binary => left.cmp(right),
            CollationBackend::Icu(collator) => collator.compare(left, right),
            CollationBackend::Glib(collator) => collator.compare(left, right),
        }
    }
}

/// Compute libgpod's Library sort ranks using the supplied collation function.
/// The function should match GLib's `g_utf8_collate` for the target locale.
pub fn library_sort_orders_by<F>(db: &ItunesDb, compare: F) -> Vec<LibraryTrackOrder>
where
    F: Fn(&str, &str) -> std::cmp::Ordering,
{
    use std::collections::HashMap;
    fn fields(track: &crate::itunesdb::Track) -> [Option<&str>; 7] {
        [
            first_nonempty(&[track.sort_title.as_deref(), track.title.as_deref()]),
            first_nonempty(&[track.sort_artist.as_deref(), track.artist.as_deref()]),
            first_nonempty(&[track.sort_album.as_deref(), track.album.as_deref()]),
            first_nonempty(&[track.genre.as_deref()]),
            first_nonempty(&[track.sort_composer.as_deref(), track.composer.as_deref()]),
            first_nonempty(&[track.sort_artist.as_deref(), track.artist.as_deref()]),
            first_nonempty(&[
                track.sort_album_artist.as_deref(),
                track.album_artist.as_deref(),
                track.sort_artist.as_deref(),
                track.artist.as_deref(),
            ]),
        ]
    }
    let per_track: Vec<_> = db.tracks.iter().map(fields).collect();
    let mut ranks = Vec::new();
    for column in 0..7 {
        let mut values: Vec<&str> = per_track.iter().filter_map(|row| row[column]).collect();
        values.sort_by(|a, b| compare(a, b));
        values.dedup_by(|a, b| compare(a, b).is_eq());
        let map: HashMap<_, _> = values
            .into_iter()
            .enumerate()
            .map(|(index, value)| (value, ((index + 1) * 100) as u32))
            .collect();
        ranks.push(map);
    }
    per_track
        .iter()
        .map(|row| {
            let rank = |i: usize| row[i].map_or(100, |text| *ranks[i].get(text).unwrap_or(&0));
            LibraryTrackOrder {
                title: rank(0),
                artist: rank(1),
                album: rank(2),
                genre: rank(3),
                composer: rank(4),
                album_artist: rank(5),
                album_by_artist: rank(6),
                series_name: 100,
            }
        })
        .collect()
}

/// Build Library item, album, artist and composer rows using the same IDs as
/// the serialized iTunesDB. Sort ranks must be supplied in track order using
/// libgpod's locale-aware collation. Artwork cache IDs must have been associated
/// with the tracks from ArtworkDB before calling this function.
/// Execute after the Library schema and metadata script.
pub fn library_items_and_groups_sql(
    db: &ItunesDb,
    ids: &crate::itunesdb::PreparedWriteIds,
    orders: &[LibraryTrackOrder],
) -> crate::Result<String> {
    use std::collections::HashMap;
    if orders.len() != db.tracks.len() {
        return Err(crate::Error::parse(
            crate::ErrorKind::ItunesDb,
            "sort order count does not match tracks",
        ));
    }
    // Validate identifier lengths and track ordering before producing SQL.
    library_group_id_updates_sql(db, ids)?;
    let mut genres = HashMap::new();
    for genre in db.tracks.iter().filter_map(|track| track.genre.as_deref()) {
        let genre = genre.split('\0').next().unwrap_or("");
        let next = genres.len() + 1;
        genres.entry(genre).or_insert(next);
    }
    let mut sql = String::from("BEGIN TRANSACTION;\n");
    for (i, (track, order)) in db.tracks.iter().zip(orders).enumerate() {
        let genre = track
            .genre
            .as_deref()
            .and_then(|s| {
                let s = s.split('\0').next().unwrap_or("");
                if s.is_empty() {
                    None
                } else {
                    genres.get(s).copied()
                }
            })
            .unwrap_or(0);
        let modified = track
            .time_modified
            .wrapping_sub(978_307_200)
            .wrapping_sub(i64::from(db.tz_offset)) as i32;
        write!(sql, "INSERT INTO item (pid,media_kind,date_modified,year,is_compilation,remember_bookmark,exclude_from_shuffle,artwork_status,artwork_cache_id,start_time_ms,stop_time_ms,total_time_ms,track_number,track_count,disc_number,disc_count,bpm,relative_volume,genre_id,album_pid,artist_pid,composer_pid,title,artist,album,album_artist,composer,sort_title,sort_artist,sort_album,sort_album_artist,sort_composer,title_order,artist_order,album_order,genre_order,composer_order,album_artist_order,album_by_artist_order,series_name_order,comment,grouping,description) VALUES ({},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},",
            track.dbid as i64, track.media_type as i32, modified, track.year as i32,
            u8::from(track.compilation), u8::from(track.remember_playback_position),
            u8::from(track.skip_when_shuffling), track.has_artwork, track.artwork_id as i32, track.start_time_ms,
            track.stop_time_ms, track.duration_ms, track.track_number as i32, track.track_count as i32,
            track.disc_number as i32, track.disc_count as i32, track.bpm, track.volume, genre,
            ids.album_sql_ids[i] as i64, ids.artist_sql_ids[i] as i64, ids.composer_sql_ids[i] as i64).unwrap();
        for value in [
            first_nonempty(&[track.title.as_deref()]),
            first_nonempty(&[track.artist.as_deref()]),
            first_nonempty(&[track.album.as_deref()]),
            first_nonempty(&[track.album_artist.as_deref()]),
            first_nonempty(&[track.composer.as_deref()]),
            first_nonempty(&[track.sort_title.as_deref(), track.title.as_deref()]),
            first_nonempty(&[track.sort_artist.as_deref(), track.artist.as_deref()]),
            first_nonempty(&[track.sort_album.as_deref(), track.album.as_deref()]),
            first_nonempty(&[
                track.sort_album_artist.as_deref(),
                track.album_artist.as_deref(),
            ]),
            first_nonempty(&[track.sort_composer.as_deref(), track.composer.as_deref()]),
        ] {
            write_optional_sql_text(&mut sql, value);
            sql.push(',');
        }
        write!(
            sql,
            "{},{},{},{},{},{},{},{},",
            order.title,
            order.artist,
            order.album,
            order.genre,
            order.composer,
            order.album_artist,
            order.album_by_artist,
            order.series_name
        )
        .unwrap();
        write_optional_sql_text(&mut sql, track.comment.as_deref());
        sql.push(',');
        write_optional_sql_text(&mut sql, first_nonempty(&[track.grouping.as_deref()]));
        sql.push(',');
        write_optional_sql_text(&mut sql, first_nonempty(&[track.description.as_deref()]));
        sql.push_str(");\n");

        write!(
            sql,
            "INSERT OR IGNORE INTO album VALUES({},2,0,0,{},0,",
            ids.album_sql_ids[i] as i64, ids.artist_sql_ids[i] as i64
        )
        .unwrap();
        write_optional_sql_text(&mut sql, track.album.as_deref());
        writeln!(sql, ",{},0,NULL,0);", order.album_artist).unwrap();
        write!(
            sql,
            "INSERT OR IGNORE INTO artist VALUES({},2,0,0,",
            ids.artist_sql_ids[i] as i64
        )
        .unwrap();
        write_optional_sql_text(&mut sql, track.artist.as_deref());
        write!(sql, ",{},", order.artist).unwrap();
        write_optional_sql_text(&mut sql, track.artist.as_deref());
        sql.push_str(");\n");
        write!(
            sql,
            "INSERT OR IGNORE INTO composer (pid,name,name_order,sort_name) VALUES({},",
            ids.composer_sql_ids[i] as i64
        )
        .unwrap();
        write_optional_sql_text(&mut sql, track.composer.as_deref());
        write!(sql, ",{},", order.composer).unwrap();
        write_optional_sql_text(&mut sql, track.composer.as_deref());
        sql.push_str(");\n");
    }
    sql.push_str("UPDATE album SET artwork_item_pid = (SELECT item.pid FROM item WHERE item.artwork_cache_id != 0 AND item.album_pid = album.pid LIMIT 1);\nCOMMIT;\n");
    Ok(sql)
}

fn first_nonempty<'a>(values: &[Option<&'a str>]) -> Option<&'a str> {
    values
        .iter()
        .flatten()
        .copied()
        .find(|value| !value.is_empty() && !value.starts_with('\0'))
}

/// Select ordered SQL post-processing commands from the device-provided
/// command dictionary. Like libgpod, the highest positive version is used;
/// missing command names and non-string entries are ignored.
///
/// The returned SQL still needs the companion databases attached and the
/// iPhone sort functions registered before it can be executed.
pub fn select_postprocess_commands(value: &crate::plist::Value) -> Vec<&str> {
    use crate::plist::Value;
    let Value::Dictionary(root) = value else {
        return Vec::new();
    };
    let Some(Value::Dictionary(commands)) = root.get("SQLCommands") else {
        return Vec::new();
    };
    let Some(Value::Dictionary(sets)) = root.get("UserVersionCommandSets") else {
        return Vec::new();
    };
    let version = |key: &str| {
        if let Some(hex) = key.strip_prefix("0x").or_else(|| key.strip_prefix("0X")) {
            u64::from_str_radix(hex, 16).ok()
        } else if key.starts_with('0') && key.len() > 1 {
            u64::from_str_radix(&key[1..], 8).ok()
        } else {
            key.parse::<u64>().ok()
        }
    };
    let Some((_, Value::Dictionary(selected))) = sets
        .iter()
        .filter_map(|(key, value)| version(key).filter(|n| *n > 0).map(|n| (n, value)))
        .max_by_key(|(n, _)| *n)
    else {
        return Vec::new();
    };
    let Some(Value::Array(order)) = selected.get("Commands") else {
        return Vec::new();
    };
    order
        .iter()
        .filter_map(|name| {
            let Value::String(name) = name else {
                return None;
            };
            match commands.get(name) {
                Some(Value::String(sql)) => Some(sql.as_str()),
                _ => None,
            }
        })
        .collect()
}

/// Discover device-supplied SQL commands in the mounted `SysInfoExtended`.
/// Returns an empty list when the file or command dictionary is absent.
/// Malformed or unreadable files return an error.
pub fn discover_postprocess_commands(mountpoint: &std::path::Path) -> crate::Result<Vec<String>> {
    let Some(path) = crate::paths::get_device_dir(mountpoint)
        .and_then(|dir| crate::resolve_path(&dir, ["SysInfoExtended"]))
    else {
        return Ok(Vec::new());
    };
    let xml = std::fs::read_to_string(path)?;
    let value = crate::plist::parse_xml(&xml)?;
    let crate::plist::Value::Dictionary(root) = &value else {
        return Err(sqlite_error("SysInfoExtended root is not a dictionary"));
    };
    let Some(commands) = root.get("com.apple.mobile.iTunes.SQLMusicLibraryPostProcessCommands")
    else {
        return Ok(Vec::new());
    };
    Ok(select_postprocess_commands(commands)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// Build the blob returned by libgpod's SQLite `iPhoneSortKey` function for
/// text or NULL. Other SQLite value types must be handled as SQL NULL.
pub fn iphone_sort_key(value: Option<&str>) -> Vec<u8> {
    let bytes = value
        .unwrap_or("")
        .split('\0')
        .next()
        .unwrap_or("")
        .as_bytes();
    if bytes.is_empty() {
        return vec![0x31, 1, 1, 0];
    }
    let mut transformed = Vec::new();
    let mut weights = Vec::new();
    let mut word_length = 0u8;
    for &byte in bytes {
        let byte = byte.to_ascii_uppercase();
        word_length = word_length.wrapping_add(1);
        if byte.is_ascii_alphanumeric() {
            transformed.push(byte.wrapping_mul(2).wrapping_sub(0x55));
        } else if byte == b' ' {
            transformed.push(0x06);
            word_length = word_length.wrapping_sub(1);
            weights.extend_from_slice(&[0x8f, 0x86u8.wrapping_sub(word_length)]);
            word_length = 0;
        } else {
            transformed.extend_from_slice(match byte {
                b':' => &[0x07, 0xd8],
                b',' => &[0x07, 0xb2],
                b'.' => &[0x08, 0x51],
                b'\'' => &[0x07, 0x31],
                _ => &[0x07, 0x90],
            });
        }
    }
    weights.extend_from_slice(&[0x8f, 3u8.wrapping_add(word_length)]);
    let mut result = Vec::with_capacity(1 + transformed.len() + 3 + weights.len() + 1);
    result.push(0x30);
    result.extend_from_slice(&transformed);
    result.extend_from_slice(&[1, (bytes.len() as u8).wrapping_add(4), 1]);
    result.extend_from_slice(&weights);
    result.push(0);
    result
}

/// Apply libgpod's SQLite `iPhoneSortSection` mapping to a text or blob value.
pub fn iphone_sort_section(value: Option<&[u8]>) -> u32 {
    match value {
        Some([0x30, second @ 0x2d..=0x5f, ..]) => u32::from((second - 0x2d) / 2),
        _ => 26,
    }
}

/// SQL for the empty `Genius.itdb` created by libgpod in a new companion set.
/// Execute against an empty SQLite database.
pub const GENIUS_DATABASE_SQL: &str = concat!(
    "BEGIN TRANSACTION;\n",
    "CREATE TABLE genius_metadata (genius_id INTEGER NOT NULL, version INTEGER, data BLOB, PRIMARY KEY (genius_id));\n",
    "CREATE TABLE genius_similarities (genius_id INTEGER NOT NULL, version INTEGER, data BLOB, PRIMARY KEY (genius_id));\n",
    "CREATE TABLE genius_config (id INTEGER NOT NULL, version INTEGER, default_num_results INTEGER DEFAULT 0, min_num_results INTEGER DEFAULT 0, data BLOB, PRIMARY KEY (id), UNIQUE (version));\n",
    "COMMIT;\n"
);

/// Produce the SQL script for a new `Extras.itdb`, including chapter blobs.
pub fn extras_database_sql(db: &ItunesDb) -> String {
    let mut sql = String::from(concat!(
        "BEGIN TRANSACTION;\n",
        "CREATE TABLE chapter (item_pid INTEGER NOT NULL, data BLOB, PRIMARY KEY (item_pid));\n",
        "CREATE TABLE lyrics (item_pid INTEGER NOT NULL, checksum INTEGER, lyrics TEXT, PRIMARY KEY (item_pid));\n",
        "ANALYZE sqlite_master;\n",
        "CREATE TABLE db_schema_upgrade_info (user_version INTEGER, device_version INTEGER);\n",
        "INSERT INTO db_schema_upgrade_info VALUES(8,19);\n"
    ));
    for track in &db.tracks {
        if let Some(chapters) = &track.chapterdata {
            let blob = crate::itunesdb::sqlite_chapter_blob(chapters);
            write!(sql, "INSERT INTO chapter VALUES ({},X'", track.dbid as i64).unwrap();
            for byte in blob {
                write!(sql, "{byte:02x}").unwrap();
            }
            sql.push_str("');\n");
        }
    }
    sql.push_str("COMMIT;\n");
    sql
}

/// Produce the SQL script for a new `Locations.itdb`.
///
/// `iphone_family` selects libgpod's iPhone base paths. Track paths are
/// encoded as UTF-8 bytes to preserve quotes and other SQL metacharacters.
pub fn locations_database_sql(db: &ItunesDb, iphone_family: bool) -> String {
    let mut sql = String::from(concat!(
        "BEGIN TRANSACTION;\n",
        "CREATE TABLE location (item_pid INTEGER NOT NULL, sub_id INTEGER NOT NULL DEFAULT 0, base_location_id INTEGER DEFAULT 0, location_type INTEGER, location TEXT, extension INTEGER, kind_id INTEGER DEFAULT 0, date_created INTEGER DEFAULT 0, file_size INTEGER DEFAULT 0, file_creator INTEGER, file_type INTEGER, num_dir_levels_file INTEGER, num_dir_levels_lib INTEGER, PRIMARY KEY (item_pid,sub_id));\n",
        "CREATE TABLE base_location (id INTEGER NOT NULL, path TEXT, PRIMARY KEY (id));\n",
        "ANALYZE sqlite_master;\n",
        "INSERT INTO sqlite_stat1 VALUES('location','sqlite_autoindex_location_1','1 1 1');\n"
    ));
    if iphone_family {
        sql.push_str("INSERT INTO base_location VALUES(1,'iTunes_Control/Music'),(4,'Podcasts'),(6,'iTunes_Control/Ringtones');\n");
    } else {
        sql.push_str("INSERT INTO base_location VALUES(1,'iPod_Control/Music');\n");
    }
    for track in &db.tracks {
        if let Some(path) = track.ipod_path.as_deref() {
            let path = path.split('\0').next().unwrap_or("");
            let offset = path.match_indices(':').nth(2).map_or(0, |(pos, _)| pos + 1);
            let path = path[offset..].replace(':', "/");
            write!(sql, "INSERT INTO location (item_pid,sub_id,base_location_id,location_type,location,extension,kind_id,date_created,file_size) VALUES ({},0,1,1179208773,CAST(X'", track.dbid as i64).unwrap();
            for byte in path.as_bytes() {
                write!(sql, "{byte:02x}").unwrap();
            }
            let date = track
                .time_modified
                .wrapping_sub(978_307_200)
                .wrapping_sub(i64::from(db.tz_offset)) as i32;
            writeln!(
                sql,
                "' AS TEXT),{},{},{},{});",
                track.filetype_marker as i32, track.media_type as i32, date, track.size as i32
            )
            .unwrap();
        }
    }
    sql.push_str("COMMIT;\n");
    sql
}

/// Produce the SQL script for a new `Dynamic.itdb` database.
///
/// The script creates the libgpod schema and inserts track statistics and
/// playlist display settings in a single transaction. Execute it against an
/// empty SQLite database. Only tracks with an iPod path are included. Numeric
/// IDs and values retain the signed representation used by SQLite's C API.
pub fn dynamic_database_sql(db: &ItunesDb) -> String {
    let mut sql = String::from(concat!(
        "BEGIN TRANSACTION;\n",
        "CREATE TABLE item_stats (item_pid INTEGER NOT NULL, has_been_played INTEGER DEFAULT 0, date_played INTEGER DEFAULT 0, play_count_user INTEGER DEFAULT 0, play_count_recent INTEGER DEFAULT 0, date_skipped INTEGER DEFAULT 0, skip_count_user INTEGER DEFAULT 0, skip_count_recent INTEGER DEFAULT 0, bookmark_time_ms REAL, bookmark_time_ms_common REAL, user_rating INTEGER DEFAULT 0, user_rating_common INTEGER DEFAULT 0, rental_expired INTEGER DEFAULT 0, hidden INTEGER DEFAULT 0, deleted INTEGER DEFAULT 0, has_changes INTEGER DEFAULT 0, PRIMARY KEY (item_pid));\n",
        "CREATE TABLE container_ui (container_pid INTEGER NOT NULL, play_order INTEGER DEFAULT 0, is_reversed INTEGER DEFAULT 0, album_field_order INTEGER DEFAULT 0, repeat_mode INTEGER DEFAULT 0, shuffle_items INTEGER DEFAULT 0, has_been_shuffled INTEGER DEFAULT 0, PRIMARY KEY (container_pid));\n",
        "CREATE TABLE rental_info (item_pid INTEGER NOT NULL, rental_date_started INTEGER DEFAULT 0, rental_duration INTEGER DEFAULT 0, rental_playback_date_started INTEGER DEFAULT 0, rental_playback_duration INTEGER DEFAULT 0, is_demo INTEGER DEFAULT 0, PRIMARY KEY (item_pid));\n"
    ));
    for track in db.tracks.iter().filter(|track| track.ipod_path.is_some()) {
        let timeconv = |time: i64| {
            time.wrapping_sub(978_307_200)
                .wrapping_sub(i64::from(db.tz_offset)) as i32
        };
        // All interpolated values are integers; no user-controlled text is SQL.
        writeln!(sql, "INSERT INTO item_stats (item_pid,has_been_played,date_played,play_count_user,play_count_recent,date_skipped,skip_count_user,skip_count_recent,bookmark_time_ms,bookmark_time_ms_common,user_rating,user_rating_common) VALUES ({},{},{},{},{},{},{},{},{},{},{},{});",
            track.dbid as i64, u8::from(track.play_count > 0), timeconv(track.time_played),
            track.play_count as i32, track.recent_playcount as i32,
            timeconv(track.last_skipped), track.skip_count as i32,
            track.recent_skipcount as i32, track.bookmark_time_ms,
            track.bookmark_time_ms, track.rating, track.app_rating).unwrap();
    }
    for playlist in &db.playlists {
        let play_order = if playlist.sort_order == 24 { 39 } else { 7 };
        writeln!(
            sql,
            "INSERT INTO container_ui VALUES ({},{},0,1,0,0,0);",
            playlist.id as i64, play_order
        )
        .unwrap();
    }
    sql.push_str("COMMIT;\n");
    sql
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::itunesdb::{Playlist, Track};

    #[test]
    fn uncompressed_artwork_and_database_roll_back_together() {
        let root = std::env::temp_dir().join(format!("rpod-plain-rollback-{}", std::process::id()));
        let itunes = root.join("iTunes");
        let art = root.join("Artwork");
        let stage = itunes.join("stage");
        std::fs::create_dir_all(stage.join("artwork")).unwrap();
        std::fs::create_dir(&art).unwrap();
        std::fs::write(stage.join("iTunesDB"), b"new database").unwrap();
        std::fs::write(stage.join("iTunesSD"), b"new shuffle").unwrap();
        std::fs::write(stage.join("artwork/ArtworkDB"), b"new artwork").unwrap();
        std::fs::write(stage.join("artwork/F1_2.ithmb"), b"new image").unwrap();
        std::fs::write(art.join("ArtworkDB"), b"old artwork").unwrap();
        std::fs::write(itunes.join("iTunesDB"), b"old database").unwrap();
        std::fs::create_dir(itunes.join("iTunesSD")).unwrap();
        let names = [":F1_2.ithmb"];
        let plan = || ArtworkInstall {
            directory: &art,
            filenames: &names,
            expected_database: Some(b"old artwork"),
            retired: &[],
        };
        assert!(install_staged_uncompressed_with_artwork(&stage, &itunes, true, plan()).is_err());
        assert_eq!(
            std::fs::read(art.join("ArtworkDB")).unwrap(),
            b"old artwork"
        );
        assert_eq!(
            std::fs::read(itunes.join("iTunesDB")).unwrap(),
            b"old database"
        );
        assert!(!art.join("F1_2.ithmb").exists());
        assert!(!itunes.join("iTunes Library.itlp").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn artwork_and_database_install_roll_back_as_one_set() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpod-combined-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let itunes = root.join("iTunes");
        let art = root.join("Artwork");
        let stage = itunes.join("stage");
        std::fs::create_dir_all(stage.join("artwork")).unwrap();
        std::fs::create_dir(&art).unwrap();
        for name in
            COMPANION_FILES
                .into_iter()
                .chain(["Locations.itdb.cbk", "iTunesCDB", "iTunesDB"])
        {
            std::fs::write(stage.join(name), name).unwrap();
        }
        std::fs::write(stage.join("artwork").join("ArtworkDB"), b"new artwork").unwrap();
        std::fs::write(stage.join("artwork").join("F1_2.ithmb"), b"new thumbnail").unwrap();
        std::fs::write(art.join("ArtworkDB"), b"old artwork").unwrap();
        std::fs::write(itunes.join("iTunesCDB"), b"old database").unwrap();
        std::fs::create_dir(itunes.join("iTunesDB")).unwrap();
        let names = [":F1_2.ithmb"];
        let plan = || ArtworkInstall {
            directory: &art,
            filenames: &names,
            expected_database: Some(b"old artwork"),
            retired: &[],
        };
        assert!(install_staged_device_write_with_artwork(&stage, &itunes, plan()).is_err());
        assert_eq!(
            std::fs::read(art.join("ArtworkDB")).unwrap(),
            b"old artwork"
        );
        assert!(!art.join("F1_2.ithmb").exists());
        assert_eq!(
            std::fs::read(itunes.join("iTunesCDB")).unwrap(),
            b"old database"
        );
        std::fs::remove_dir(itunes.join("iTunesDB")).unwrap();
        install_staged_device_write_with_artwork(&stage, &itunes, plan()).unwrap();
        assert_eq!(
            std::fs::read(art.join("ArtworkDB")).unwrap(),
            b"new artwork"
        );
        assert_eq!(
            std::fs::read(art.join("F1_2.ithmb")).unwrap(),
            b"new thumbnail"
        );
        assert_eq!(
            std::fs::read(itunes.join("iTunesCDB")).unwrap(),
            b"iTunesCDB"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn locale_collation_distinguishes_swedish_and_english() {
        use std::cmp::Ordering;
        let swedish = LibraryCollator::new("sv_SE.UTF-8").unwrap();
        let english = LibraryCollator::new("en-US").unwrap();
        assert_eq!(swedish.compare("z", "ä"), Ordering::Less);
        assert_eq!(english.compare("z", "ä"), Ordering::Greater);
        assert_eq!(
            LibraryCollator::new("C").unwrap().compare("Z", "a"),
            Ordering::Less
        );
        assert!(LibraryCollator::new("not a locale!").is_err());
    }

    #[test]
    fn discovers_postprocess_commands_from_extended_sysinfo() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpod-postprocess-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let device = root.join("iPod_Control").join("Device");
        std::fs::create_dir_all(&device).unwrap();
        assert!(discover_postprocess_commands(&root).unwrap().is_empty());
        std::fs::write(device.join("SysInfoExtended"), r#"<?xml version="1.0"?><plist version="1.0"><dict>
        <key>com.apple.mobile.iTunes.SQLMusicLibraryPostProcessCommands</key><dict>
        <key>SQLCommands</key><dict><key>a</key><string>SELECT 1</string><key>b</key><string>SELECT 2</string></dict>
        <key>UserVersionCommandSets</key><dict><key>8</key><dict><key>Commands</key><array><string>a</string></array></dict>
        <key>9</key><dict><key>Commands</key><array><string>b</string><string>a</string></array></dict></dict>
        </dict></dict></plist>"#).unwrap();
        assert_eq!(
            discover_postprocess_commands(&root).unwrap(),
            ["SELECT 2", "SELECT 1"]
        );
        std::fs::write(device.join("SysInfoExtended"), b"not a plist").unwrap();
        assert!(discover_postprocess_commands(&root).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stages_signed_compressed_database_and_matching_companions() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpod-compressed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let dir = root.join("stage");
        std::fs::create_dir_all(&dir).unwrap();
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            dbid: 42,
            title: Some("Track".into()),
            album: Some("Album".into()),
            artist: Some("Artist".into()),
            ipod_path: Some(":iPod_Control:Music:F00:Song.mp3".into()),
            ..Track::default()
        });
        db.playlists.push(Playlist {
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
        create_compressed_device_stage(
            &dir,
            &db,
            crate::device::ChecksumType::HashAb,
            "00112233445566778899aabbccddeeff00112233",
            None,
            &[],
            false,
            str::cmp,
        )
        .unwrap();
        let compressed = std::fs::read(dir.join("iTunesCDB")).unwrap();
        assert_eq!(compressed[0xa8], 1);
        assert_eq!(ItunesDb::parse(&compressed).unwrap().tracks.len(), 1);
        assert!(dir.join("Locations.itdb.cbk").is_file());
        assert_eq!(std::fs::metadata(dir.join("iTunesDB")).unwrap().len(), 0);
        let conn = rusqlite::Connection::open(dir.join("Library.itdb")).unwrap();
        let album: i64 = conn
            .query_row("SELECT album_pid FROM item WHERE pid=42", [], |row| {
                row.get(0)
            })
            .unwrap();
        let uncompressed = crate::zlib::decompress_itunesdb(&compressed).unwrap();
        let pos = uncompressed
            .windows(4)
            .position(|bytes| bytes == b"mhia")
            .unwrap();
        assert_eq!(
            album,
            u64::from_le_bytes(uncompressed[pos + 20..pos + 28].try_into().unwrap()) as i64
        );
        drop(conn);
        std::fs::write(root.join("iTunesCDB"), b"old").unwrap();
        std::fs::create_dir(root.join("iTunesDB")).unwrap();
        assert!(install_staged_device_write(&dir, &root).is_err());
        assert_eq!(std::fs::read(root.join("iTunesCDB")).unwrap(), b"old");
        assert!(dir.join("iTunesCDB").is_file());
        std::fs::remove_dir(root.join("iTunesDB")).unwrap();
        install_staged_device_write(&dir, &root).unwrap();
        assert_eq!(std::fs::read(root.join("iTunesCDB")).unwrap(), compressed);
        assert_eq!(std::fs::metadata(root.join("iTunesDB")).unwrap().len(), 0);
        assert!(root
            .join("iTunes Library.itlp")
            .join("Locations.itdb.cbk")
            .is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn install_companions_restores_previous_files_on_failure() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpod-install-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let stage = root.join("stage");
        let dest = root.join("iTunes Library.itlp");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::create_dir(&dest).unwrap();
        for name in COMPANION_FILES.into_iter().chain(["Locations.itdb.cbk"]) {
            std::fs::write(stage.join(name), name).unwrap();
        }
        std::fs::write(dest.join("Dynamic.itdb"), b"original").unwrap();
        std::fs::create_dir(dest.join("Extras.itdb")).unwrap();
        assert!(install_staged_companions(&stage, &root).is_err());
        assert_eq!(
            std::fs::read(dest.join("Dynamic.itdb")).unwrap(),
            b"original"
        );
        assert_eq!(
            std::fs::read(stage.join("Dynamic.itdb")).unwrap(),
            b"Dynamic.itdb"
        );
        std::fs::remove_dir(dest.join("Extras.itdb")).unwrap();
        install_staged_companions(&stage, &root).unwrap();
        for name in COMPANION_FILES.into_iter().chain(["Locations.itdb.cbk"]) {
            assert_eq!(std::fs::read(dest.join(name)).unwrap(), name.as_bytes());
        }
        assert!(!stage.join(".rpodlib-backup").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn locations_cbk_signs_complete_blocks_and_ignores_partial_tail() {
        use crate::device::ChecksumType;
        let uuid = [7u8; 20];
        let one_block = vec![3u8; 1024];
        let cbk = build_locations_cbk(&one_block, ChecksumType::HashAb, &uuid, None).unwrap();
        assert_eq!(cbk.len(), 57 + 20 + 20);
        assert_eq!(&cbk[77..], &crate::hash::sha1_digest(&one_block));
        assert_eq!(&cbk[57..77], &crate::hash::sha1_digest(&cbk[77..]));
        let mut with_tail = one_block;
        with_tail.push(9);
        assert_eq!(
            build_locations_cbk(&with_tail, ChecksumType::HashAb, &uuid, None).unwrap(),
            cbk
        );
        assert!(build_locations_cbk(&[], ChecksumType::HashAb, &uuid, None).is_err());
        assert!(build_locations_cbk(&with_tail, ChecksumType::Hash72, &uuid, None).is_err());
    }

    #[test]
    fn creates_and_postprocesses_real_companion_files_transactionally() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rpodlib-sqlite-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            dbid: 42,
            title: Some("Track".into()),
            album: Some("Album".into()),
            artist: Some("Artist".into()),
            ipod_path: Some(":iPod_Control:Music:F00:Song.mp3".into()),
            ..Track::default()
        });
        db.playlists.push(Playlist {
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
        let (_, ids) = db.serialize_prepared().unwrap();
        let orders = library_sort_orders_by(&db, str::cmp);
        create_companion_databases(&dir, &db, &ids, &orders, false).unwrap();
        for name in COMPANION_FILES {
            let conn = rusqlite::Connection::open(dir.join(name)).unwrap();
            let result: String = conn
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .unwrap();
            assert_eq!(result, "ok");
        }
        let library = rusqlite::Connection::open(dir.join("Library.itdb")).unwrap();
        let actual: (i64, i64, i64) = library
            .query_row(
                "SELECT album_pid,artist_pid,composer_pid FROM item WHERE pid=42",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            actual,
            (
                ids.album_sql_ids[0] as i64,
                ids.artist_sql_ids[0] as i64,
                ids.composer_sql_ids[0] as i64
            )
        );
        drop(library);
        postprocess_companion_databases(&dir, &["UPDATE \"Dynamic.itdb\".item_stats SET user_rating=iPhoneSortSection(iPhoneSortKey('Z')) WHERE item_pid=42;"]).unwrap();
        let rating = || -> i64 {
            rusqlite::Connection::open(dir.join("Dynamic.itdb"))
                .unwrap()
                .query_row(
                    "SELECT user_rating FROM item_stats WHERE item_pid=42",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert_eq!(rating(), 25);
        assert!(postprocess_companion_databases(
            &dir,
            &[
                "UPDATE \"Dynamic.itdb\".item_stats SET user_rating=1;",
                "SELECT no_such_function();"
            ]
        )
        .is_err());
        assert_eq!(rating(), 25);
        assert!(create_companion_databases(&dir, &db, &ids, &orders, false).is_err());
        assert_eq!(rating(), 25);
        finish_companion_databases(
            &dir,
            &[],
            crate::device::ChecksumType::HashAb,
            &[7; 20],
            None,
        )
        .unwrap();
        let locations = std::fs::read(dir.join("Locations.itdb")).unwrap();
        assert_eq!(
            std::fs::read(dir.join("Locations.itdb.cbk")).unwrap(),
            build_locations_cbk(
                &locations,
                crate::device::ChecksumType::HashAb,
                &[7; 20],
                None
            )
            .unwrap()
        );
        assert!(finish_companion_databases(
            &dir,
            &[],
            crate::device::ChecksumType::HashAb,
            &[7; 20],
            None
        )
        .is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn staged_creation_failure_preserves_existing_file_and_cleans_created_files() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rpod-stage-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("Genius.itdb"), b"existing").unwrap();
        let mut db = ItunesDb::new();
        db.playlists.push(Playlist {
            id: 1,
            name: "Device".into(),
            is_master: true,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids: vec![],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        });
        let (_, ids) = db.serialize_prepared().unwrap();
        assert!(create_companion_databases(&dir, &db, &ids, &[], false).is_err());
        assert!(!dir.join("Dynamic.itdb").exists());
        assert!(!dir.join("Extras.itdb").exists());
        assert_eq!(std::fs::read(dir.join("Genius.itdb")).unwrap(), b"existing");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn library_sort_orders_use_collation_and_sort_field_fallbacks() {
        let mut db = ItunesDb::new();
        db.tracks = vec![
            Track {
                title: Some("Zed".into()),
                sort_title: Some("Alpha".into()),
                artist: Some("Z".into()),
                ..Track::default()
            },
            Track {
                title: Some("Beta".into()),
                artist: Some("A".into()),
                ..Track::default()
            },
            Track::default(),
        ];
        let order = library_sort_orders_by(&db, str::cmp);
        assert_eq!(
            (order[0].title, order[1].title, order[2].title),
            (100, 200, 100)
        );
        assert_eq!(
            (order[0].artist, order[1].artist, order[2].artist),
            (200, 100, 100)
        );
        assert_eq!(order[0].series_name, 100);
    }

    #[test]
    fn library_item_and_group_sql_creates_consistent_rows() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut db = ItunesDb::new();
        db.tracks.push(Track {
            id: 1,
            dbid: 42,
            title: Some("Bob's song".into()),
            artwork_id: 123,
            album: Some("Album".into()),
            artist: Some("Artist".into()),
            genre: Some("Rock".into()),
            media_type: 1,
            ..Track::default()
        });
        db.playlists.push(Playlist {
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
        let (_, ids) = db.serialize_prepared().unwrap();
        let order = LibraryTrackOrder {
            title: 100,
            artist: 100,
            album: 100,
            genre: 100,
            composer: 100,
            album_artist: 100,
            album_by_artist: 100,
            series_name: 100,
        };
        assert!(library_items_and_groups_sql(&db, &ids, &[]).is_err());
        let sql = format!("{}{}{}\nSELECT item.pid,item.title,genre_map.genre,album.name,artist.name,item.artwork_cache_id,album.artwork_item_pid FROM item JOIN genre_map ON item.genre_id=genre_map.id JOIN album ON item.album_pid=album.pid JOIN artist ON item.artist_pid=artist.pid;\nPRAGMA integrity_check;\n",
            LIBRARY_DATABASE_SCHEMA_SQL, library_metadata_sql(&db).unwrap(),
            library_items_and_groups_sql(&db, &ids, &[order]).unwrap());
        let Ok(mut child) = Command::new("sqlite3")
            .arg(":memory:")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            return;
        };
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&result.stdout)
                .trim()
                .replace('\r', ""),
            "42|Bob's song|Rock|Album|Artist|123|42\nok"
        );
    }

    #[test]
    fn library_group_updates_use_binary_identifiers_and_reject_reordering() {
        let mut db = ItunesDb::new();
        db.tracks = vec![
            Track {
                dbid: 42,
                album: Some("Album".into()),
                artist: Some("Artist".into()),
                ..Track::default()
            },
            Track {
                dbid: 43,
                album: Some("Other".into()),
                artist: Some("Artist".into()),
                ..Track::default()
            },
        ];
        let (_, ids) = db.serialize_prepared().unwrap();
        let sql = library_group_id_updates_sql(&db, &ids).unwrap();
        assert!(sql.contains(&format!(
            "album_pid={},artist_pid={},composer_pid={} WHERE pid=42",
            ids.album_sql_ids[0] as i64,
            ids.artist_sql_ids[0] as i64,
            ids.composer_sql_ids[0] as i64
        )));
        db.tracks.swap(0, 1);
        assert!(library_group_id_updates_sql(&db, &ids).is_err());
    }

    #[test]
    fn iphone_sort_functions_match_libgpod_vectors() {
        assert_eq!(iphone_sort_key(None), [0x31, 1, 1, 0]);
        assert_eq!(
            iphone_sort_key(Some("A B")),
            [0x30, 0x2d, 6, 0x2f, 1, 7, 1, 0x8f, 0x85, 0x8f, 4, 0]
        );
        assert_eq!(iphone_sort_section(Some(&iphone_sort_key(Some("A B")))), 0);
        assert_eq!(iphone_sort_section(Some(&iphone_sort_key(Some("Z")))), 25);
        assert_eq!(iphone_sort_section(None), 26);
    }

    #[test]
    fn library_video_rows_follow_libgpod_bindings() {
        let mut db = ItunesDb::default();
        db.tracks.push(Track {
            dbid: 42,
            media_type: 64,
            season_number: 2,
            episode_number: 3,
            tvshow: Some("Show's".into()),
            tvepisode: Some("Episode".into()),
            tvnetwork: Some("Network".into()),
            ..Track::default()
        });
        db.tracks.push(Track {
            dbid: 43,
            media_type: 1,
            ..Track::default()
        });
        let sql = library_video_sql(&db);
        assert_eq!(sql.matches("INSERT INTO video_info").count(), 1);
        assert!(sql
            .contains("CAST(X'53686f772773' AS TEXT),NULL,CAST(X'457069736f6465' AS TEXT),131075"));
    }

    #[test]
    fn library_audio_rows_include_format_and_gapless_fields() {
        let mut db = ItunesDb::default();
        db.tracks.push(Track {
            dbid: 42,
            media_type: 1,
            filetype_marker: 0x4d50_3320,
            filetype: Some("MP3's".into()),
            bitrate: 192,
            sample_rate: 44100,
            gapless_track_flag: 1,
            pregap: 576,
            postgap: 2880,
            gapless_data: 123,
            sound_check: 44,
            ..Track::default()
        });
        let sql = library_audio_format_sql(&db);
        assert!(sql.contains(
            "INSERT INTO avformat_info VALUES(42,0,301,192,44100,0,1,576,2880,123,0,0,44);"
        ));
        assert!(sql.contains("CAST(X'4d50332773' AS TEXT)"));
    }

    #[test]
    fn dynamic_rows_follow_libgpod_conventions() {
        let mut db = ItunesDb::default();
        db.tz_offset = 3600;
        db.tracks.push(Track {
            dbid: u64::MAX,
            ipod_path: Some(":iPod_Control:Music:F00:track.mp3".into()),
            play_count: 2,
            recent_playcount: 1,
            time_played: 978_314_400,
            last_skipped: 978_307_200,
            skip_count: 3,
            recent_skipcount: 4,
            bookmark_time_ms: 123,
            rating: 80,
            app_rating: 60,
            ..Track::default()
        });
        db.tracks.push(Track {
            dbid: 42,
            ..Track::default()
        });
        db.playlists.push(Playlist {
            id: 7,
            name: String::new(),
            is_master: true,
            is_podcast: false,
            sort_order: 24,
            timestamp: 0,
            track_ids: vec![],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        });
        let sql = dynamic_database_sql(&db);
        assert!(sql.contains("VALUES (-1,1,3600,2,1,-3600,3,4,123,123,80,60);"));
        assert!(sql.contains("INSERT INTO container_ui VALUES (7,39,0,1,0,0,0);"));
        assert_eq!(sql.matches("INSERT INTO item_stats").count(), 1);
    }

    #[test]
    fn locations_escape_text_and_use_device_base_paths() {
        let mut db = ItunesDb::default();
        db.tracks.push(Track {
            dbid: 42,
            ipod_path: Some(":iPod_Control:Music:F00:Bob's 🎵.mp3".into()),
            ..Track::default()
        });
        let sql = locations_database_sql(&db, true);
        assert!(sql.contains("(1,'iTunes_Control/Music'),(4,'Podcasts')"));
        assert!(sql.contains("4630302f426f62277320f09f8eb52e6d7033"));
        assert!(!sql.contains("Bob's"));
    }

    #[test]
    fn extras_includes_chapters_even_without_a_track_path() {
        let mut chapters = crate::chapterdata::ChapterData::new();
        chapters.add_chapter(500, "Intro");
        let mut db = ItunesDb::default();
        db.tracks.push(Track {
            dbid: 7,
            chapterdata: Some(chapters),
            ..Track::default()
        });
        let sql = extras_database_sql(&db);
        assert!(sql.contains("INSERT INTO chapter VALUES (7,X'"));
        assert!(sql.contains("7365616e")); // sean atom
        assert!(sql.contains("0049006e00740072006f")); // UTF-16BE title
    }

    #[test]
    fn library_metadata_requires_a_master_playlist() {
        assert!(library_metadata_sql(&ItunesDb::default()).is_err());
    }

    #[test]
    fn library_metadata_maps_members_and_escapes_text() {
        let mut db = ItunesDb::default();
        db.version = 0x28;
        db.pid = u64::MAX;
        db.genius_cuid = Some("C'UID".into());
        db.tracks.push(Track {
            id: 8,
            dbid: 42,
            media_type: 4,
            genre: Some("Rock's".into()),
            ..Track::default()
        });
        db.playlists.push(Playlist {
            id: 9,
            name: "Bob's".into(),
            is_master: true,
            is_podcast: false,
            sort_order: 0,
            timestamp: 0,
            track_ids: vec![8, 999, 8],
            is_spl: false,
            spl_pref: None,
            spl_rules: None,
            mhsd5_type: None,
        });
        let sql = library_metadata_sql(&db).unwrap();
        assert!(sql.contains("INSERT INTO version_info VALUES(1,2,40,0,0,0,"));
        assert!(sql.contains("INSERT INTO item_to_container VALUES(42,9,0,NULL);"));
        assert!(sql.contains("INSERT INTO item_to_container VALUES(42,9,1,NULL);"));
        assert!(
            sql.contains("INSERT INTO db_info VALUES(-1,9,NULL,0,0,CAST(X'4327554944' AS TEXT)")
        );
        assert!(!sql.contains("Bob's"));
    }

    #[test]
    fn selects_highest_postprocess_version_and_preserves_command_order() {
        use crate::plist::Value;
        use std::collections::BTreeMap;
        fn dict(items: Vec<(&str, Value)>) -> Value {
            Value::Dictionary(
                items
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect::<BTreeMap<_, _>>(),
            )
        }
        let value = dict(vec![
            (
                "SQLCommands",
                dict(vec![
                    ("a", Value::String("SELECT 1".into())),
                    ("b", Value::String("SELECT 2".into())),
                ]),
            ),
            (
                "UserVersionCommandSets",
                dict(vec![
                    (
                        "8",
                        dict(vec![(
                            "Commands",
                            Value::Array(vec![Value::String("a".into())]),
                        )]),
                    ),
                    (
                        "0x9",
                        dict(vec![(
                            "Commands",
                            Value::Array(vec![
                                Value::String("b".into()),
                                Value::String("missing".into()),
                                Value::String("a".into()),
                            ]),
                        )]),
                    ),
                ]),
            ),
        ]);
        assert_eq!(
            select_postprocess_commands(&value),
            vec!["SELECT 2", "SELECT 1"]
        );
    }

    #[test]
    fn install_staged_to_device_fs_uploads_all_files() {
        use crate::device_fs::{DeviceFs, LocalFs};

        let root = std::env::temp_dir().join(format!(
            "rpod-staged-fs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        for name in COMPANION_FILES
            .into_iter()
            .chain([LOCATIONS_CHECKPOINT, "iTunesCDB", "iTunesDB"])
        {
            std::fs::write(staging.join(name), format!("data:{name}").as_bytes()).unwrap();
        }

        let fs = LocalFs::new();
        let device_itunes = root.join("device/iTunes").to_string_lossy().into_owned();
        std::fs::create_dir_all(&device_itunes).unwrap();

        install_staged_to_device_fs(&staging, &fs, &device_itunes).unwrap();

        let dest = format!("{device_itunes}/{COMPANION_DIRECTORY}");
        assert!(fs.is_dir(&dest));
        for name in COMPANION_FILES
            .into_iter()
            .chain([LOCATIONS_CHECKPOINT, "iTunesCDB", "iTunesDB"])
        {
            let path = format!("{dest}/{name}");
            assert!(fs.is_file(&path), "missing {path}");
            assert_eq!(fs.read(&path).unwrap(), format!("data:{name}").as_bytes());
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_staged_to_device_fs_cleans_up_on_missing_file() {
        use crate::device_fs::{DeviceFs, LocalFs};

        let root = std::env::temp_dir().join(format!(
            "rpod-staged-fs-err-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let staging = root.join("staging");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("Dynamic.itdb"), b"partial").unwrap();

        let fs = LocalFs::new();
        let device_itunes = root.join("device/iTunes").to_string_lossy().into_owned();
        std::fs::create_dir_all(&device_itunes).unwrap();

        assert!(install_staged_to_device_fs(&staging, &fs, &device_itunes).is_err());

        let dest = format!("{device_itunes}/{COMPANION_DIRECTORY}");
        assert!(!fs.exists(&format!("{dest}/Dynamic.itdb")));

        let _ = std::fs::remove_dir_all(&root);
    }
}
