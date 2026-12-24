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

//! Chapter data model.
//!
//! Ports `gtkpod-libgpod/src/itdb_chapterdata.c`.
//! Chapter data is embedded in tracks that support chapter navigation
//! (audiobooks, enhanced podcasts).

/// One chapter within a track.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Chapter {
    /// Start time of this chapter in milliseconds.
    /// libgpod coerces a zero startpos to 1 on insertion.
    pub startpos: u32,
    pub chaptertitle: Option<String>,
}

impl Chapter {
    pub fn new(startpos: u32, chaptertitle: impl Into<String>) -> Self {
        Self {
            startpos: if startpos == 0 { 1 } else { startpos },
            chaptertitle: Some(chaptertitle.into()),
        }
    }
}

/// Ordered list of chapters attached to a track.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChapterData {
    pub chapters: Vec<Chapter>,
}

impl ChapterData {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a chapter, mirroring `itdb_chapterdata_add_chapter`.
    pub fn add_chapter(&mut self, startpos: u32, chaptertitle: impl Into<String>) {
        self.chapters.push(Chapter::new(startpos, chaptertitle));
    }

    pub fn remove_chapter(&mut self, index: usize) {
        drop(self.unlink_chapter(index));
    }

    /// Detach a chapter without freeing it, preserving the order of the rest.
    pub fn unlink_chapter(&mut self, index: usize) -> Option<Chapter> {
        (index < self.chapters.len()).then(|| self.chapters.remove(index))
    }

    pub fn is_empty(&self) -> bool {
        self.chapters.is_empty()
    }
}

/// Build the chapter blob stored alongside audiobook tracks, equivalent to
/// libgpod's `itdb_chapterdata_build_chapter_blob_internal`.
///
/// The blob is a big-endian QuickTime `sean` atom with one `chap` child per
/// chapter and a trailing `hedr` sentinel, without the surrounding MHOD
/// header (the writer prepends that when serializing MHOD type 17).
pub fn build_chapter_blob(chapters: &ChapterData) -> Vec<u8> {
    crate::itunesdb::sqlite_chapter_blob(chapters)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_remove_chapters() {
        let mut cd = ChapterData::new();
        cd.add_chapter(0, "Intro");
        cd.add_chapter(60_000, "Chapter 1");
        cd.add_chapter(180_000, "Chapter 2");

        // startpos=0 is coerced to 1, matching libgpod behavior.
        assert_eq!(cd.chapters[0].startpos, 1);
        assert_eq!(cd.chapters[1].startpos, 60_000);
        assert_eq!(cd.chapters.len(), 3);

        cd.remove_chapter(0);
        assert_eq!(cd.chapters.len(), 2);
        assert_eq!(cd.chapters[0].startpos, 60_000);
    }

    #[test]
    fn unlink_preserves_order_and_transfers_the_selected_chapter() {
        let mut cd = ChapterData::new();
        cd.add_chapter(0, "Intro");
        cd.add_chapter(20, "Encore");
        cd.add_chapter(20, "Finale");
        assert_eq!(cd.unlink_chapter(3), None);
        let detached = cd.unlink_chapter(1).unwrap();
        assert_eq!(
            cd.chapters,
            [Chapter::new(1, "Intro"), Chapter::new(20, "Finale")]
        );
        drop(cd);
        assert_eq!(detached, Chapter::new(20, "Encore"));
    }

    #[test]
    fn clone_preserves_all_fields() {
        let mut cd = ChapterData::new();
        cd.add_chapter(1000, "A");
        let dup = cd.clone();
        assert_eq!(cd, dup);
    }

    #[test]
    fn build_chapter_blob_emits_sean_atom_with_chap_and_hedr() {
        let mut cd = ChapterData::new();
        cd.add_chapter(0, "Intro");
        cd.add_chapter(60_000, "Chapter 1");
        let blob = build_chapter_blob(&cd);
        // Payload starts after the drained 24-byte MHOD header: three LE zero
        // words, then the big-endian sean atom.
        assert_eq!(&blob[..12], &[0; 12]);
        let total = u32::from_be_bytes(blob[12..16].try_into().unwrap());
        assert_eq!(total as usize, blob.len() - 12);
        assert_eq!(&blob[16..20], b"sean");
        // Two chapters plus the hedr sentinel.
        let children = u32::from_be_bytes(blob[24..28].try_into().unwrap());
        assert_eq!(children, 3);
        assert!(blob.windows(4).any(|w| w == b"chap"));
        assert!(blob.windows(4).any(|w| w == b"hedr"));
        // startpos=0 was coerced to 1, stored big-endian inside the chap atom
        // (chap total_len at +0x20, "chap" at +0x24, startpos at +0x28).
        let startpos = u32::from_be_bytes(blob[40..44].try_into().unwrap());
        assert_eq!(startpos, 1);
    }
}
