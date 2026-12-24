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
}
