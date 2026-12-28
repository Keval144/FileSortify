//! Bounded O(1) dirty-path queue used by `hybrid` mode.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Drained snapshot of dirty paths ready for a scheduled sweep tick.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DirtyBatch {
    /// Unique candidate file paths changed since the previous tick.
    pub paths: HashSet<PathBuf>,
    /// `true` when the queue overflowed or the OS watcher requested a rescan.
    pub needs_full_rescan: bool,
}

/// Bounded set of candidate paths marked dirty by OS notifications.
///
/// Never performs sorting or heavy I/O when events arrive. If the number of
/// unique changed entries exceeds `cap` (for example during a large archive
/// extraction), the set is cleared and `needs_full_rescan` is raised to keep
/// memory strictly bounded.
#[derive(Debug, Clone)]
pub struct DirtyQueue {
    cap: usize,
    paths: HashSet<PathBuf>,
    needs_full_rescan: bool,
}

impl DirtyQueue {
    /// Create a queue holding at most `cap` unique paths before escalating to a full rescan.
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            paths: HashSet::new(),
            needs_full_rescan: true, // Always perform an initial scan on startup.
        }
    }

    /// Mark a candidate path dirty in O(1) time.
    pub fn insert(&mut self, path: PathBuf) {
        if self.needs_full_rescan {
            return;
        }
        if self.paths.contains(&path) {
            return;
        }
        if self.paths.len() >= self.cap {
            self.paths.clear();
            self.needs_full_rescan = true;
            return;
        }
        self.paths.insert(path);
    }

    /// Request a full top-level rescan on the next tick and drop buffered paths.
    pub fn mark_full_rescan(&mut self) {
        self.paths.clear();
        self.needs_full_rescan = true;
    }

    /// Atomically take all buffered paths and reset the overflow flag.
    pub fn drain(&mut self) -> DirtyBatch {
        let needs_full_rescan = self.needs_full_rescan;
        self.needs_full_rescan = false;
        DirtyBatch {
            paths: std::mem::take(&mut self.paths),
            needs_full_rescan,
        }
    }

    /// Number of buffered unique paths.
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// Whether the queue currently holds no paths.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Whether the next tick will perform a full top-level rescan.
    pub fn needs_full_rescan(&self) -> bool {
        self.needs_full_rescan
    }

    /// Check whether `path` is a direct child inside one of the known watched roots
    /// and is not inside a top-level category directory created by `FileSortify`.
    pub fn is_direct_candidate(
        path: &Path,
        root: &Path,
        category_dirs_lower: &HashSet<String>,
    ) -> bool {
        if path.parent() != Some(root) {
            return false;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        !category_dirs_lower.contains(&name.to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflows_to_full_rescan_when_cap_exceeded() {
        let mut q = DirtyQueue::new(3);
        // Drain initial startup rescan flag first.
        let initial = q.drain();
        assert!(initial.needs_full_rescan);

        q.insert(PathBuf::from("/dl/a.pdf"));
        q.insert(PathBuf::from("/dl/b.pdf"));
        q.insert(PathBuf::from("/dl/c.pdf"));
        assert!(!q.needs_full_rescan());
        assert_eq!(q.len(), 3);

        // Duplicate insert must not overflow.
        q.insert(PathBuf::from("/dl/a.pdf"));
        assert!(!q.needs_full_rescan());

        // Fourth unique item exceeds cap -> clears set & flags full rescan.
        q.insert(PathBuf::from("/dl/d.pdf"));
        assert!(q.needs_full_rescan());
        assert_eq!(q.len(), 0);

        let batch = q.drain();
        assert!(batch.needs_full_rescan);
        assert_eq!(batch.paths, HashSet::new());
        assert!(!q.needs_full_rescan());
    }
}
