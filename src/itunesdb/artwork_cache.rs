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

//! One immutable ArtworkDB index per mounted database.
mod pixels;
use super::itunes_err;
use crate::{Artwork, Result, Thumb};
use std::collections::HashMap;
use std::fs;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

#[derive(Clone, PartialEq)]
struct Stamp {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: Option<SystemTime>,
}

impl Stamp {
    fn read(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata(path)?;
        if !meta.is_file() {
            return Err(itunes_err("artwork source is not a regular file"));
        }
        Ok(Self {
            path: path.to_owned(),
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created().ok(),
        })
    }
}

pub(super) struct Index {
    stamp: Stamp,
    pub(super) photos: Vec<Arc<Artwork>>,
    // A present key with no position represents multiple matching records.
    by_id: HashMap<u32, Option<usize>>,
    by_owner: HashMap<u64, Option<usize>>,
}

impl Index {
    fn new(stamp: Stamp, photos: Vec<Arc<Artwork>>) -> Self {
        let mut by_id = HashMap::with_capacity(photos.len());
        let mut by_owner = HashMap::with_capacity(photos.len());
        for (i, image) in photos.iter().enumerate() {
            by_id
                .entry(image.id)
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
            by_owner
                .entry(image.dbid)
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
        }
        Self {
            stamp,
            photos,
            by_id,
            by_owner,
        }
    }

    pub(super) fn thumbnail(&self, id: u32, owner: u64) -> Result<Option<&Thumb>> {
        let entry = if id != 0 {
            self.by_id.get(&id)
        } else {
            self.by_owner.get(&owner)
        };
        match entry {
            None => Ok(None),
            Some(None) => Err(itunes_err("ambiguous track artwork reference")),
            Some(Some(i)) => Ok(self.photos[*i].thumbnail.as_ref()),
        }
    }
}

/// Accounted thumbnail memory for one database, sampled atomically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbnailMemoryUsage {
    /// None preserves the original 32 MiB LRU and unbudgeted active retrieval.
    pub limit_bytes: Option<NonZeroUsize>,
    /// Total active reservations: logical RGB output (including delivery)
    /// and temporary native working bytes. Identical admitted outputs share
    /// one database charge. The field name is retained for
    /// compatibility with the original output-only accounting.
    pub active_rgb_bytes: usize,
    /// Retained LRU pixel capacity and source-key bytes.
    pub cached_bytes: usize,
}

/// Runtime-only artwork cache. Clones share the initial index snapshot and
/// start with empty, independent pixel caches.
#[derive(Default)]
pub struct ArtworkCache {
    index: Mutex<Option<Arc<Index>>>,
    pixels: pixels::PixelCache,
}

impl std::fmt::Debug for ArtworkCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtworkCache").finish_non_exhaustive()
    }
}

impl Clone for ArtworkCache {
    fn clone(&self) -> Self {
        Self {
            index: Mutex::new(self.current()),
            pixels: pixels::PixelCache::with_limit(self.pixels.limit()),
        }
    }
}

pub(super) use pixels::{LeasedPixels, SharedOutputPermit};

impl ArtworkCache {
    pub(super) fn memory_usage(&self) -> ThumbnailMemoryUsage {
        self.pixels.usage()
    }

    pub(super) fn memory_limit(&self) -> Option<NonZeroUsize> {
        self.pixels.limit()
    }

    pub(super) fn set_memory_limit(&mut self, limit: Option<NonZeroUsize>) {
        self.pixels.set_limit(limit);
    }

    pub(super) fn wake_budget_waiters(&self) {
        self.pixels.wake_waiters();
    }

    pub(super) fn current(&self) -> Option<Arc<Index>> {
        self.index.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(super) fn clear(&self) {
        let mut slot = self.index.lock().unwrap_or_else(|e| e.into_inner());
        *slot = None;
        self.clear_pixels();
    }

    pub(super) fn load(&self, root: &Path) -> Result<Option<Arc<Index>>> {
        // Serialize cold reads so simultaneous previews parse the same file once.
        // The guard is released before looking up or decoding any thumbnail.
        let mut slot = self.index.lock().unwrap_or_else(|e| e.into_inner());
        let Some(path) = crate::paths::get_artworkdb_path(root) else {
            if slot.take().is_some() {
                self.clear_pixels();
            }
            return Ok(None);
        };
        let stamp = match Stamp::read(&path) {
            Ok(stamp) => stamp,
            Err(error) => {
                if slot.take().is_some() {
                    self.clear_pixels();
                }
                return Err(error);
            }
        };
        if let Some(index) = slot.as_ref().filter(|index| index.stamp == stamp) {
            return Ok(Some(Arc::clone(index)));
        }
        if slot.take().is_some() {
            self.clear_pixels();
        }
        let data = fs::read(&path)?;
        if data.len() as u64 != stamp.len || Stamp::read(&path)? != stamp {
            return Err(itunes_err("ArtworkDB changed while reading thumbnails"));
        }
        let photos = crate::artworkdb::parse_photo_db(&data)?.photos;
        let index = Arc::new(Index::new(stamp, photos));
        if index.stamp.modified.is_some() {
            *slot = Some(Arc::clone(&index));
        }
        Ok(Some(index))
    }
}
