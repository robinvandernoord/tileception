//! Notes in the log when the compositor's memory jumps, so a jump can be
//! traced to what happened around it: the lines just before it, and what it
//! says about the heap (still in use, or freed and kept by the allocator).

use std::time::{Duration, Instant};

use smithay::reexports::calloop::{
    LoopHandle,
    timer::{TimeoutAction, Timer},
};

use crate::state::Tileception;

/// How often memory is looked at.
const EVERY: Duration = Duration::from_secs(2);
/// Growth worth a line in the log.
const JUMP: u64 = 200 * 1024 * 1024;

/// Watches the resident memory and logs each jump of [`JUMP`] or more past
/// the last level noted. Memory given back lowers that level, so growing
/// again is noted again.
pub fn watch(handle: &LoopHandle<'static, Tileception>) {
    let Some(start) = resident() else { return };
    tracing::info!("memory: {} at startup", mib(start));
    let mut noted = (start, Instant::now());
    let _ = handle.insert_source(Timer::from_duration(EVERY), move |_, _, state| {
        if let Some(now) = resident() {
            if let Some(line) = jump(noted.0, now) {
                tracing::warn!(
                    "memory: {line} in {:.0} s; {}; {}",
                    noted.1.elapsed().as_secs_f64(),
                    heap(),
                    state.memory_context(),
                );
                noted = (now, Instant::now());
            } else if now < noted.0 {
                noted = (now, Instant::now());
            }
        }
        TimeoutAction::ToDuration(EVERY)
    });
}

/// The line for growth from `before` to `now`, if it is a jump.
fn jump(before: u64, now: u64) -> Option<String> {
    (now >= before.saturating_add(JUMP)).then(|| format!("grew {} to {}", mib(now - before), mib(now)))
}

/// Resident memory in bytes, from `/proc/self/status`.
fn resident() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    resident_in(&status)
}

fn resident_in(status: &str) -> Option<u64> {
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib * 1024)
}

/// What the allocator holds: in use, or freed and not yet given back.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn heap() -> String {
    // SAFETY: mallinfo2 only reads the allocator's counters.
    #[allow(unsafe_code, reason = "glibc's allocator counters have no safe wrapper")]
    let info = unsafe { libc::mallinfo2() };
    format!(
        "heap {} in use, {} freed but kept, {} in mappings",
        mib(info.uordblks as u64),
        mib(info.fordblks as u64),
        mib(info.hblkhd as u64)
    )
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn heap() -> String {
    "heap unknown".to_owned()
}

fn mib(bytes: u64) -> String {
    format!("{} MiB", bytes / (1024 * 1024))
}

impl Tileception {
    /// What might hold memory, for the line about a jump.
    fn memory_context(&self) -> String {
        let caches = self.cache_status();
        let caches = caches.lines().last().unwrap_or_default().split_whitespace().skip(1).collect::<Vec<_>>().join(" ");
        format!("{} windows, image caches {caches}", self.windows.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_resident_memory() {
        let status = "Name:\ttileception\nVmPeak:\t  900 kB\nVmRSS:\t 5803144 kB\nRssAnon:\t 1 kB\n";
        assert_eq!(resident_in(status), Some(5_803_144 * 1024));
        assert_eq!(resident_in("Name:\tx\n"), None);
    }

    #[test]
    fn notes_only_jumps() {
        let mib = 1024 * 1024;
        assert_eq!(jump(100 * mib, 299 * mib), None);
        assert_eq!(jump(100 * mib, 300 * mib).as_deref(), Some("grew 200 MiB to 300 MiB"));
        assert_eq!(jump(500 * mib, 100 * mib), None);
    }
}
