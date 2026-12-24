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

//! High-level "open device" entry point for classic (binary iTunesDB) iPods.
//!
//! libgpod exposes `itdb_device_open()` / `itdb_parse()` as the single way to
//! open a mounted iPod and then read its artwork. This module provides the
//! Rust equivalent: [`IpodDevice::open`] parses the iTunesDB (with play-count
//! import status), reads the device SysInfo, and resolves capabilities, while
//! [`IpodDevice::sync_artwork`] runs the full artwork write orchestration —
//! collect pending track artwork, generate `.ithmb` files, install them with
//! the ArtworkDB, and update the tracks' `mhii` links in one transaction.
//!
//! SQLite-based models, experimental thumbnail formats, and the C ABI are
//! intentionally out of scope here.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::device::{DeviceCapabilities, FlatSysInfo, IpodGeneration};
use crate::error::{Error, ErrorKind};
use crate::itunesdb::{ItunesDb, ItunesDbImport, PlayCountsImportStatus};
use crate::paths;
use crate::storage::StorageInfo;
use crate::{Artwork, PhotoDb, Result};

fn ipod_err(msg: impl Into<String>) -> Error {
    Error::parse(ErrorKind::ItunesDb, msg)
}

/// One track whose on-device artwork links were written by
/// [`IpodDevice::sync_artwork`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtworkLinkUpdate {
    /// Persistent track ID (`dbid`) that owns the new artwork record.
    pub track_dbid: u64,
    /// The ArtworkDB item ID now referenced by the track's `artwork_id` and
    /// `mhii_link` fields.
    pub artwork_id: u32,
}

/// Outcome of a successful [`IpodDevice::sync_artwork`] run.
#[derive(Debug, Clone)]
pub struct ArtworkSyncReport {
    /// Directory the ArtworkDB and `.ithmb` files were installed into.
    pub artwork_dir: PathBuf,
    /// `true` when an existing ArtworkDB was replaced transactionally,
    /// `false` when a fresh ArtworkDB was created.
    pub database_replaced: bool,
    /// Per-track artwork links that were assigned.
    pub updates: Vec<ArtworkLinkUpdate>,
}

/// A mounted classic iPod: parsed database plus device metadata.
///
/// Obtained via [`IpodDevice::open`] (local mountpoint) or
/// [`IpodDevice::open_fs`] (iPhone over AFC, requires the `iphone` feature).
/// Owns the [`ItunesDb`] so callers can mutate it (add tracks, stage
/// artwork) and then push changes back with [`ItunesDb::write_to_mountpoint`]
/// or [`ItunesDb::write_to_device_fs`].
pub struct IpodDevice {
    database: ItunesDb,
    playcounts: PlayCountsImportStatus,
    mountpoint: PathBuf,
    generation: IpodGeneration,
    extended: Option<crate::sysinfo::SysInfoProperties>,
    /// Device filesystem for AFC-backed (iPhone) devices. `None` for
    /// locally mounted iPods.
    fs: Option<Box<dyn crate::device_fs::DeviceFs>>,
    /// Device root path on the `fs` (e.g. `""` for AFC). Empty for local
    /// devices.
    device_root: String,
}

impl IpodDevice {
    /// Open a mounted iPod, mirroring `itdb_parse(mountpoint)` followed by
    /// device capability resolution. The play-count import outcome is kept
    /// and exposed via [`Self::playcounts_status`].
    pub fn open(mountpoint: impl AsRef<Path>) -> Result<Self> {
        let mountpoint = mountpoint.as_ref().to_path_buf();
        let ItunesDbImport {
            database,
            playcounts,
            otg: _,
        } = ItunesDb::parse_from_mountpoint_with_status(&mountpoint)?;
        let flat = FlatSysInfo::read(&mountpoint);
        // Resolve the generation exactly like the database's artwork path
        // (`ItunesDb::artwork_device_info`) so cover formats match on read.
        let generation = crate::ipod_info::resolve_ipod_info(
            flat.as_ref().and_then(|s| s.get("SerialNumber")),
            flat.as_ref().and_then(|s| s.get("ModelNumStr")),
        )
        .generation;
        let extended = paths::get_device_dir(&mountpoint)
            .and_then(|dir| paths::resolve_path(&dir, ["SysInfoExtended"]))
            .and_then(|path| crate::sysinfo::SysInfoProperties::from_file(&path).ok());
        Ok(Self {
            database,
            playcounts,
            mountpoint,
            generation,
            extended,
            fs: None,
            device_root: String::new(),
        })
    }

    /// The parsed iTunesDB.
    pub fn database(&self) -> &ItunesDb {
        &self.database
    }

    /// Mutable access to the parsed iTunesDB for edits before writing back.
    pub fn database_mut(&mut self) -> &mut ItunesDb {
        &mut self.database
    }

    /// Open an iPhone/iPod touch by UDID over AFC, holding the sync lock,
    /// the device filesystem, and the parsed iTunesDB together.
    ///
    /// Requires the `iphone` Cargo feature. Steps:
    /// 1. Acquire the iTunes sync lock via [`crate::iphone::start_sync`].
    /// 2. Open a second AFC service for data transfer and wrap it in an
    ///    [`crate::AfcFs`].
    /// 3. Parse the iTunesDB from the device via
    ///    [`ItunesDb::parse_from_device_fs`].
    /// 4. Resolve the device generation from the flat SysInfo.
    ///
    /// The returned `IpodDevice` holds the sync lock for its lifetime; call
    /// [`Self::close`] (or drop it) to release the lock via
    /// [`crate::iphone::stop_sync`]. `device_root` is `""` (AFC root).
    #[cfg(feature = "iphone")]
    pub fn open_fs(udid: &str) -> Result<Self> {
        use idevice::{
            lockdown::LockdownClient,
            provider::IdeviceProvider,
            usbmuxd::{UsbmuxdAddr, UsbmuxdConnection},
            IdeviceError, IdeviceService,
        };

        fn map_idevice(e: IdeviceError) -> Error {
            Error::parse(ErrorKind::Io, e.to_string())
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::parse(ErrorKind::Io, e.to_string()))?;

        // 1. Start sync (acquires the iTunes sync lock).
        let sync_ctx = rt.block_on(crate::iphone::start_sync(udid))?;

        // 2. Open a second AFC service for data transfer.
        let afc_client = rt.block_on(async {
            let mut muxd = UsbmuxdConnection::default().await.map_err(map_idevice)?;
            let device = muxd.get_device(udid).await.map_err(map_idevice)?;
            let provider = device.to_provider(UsbmuxdAddr::default(), "rpodlib");
            let mut lockdown = LockdownClient::connect(&provider)
                .await
                .map_err(map_idevice)?;
            let (afc_port, _ssl) = lockdown
                .start_service("com.apple.afc")
                .await
                .map_err(map_idevice)?;
            let afc_idevice = provider.connect(afc_port).await.map_err(map_idevice)?;
            Ok::<_, Error>(idevice::afc::AfcClient::new(afc_idevice))
        })?;
        let afc_fs = crate::AfcFs::new(afc_client);
        let fs: Box<dyn crate::device_fs::DeviceFs> = Box::new(afc_fs);

        // 3. Parse the database from the device.
        let device_root = "";
        let mut database = ItunesDb::parse_from_device_fs(&*fs, device_root)?;
        database.iphone_sync_context = Some(sync_ctx);

        // 4. Resolve generation from SysInfo.
        let flat = database.sysinfo.clone();
        let generation = crate::ipod_info::resolve_ipod_info(
            flat.as_ref().and_then(|s| s.get("SerialNumber")),
            flat.as_ref().and_then(|s| s.get("ModelNumStr")),
        )
        .generation;

        Ok(Self {
            database,
            playcounts: PlayCountsImportStatus::NoUsableSource,
            mountpoint: PathBuf::from("/"),
            generation,
            extended: None,
            fs: Some(fs),
            device_root: device_root.to_string(),
        })
    }

    /// The device filesystem, if this device was opened over AFC
    /// (via [`Self::open_fs`]). `None` for locally mounted iPods.
    pub fn device_fs(&self) -> Option<&dyn crate::device_fs::DeviceFs> {
        self.fs.as_deref()
    }

    /// The device root path used with [`Self::device_fs`] (e.g. `""` for
    /// AFC). Empty for locally mounted iPods.
    pub fn device_root(&self) -> &str {
        &self.device_root
    }

    /// Release the iPhone sync lock (if held) and drop the device
    /// filesystem. No-op for locally mounted iPods.
    pub fn close(&mut self) -> Result<()> {
        self.fs = None;
        #[cfg(feature = "iphone")]
        {
            self.database.stop_sync_if_active()?;
        }
        Ok(())
    }

    /// Host path of the mounted iPod.
    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    /// Detected iPod generation from the SysInfo model number.
    pub fn generation(&self) -> IpodGeneration {
        self.generation
    }

    /// Device capabilities, using SysInfoExtended artwork formats when present.
    pub fn capabilities(&self) -> DeviceCapabilities<'_> {
        match &self.extended {
            Some(props) => DeviceCapabilities::with_sysinfo(self.generation, props),
            None => DeviceCapabilities::new(self.generation),
        }
    }

    /// Outcome of the play-count import performed during [`Self::open`].
    pub fn playcounts_status(&self) -> &PlayCountsImportStatus {
        &self.playcounts
    }

    /// Artwork directory (`iPod_Control/Artwork`) on this device, if present.
    pub fn artwork_dir(&self) -> Option<PathBuf> {
        paths::get_artwork_dir(&self.mountpoint)
    }

    /// Number of `Fnn` music directories on the device.
    pub fn music_dirs(&self) -> usize {
        paths::musicdirs_number_by_mountpoint(&self.mountpoint)
    }

    /// Aggregate capacity/free space of the filesystem holding the mountpoint.
    pub fn storage_info(&self) -> std::io::Result<StorageInfo> {
        crate::storage::storage_info(&self.mountpoint)
    }

    /// Free space of one numbered music directory (`F<index>`).
    pub fn music_dir_storage_info(&self, index: usize) -> std::io::Result<StorageInfo> {
        crate::storage::music_dir_storage_info(&self.mountpoint, index)
    }

    /// Fetch a track's cover art for display, reading ArtworkDB pixels through
    /// the database's artwork cache (the `itdb_track_get_thumbnail` path).
    /// Positive `width`/`height` resize; zero or -1 keeps native size.
    pub fn track_cover(
        &self,
        track_id: u32,
        width: i32,
        height: i32,
    ) -> Result<Option<Arc<crate::image::OwnedThumbnailPixels>>> {
        self.database.track_get_thumbnail(track_id, width, height)
    }

    /// Parse the on-device PhotoDB for photo display, if present.
    pub fn photo_db(&self) -> Result<Option<PhotoDb>> {
        let Some(path) = paths::get_photodb_path(&self.mountpoint) else {
            return Ok(None);
        };
        Ok(Some(crate::artworkdb::parse_photo_db(&std::fs::read(path)?)?))
    }

    /// Run the full artwork write orchestration for tracks with pending
    /// artwork, equivalent to libgpod's `itdb_artwork_write` / sync path:
    ///
    /// 1. collect tracks with `pending_artwork` and assign each a unique
    ///    artwork ID,
    /// 2. generate `.ithmb` thumbnails in every device cover-art format,
    /// 3. install the files and the ArtworkDB into the artwork directory in
    ///    one transaction (append-only merge against the existing ArtworkDB,
    ///    or a fresh install when none exists),
    /// 4. update each track's `artwork_id` / `mhii_link` / `has_artwork`
    ///    in memory and clear its pending artwork.
    ///
    /// The iTunesDB itself is not rewritten here; persist the updated links
    /// with [`ItunesDb::write_to_mountpoint`]. Callers must prevent concurrent
    /// device sync, as with libgpod.
    pub fn sync_artwork(&mut self) -> Result<ArtworkSyncReport> {
        let artwork_dir = self.artwork_dir().ok_or_else(|| {
            ipod_err("artwork directory not found on mountpoint")
        })?;
        let pending: Vec<usize> = self
            .database
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.pending_artwork.is_some())
            .map(|(index, _)| index)
            .collect();
        if pending.is_empty() {
            return Ok(ArtworkSyncReport {
                artwork_dir,
                database_replaced: false,
                updates: Vec::new(),
            });
        }
        let mut seen = HashSet::new();
        for &index in &pending {
            let track = &self.database.tracks[index];
            if track.dbid == 0 || !seen.insert(track.dbid) {
                return Err(ipod_err(
                    "pending artwork requires a unique nonzero persistent track ID",
                ));
            }
        }
        let formats = self.capabilities().cover_art_formats();
        if formats.is_empty() {
            return Err(ipod_err("device has no supported artwork formats"));
        }
        let existing = paths::get_path(&artwork_dir, "ArtworkDB")
            .map(std::fs::read)
            .transpose()?;
        let mut next_id = existing
            .as_ref()
            .map(|bytes| crate::artworkdb::parse_photo_db(bytes))
            .transpose()?
            .map(|db| {
                db.photos
                    .iter()
                    .map(|image| image.id)
                    .max()
                    .unwrap_or(63)
                    .max(63)
            })
            .unwrap_or(63);
        let processor = crate::image::GdkThumbnailProcessor::from_environment()?;
        let timezone = self.database.tz_offset;
        let mut additions = Vec::with_capacity(pending.len());
        let mut updates = Vec::with_capacity(pending.len());
        for &index in &pending {
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| ipod_err("artwork ID overflow"))?;
            let track = &mut self.database.tracks[index];
            let thumb = track
                .pending_artwork
                .take()
                .expect("pending artwork was checked above");
            let creation_date = track
                .pending_artwork_timestamp
                .as_ref()
                .map_or(0, |time| i64::from(crate::itunesdb::unix_to_mac(time.unix_seconds, timezone)));
            additions.push(Artwork {
                id: next_id,
                dbid: track.dbid,
                creation_date,
                artwork_size: track
                    .artwork_size
                    .checked_add(u32::from(track.artwork_count))
                    .ok_or_else(|| ipod_err("track artwork size overflow"))?,
                thumbnail: Some(thumb),
                ..Default::default()
            });
            track.artwork_id = next_id;
            track.mhii_link = next_id;
            track.has_artwork = 1;
            updates.push(ArtworkLinkUpdate {
                track_dbid: track.dbid,
                artwork_id: next_id,
            });
        }
        let database_replaced = existing.is_some();
        if database_replaced {
            let merged = crate::artworkdb::merge_existing_artwork(
                &artwork_dir,
                &additions,
                &formats,
                &processor,
                256_000_000,
            )?;
            merged.install(&artwork_dir)?;
        } else {
            let generated = crate::artworkdb::generate_artwork(&additions, &formats, &processor)?;
            generated.install_new(&artwork_dir)?;
        }
        self.database.clear_artwork_cache();
        Ok(ArtworkSyncReport {
            artwork_dir,
            database_replaced,
            updates,
        })
    }

    /// Run the artwork write orchestration against a [`crate::device_fs::DeviceFs`]
    /// (e.g. an iPhone over AFC), equivalent to [`Self::sync_artwork`] but using
    /// device paths instead of local mountpoint paths.
    ///
    /// `fs` is the device filesystem; `device_root` is the root on that
    /// filesystem (e.g. `""` for AFC). The artwork directory is resolved via
    /// [`paths::get_artwork_dir_fs`].
    pub fn sync_artwork_fs(
        &mut self,
        fs: &dyn crate::device_fs::DeviceFs,
        device_root: &str,
    ) -> Result<ArtworkSyncReportFs> {
        let artwork_dir = paths::get_artwork_dir_fs(fs, device_root).ok_or_else(|| {
            ipod_err("artwork directory not found on device")
        })?;
        let pending: Vec<usize> = self
            .database
            .tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.pending_artwork.is_some())
            .map(|(index, _)| index)
            .collect();
        if pending.is_empty() {
            return Ok(ArtworkSyncReportFs {
                artwork_dir,
                database_replaced: false,
                updates: Vec::new(),
            });
        }
        let mut seen = HashSet::new();
        for &index in &pending {
            let track = &self.database.tracks[index];
            if track.dbid == 0 || !seen.insert(track.dbid) {
                return Err(ipod_err(
                    "pending artwork requires a unique nonzero persistent track ID",
                ));
            }
        }
        let formats = self.capabilities().cover_art_formats();
        if formats.is_empty() {
            return Err(ipod_err("device has no supported artwork formats"));
        }
        let existing = paths::get_path_fs(fs, &artwork_dir, "ArtworkDB")
            .map(|p| fs.read(&p).map_err(crate::Error::from))
            .transpose()?;
        let mut next_id = existing
            .as_ref()
            .map(|bytes| crate::artworkdb::parse_photo_db(bytes))
            .transpose()?
            .map(|db| {
                db.photos
                    .iter()
                    .map(|image| image.id)
                    .max()
                    .unwrap_or(63)
                    .max(63)
            })
            .unwrap_or(63);
        let processor = crate::image::GdkThumbnailProcessor::from_environment()?;
        let timezone = self.database.tz_offset;
        let mut additions = Vec::with_capacity(pending.len());
        let mut updates = Vec::with_capacity(pending.len());
        for &index in &pending {
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| ipod_err("artwork ID overflow"))?;
            let track = &mut self.database.tracks[index];
            let thumb = track
                .pending_artwork
                .take()
                .expect("pending artwork was checked above");
            let creation_date = track
                .pending_artwork_timestamp
                .as_ref()
                .map_or(0, |time| i64::from(crate::itunesdb::unix_to_mac(time.unix_seconds, timezone)));
            additions.push(Artwork {
                id: next_id,
                dbid: track.dbid,
                creation_date,
                artwork_size: track
                    .artwork_size
                    .checked_add(u32::from(track.artwork_count))
                    .ok_or_else(|| ipod_err("track artwork size overflow"))?,
                thumbnail: Some(thumb),
                ..Default::default()
            });
            track.artwork_id = next_id;
            track.mhii_link = next_id;
            track.has_artwork = 1;
            updates.push(ArtworkLinkUpdate {
                track_dbid: track.dbid,
                artwork_id: next_id,
            });
        }
        let database_replaced = existing.is_some();
        if database_replaced {
            let existing_bytes = existing.as_ref().unwrap();
            let mut reserved: std::collections::HashSet<String> = fs
                .list_dir(&artwork_dir)
                .map_err(crate::Error::from)?
                .into_iter()
                .map(|n| n.to_ascii_lowercase())
                .collect();
            // Also reserve filenames referenced by existing thumbnail records.
            let parsed = crate::artworkdb::parse_photo_db(existing_bytes)?;
            for image in &parsed.photos {
                if let Some(thumb) = image.thumbnail.as_ref() {
                    for item in thumb.ipod_items() {
                        if let Some(name) = item.filename.strip_prefix(':') {
                            reserved.insert(name.to_ascii_lowercase());
                        }
                    }
                }
            }
            let merged = crate::artworkdb::merge_existing_artwork_fs(
                existing_bytes,
                reserved,
                &additions,
                &formats,
                &processor,
                256_000_000,
            )?;
            merged.install_fs(fs, &artwork_dir)?;
        } else {
            let generated = crate::artworkdb::generate_artwork(&additions, &formats, &processor)?;
            generated.install_new_fs(fs, &artwork_dir)?;
        }
        self.database.clear_artwork_cache();
        Ok(ArtworkSyncReportFs {
            artwork_dir,
            database_replaced,
            updates,
        })
    }
}

/// Outcome of a successful [`IpodDevice::sync_artwork_fs`] run.
#[derive(Debug, Clone)]
pub struct ArtworkSyncReportFs {
    /// Artwork directory on the device where files were installed.
    pub artwork_dir: String,
    /// `true` when an existing ArtworkDB was replaced, `false` when fresh.
    pub database_replaced: bool,
    /// Per-track artwork links that were assigned.
    pub updates: Vec<ArtworkLinkUpdate>,
}
