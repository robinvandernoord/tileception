//! What config files and desktop settings have in common. Each has three
//! versions: the store's, this machine's, and the one last applied here. The
//! last one tells which side changed.

use std::path::PathBuf;

/// How something in the store and on this machine differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The store has it, and it was never applied here. What this machine
    /// has instead, if anything, is saved before it is replaced.
    New,
    /// Changed in the store since it was applied: applying is safe.
    ChangedInStore,
    /// Changed on this machine since it was applied: capture takes it, and
    /// applying leaves it alone.
    ChangedHere,
    /// Changed on both sides: neither applied nor captured.
    ChangedInBoth,
    /// Changed on this machine, in a way that capture cannot take. The reason
    /// says what to do instead.
    NotCapturable(String),
}

/// Everything that differs. What is the same on both sides is left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status<Name> {
    pub changes: Vec<(Name, State)>,
    /// What could not be compared, with the reason.
    pub failed: Vec<(Name, String)>,
}

impl<Name> Default for Status<Name> {
    fn default() -> Self {
        Status { changes: Vec::new(), failed: Vec::new() }
    }
}

impl<Name> Status<Name> {
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.failed.is_empty()
    }
}

/// What applying or capturing did. One failure does not stop the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report<Name> {
    pub done: Vec<Name>,
    /// Left alone, to not lose a change.
    pub skipped: Vec<(Name, State)>,
    pub failed: Vec<(Name, String)>,
    /// Copies of what was replaced without ever having been applied here.
    pub backup: Option<PathBuf>,
}

impl<Name> Default for Report<Name> {
    fn default() -> Self {
        Report { done: Vec::new(), skipped: Vec::new(), failed: Vec::new(), backup: None }
    }
}

impl<Name> Report<Name> {
    /// Nothing was left out.
    pub fn succeeded(&self) -> bool {
        self.skipped.is_empty() && self.failed.is_empty()
    }
}
