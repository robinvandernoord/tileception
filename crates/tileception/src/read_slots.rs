//! A bound on file reads running on threads of their own. A read of a file
//! on a stalled filesystem cannot be stopped, so its thread stays for as long
//! as the filesystem does; without a bound every retry would add another.
//! What was read waits in memory for the event loop, so a read keeps its place
//! until the event loop takes the result.

use std::sync::Arc;

/// Room for a number of reads at a time.
pub(crate) struct ReadSlots {
    /// Shared with every slot in use, which its count tells.
    used: Arc<()>,
    most: usize,
}

/// One read's place, free again when dropped. It goes along with the result.
pub(crate) struct ReadSlot {
    _used: Arc<()>,
}

impl ReadSlots {
    pub(crate) fn new(most: usize) -> Self {
        Self { used: Arc::new(()), most }
    }

    /// A place for one more read, or an error that says to try again later.
    pub(crate) fn take(&self) -> Result<ReadSlot, String> {
        let used = Arc::strong_count(&self.used) - 1;
        if used >= self.most {
            return Err(format!("busy: {used} earlier file reads have not finished; try again later"));
        }
        Ok(ReadSlot { _used: self.used.clone() })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn a_full_set_refuses_until_a_read_finishes() {
        let slots = ReadSlots::new(2);
        let first = slots.take().unwrap();
        let _second = slots.take().unwrap();
        assert!(slots.take().err().unwrap().starts_with("busy: 2 earlier"));
        drop(first);
        let _third = slots.take().unwrap();
        assert!(slots.take().is_err());
    }
}
