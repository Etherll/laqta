//! The edits the windows make to history entries, and the lookups Lens makes. New entries come from the task-event
//! subscriber in `laqta-library` (ADR 018) and reads go through its query functions. The windows make the edits
//! straight on the store, so the application needs only these two writes; the one other read it makes is
//! `HistoryLookup`, for Lens's similar captures.

use std::path::{Path, PathBuf};

use crate::PortError;

/// Changes to an existing history entry. The calls block on the database, so the application runs them on
/// `Spawner::run_blocking`. An unknown id is not an error.
pub trait HistoryEdit: Send + Sync {
    /// Replaces the tags of an entry.
    fn set_tags(&self, id: i64, tags: &[String]) -> Result<(), PortError>;
    /// Removes the entry. The file it names stays where it is.
    fn delete(&self, id: i64) -> Result<(), PortError>;
}

/// A history entry whose fingerprint is near the one Lens asked about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarEntry {
    pub id: i64,
    pub path: PathBuf,
    /// The Hamming distance between the two perceptual fingerprints.
    pub distance: u32,
}

/// Perceptual fingerprints of the history's images, for Lens's similar captures. The calls block on the database,
/// so the application runs them on `Spawner::run_blocking`. An unknown id is not an error.
pub trait HistoryLookup: Send + Sync {
    /// Image entries with no fingerprint yet, newest first, at most `limit`.
    fn unfingerprinted(&self, limit: usize) -> Result<Vec<(i64, PathBuf)>, PortError>;
    /// Stores the perceptual fingerprint of entry `id`, worked out from the file at `path`, replacing any earlier one.
    /// Nothing is stored when the entry no longer names that file: SQLite gives a new entry the id of a deleted newest
    /// one.
    fn set_fingerprint(&self, id: i64, path: &Path, phash: u64) -> Result<(), PortError>;
    /// Drops the fingerprint of every entry that names `path`, whose file was written again, so the next Lens reads it.
    fn forget_fingerprint(&self, path: &Path) -> Result<(), PortError>;
    /// Entries within `max_distance` of `phash`: nearest first, then newest first, at most `limit`.
    fn similar(&self, phash: u64, max_distance: u32, limit: usize) -> Result<Vec<SimilarEntry>, PortError>;
}
