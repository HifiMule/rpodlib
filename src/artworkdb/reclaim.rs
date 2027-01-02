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

use super::adb_err;
use crate::sysinfo::ArtworkFormat;
use crate::{Artwork, IpodThumbItem, Result, Thumb};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// A regular file in the Artwork directory that the new ArtworkDB no longer uses.
pub(crate) struct RetiredThumbnail {
    name: String,
    metadata: Metadata,
}

impl RetiredThumbnail {
    fn matches(&self, current: &Metadata) -> bool {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let previous = &self.metadata;
        #[cfg(unix)]
        if (
            previous.dev(),
            previous.ino(),
            previous.ctime(),
            previous.ctime_nsec(),
        ) != (
            current.dev(),
            current.ino(),
            current.ctime(),
            current.ctime_nsec(),
        ) {
            return false;
        }
        #[cfg(not(unix))]
        if previous.created().ok() != current.created().ok() {
            return false;
        }
        current.is_file()
            && previous.len() == current.len()
            && previous.modified().ok() == current.modified().ok()
    }

    pub(crate) fn checked_path(&self, directory: &Path) -> io::Result<PathBuf> {
        let path = directory.join(&self.name);
        if self.matches(&fs::symlink_metadata(&path)?) {
            Ok(path)
        } else {
            Err(io::Error::other(format!(
                "thumbnail {} changed during artwork write",
                path.display()
            )))
        }
    }
}

struct CompactedThumbnail {
    filename: String,
    source: usize,
    stride: u64,
    offsets: BTreeMap<u32, u32>,
}

#[derive(Default)]
pub(crate) struct ArtworkReclamation {
    pub(crate) retired: Vec<RetiredThumbnail>,
    compacted: BTreeMap<String, CompactedThumbnail>,
}

impl ArtworkReclamation {
    pub(crate) fn filenames(&self) -> impl Iterator<Item = &str> {
        self.compacted.values().map(|plan| plan.filename.as_str())
    }

    pub(crate) fn stage(&self, directory: &Path, staging: &Path) -> Result<()> {
        for plan in self.compacted.values() {
            let snapshot = &self.retired[plan.source];
            let mut source = File::open(snapshot.checked_path(directory)?)?;
            if !snapshot.matches(&source.metadata()?) {
                return Err(adb_err("thumbnail changed before compaction"));
            }
            let mut target = File::create_new(staging.join(&plan.filename[1..]))?;
            for &offset in plan.offsets.keys() {
                source.seek(SeekFrom::Start(u64::from(offset)))?;
                if io::copy(&mut (&mut source).take(plan.stride), &mut target)? != plan.stride {
                    return Err(adb_err("thumbnail slot was truncated during compaction"));
                }
            }
            if !snapshot.matches(&source.metadata()?) {
                return Err(adb_err("thumbnail changed during compaction"));
            }
            target.sync_all()?;
        }
        Ok(())
    }

    pub(crate) fn rebase(&self, records: &mut [Artwork]) -> Result<()> {
        if self.compacted.is_empty() {
            return Ok(());
        }
        for image in records {
            if let Some(Thumb::Ipod { items, .. }) = &mut image.thumbnail {
                for item in items {
                    let Some(name) = item.filename.strip_prefix(':') else {
                        continue;
                    };
                    let name = name.to_ascii_lowercase();
                    if let Some(plan) = self.compacted.get(&name) {
                        item.offset = *plan
                            .offsets
                            .get(&item.offset)
                            .ok_or_else(|| adb_err("missing compacted thumbnail offset"))?;
                        item.filename.clone_from(&plan.filename);
                    }
                }
            }
        }
        Ok(())
    }
}

pub(super) fn thumbnail_format(name: &str) -> Option<i32> {
    let (format, index) = name
        .strip_prefix('f')?
        .strip_suffix(".ithmb")?
        .split_once('_')?;
    if format.is_empty()
        || index.is_empty()
        || !format.bytes().all(|byte| byte.is_ascii_digit())
        || !index.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    format.parse().ok()
}

fn live_slots(
    items: &[&IpodThumbItem],
    format: &ArtworkFormat,
    length: u64,
) -> Option<(u64, BTreeSet<u32>)> {
    let payload = items.first()?.size;
    let stride = u64::from(payload.max(format.padding.try_into().unwrap_or(0)));
    if payload == 0 || !length.is_multiple_of(stride) {
        return None;
    }
    let mut offsets = BTreeSet::new();
    for item in items {
        let offset = u64::from(item.offset);
        if item.format_id != format.format_id
            || item.size != payload
            || !offset.is_multiple_of(stride)
            || offset + stride > length
        {
            return None;
        }
        offsets.insert(item.offset);
    }
    Some((stride, offsets))
}

/// `limit`: how many bytes may be compacted. Other files keep their gaps.
pub(crate) fn plan<'a>(
    directory: &Path,
    artwork: impl Iterator<Item = &'a Artwork>,
    formats: &[ArtworkFormat],
    mut limit: u64,
) -> Result<ArtworkReclamation> {
    let mut live: HashMap<String, Vec<_>> = HashMap::new();
    for item in artwork
        .filter_map(|image| image.thumbnail.as_ref())
        .flat_map(Thumb::ipod_items)
    {
        let Some(name) = item.filename.strip_prefix(':').map(str::to_ascii_lowercase) else {
            return Ok(ArtworkReclamation::default());
        };
        // A nonstandard path can alias one of the files below. Leave storage
        // alone when the live references cannot be matched by basename.
        if thumbnail_format(&name).is_none() {
            return Ok(ArtworkReclamation::default());
        }
        live.entry(name).or_default().push(item);
    }

    let mut entries = BTreeMap::new();
    let mut reserved = HashSet::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if let Ok(name) = entry.file_name().into_string() {
            let key = name.to_ascii_lowercase();
            if live.contains_key(&key) && !entry.file_type()?.is_file() {
                // A live symlink can point at an otherwise unreferenced slot.
                return Ok(ArtworkReclamation::default());
            }
            if !reserved.insert(key.clone()) {
                // A case collision makes the on-device reference ambiguous.
                entries.remove(&key);
            } else if let Some(format) = thumbnail_format(&key)
                .and_then(|id| formats.iter().find(|format| format.format_id == id))
            {
                entries.insert(key, (name, format));
            }
        }
    }
    reserved.extend(live.keys().cloned());
    let mut result = ArtworkReclamation::default();
    for (key, (name, format)) in entries {
        let metadata = fs::symlink_metadata(directory.join(&name))?;
        if !metadata.is_file() {
            continue;
        }
        if let Some(items) = live.get(&key) {
            let Some((stride, offsets)) = live_slots(items, format, metadata.len()) else {
                continue;
            };
            let compacted = offsets.len() as u64 * stride;
            if compacted == metadata.len() || compacted > limit {
                continue;
            }
            limit -= compacted;
            let filename = (1..=u32::MAX)
                .map(|index| format!("F{}_{index}.ithmb", format.format_id))
                .find(|name| reserved.insert(name.to_ascii_lowercase()))
                .ok_or_else(|| adb_err("thumbnail file index overflow"))?;
            let offsets = offsets
                .into_iter()
                .enumerate()
                .map(|(index, source)| {
                    let destination = u32::try_from(index as u64 * stride)
                        .map_err(|_| adb_err("thumbnail offset overflow"))?;
                    Ok((source, destination))
                })
                .collect::<Result<_>>()?;
            result.compacted.insert(
                key,
                CompactedThumbnail {
                    filename: format!(":{filename}"),
                    source: result.retired.len(),
                    stride,
                    offsets,
                },
            );
        }
        result.retired.push(RetiredThumbnail { name, metadata });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_write_compacts_no_more_than_the_limit() {
        let directory = tempfile_directory();
        let model = crate::DeviceCapabilities::new(crate::IpodGeneration::Video1);
        let mut format = model.cover_art_formats()[0].clone();
        (format.format_id, format.padding) = (1, 0);
        // Two files of two slots, each with one live slot, and one dead file.
        for name in ["F1_1.ithmb", "F1_2.ithmb", "F1_3.ithmb"] {
            fs::write(directory.join(name), [7; 16]).unwrap();
        }
        let artwork = [1, 2].map(|index| Artwork {
            thumbnail: Some(Thumb::Ipod {
                items: vec![IpodThumbItem {
                    format_id: 1,
                    filename: format!(":F1_{index}.ithmb"),
                    size: 8,
                    ..Default::default()
                }],
                rotation: 0,
            }),
            ..Default::default()
        });
        for (limit, compacted, retired) in [(7, 0, 1), (8, 1, 2), (15, 1, 2), (16, 2, 3)] {
            let plan = plan(
                &directory,
                artwork.iter(),
                std::slice::from_ref(&format),
                limit,
            )
            .unwrap();
            assert_eq!(plan.filenames().count(), compacted, "{limit}");
            assert_eq!(plan.retired.len(), retired, "{limit}");
        }
        fs::remove_dir_all(directory).unwrap();
    }

    fn tempfile_directory() -> PathBuf {
        let name = format!("rpodlib-compaction-limit-{}", std::process::id());
        let directory = std::env::temp_dir().join(name);
        fs::create_dir(&directory).unwrap();
        directory
    }
}
