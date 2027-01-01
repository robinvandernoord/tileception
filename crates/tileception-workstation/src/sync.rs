//! Shared sync types for config files and desktop settings. Compare the store and local versions
//! with the last-applied version to tell which side changed.

use std::path::PathBuf;

/// How the store and local versions differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// The store has a version that has never been applied here. Apply backs up any local version
    /// before replacing it.
    New,
    /// Only the store changed since the last apply. Applying is safe.
    ChangedInStore,
    /// Only the local version changed since the last apply. Capture records it and apply leaves it
    /// alone.
    ChangedHere,
    /// Both sides changed. Apply and capture skip the entry.
    ChangedInBoth,
    /// Capture cannot record this local change. The reason gives the next step.
    NotCapturable(String),
}

/// Differences between the store and local versions.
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

/// Apply or capture results. A failure leaves the remaining entries eligible to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report<Name> {
    pub done: Vec<Name>,
    /// Entries skipped to preserve changes.
    pub skipped: Vec<(Name, State)>,
    pub failed: Vec<(Name, String)>,
    /// Backups of local entries replaced on their first apply.
    pub backup: Option<PathBuf>,
}

impl<Name> Default for Report<Name> {
    fn default() -> Self {
        Report { done: Vec::new(), skipped: Vec::new(), failed: Vec::new(), backup: None }
    }
}

impl<Name> Report<Name> {
    /// Returns whether every entry was processed.
    pub fn succeeded(&self) -> bool {
        self.skipped.is_empty() && self.failed.is_empty()
    }
}
