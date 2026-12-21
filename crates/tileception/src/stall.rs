//! Notes in the log when the compositor's thread stops answering, and what
//! it was doing meanwhile, so a freeze that cannot be reproduced at will can
//! still be traced to its cause.
//!
//! The compositor's loop sends a beat every [`BEAT`]. A watcher thread waits
//! for each one; once a beat is [`LATE`], it looks at the compositor's thread
//! in `/proc` every [`LOOK`] until the beats come back, then writes one line:
//! how long the thread was gone, in which state the kernel kept it (running,
//! waiting in a system call, or stalled in a page fault), the page faults it
//! took, the CPU time it used, the pressure on the whole system, and how much
//! of the login session's memory protection was in use.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc::{RecvTimeoutError, channel},
    time::{Duration, Instant},
};

use smithay::reexports::calloop::{
    LoopHandle,
    timer::{TimeoutAction, Timer},
};

use crate::state::Tileception;

/// How often the compositor's loop says it is alive.
const BEAT: Duration = Duration::from_millis(250);
/// How long past a beat's time the watcher waits before it looks.
const LATE: Duration = Duration::from_millis(250);
/// How often the watcher looks at the thread while it is gone.
const LOOK: Duration = Duration::from_millis(50);

/// Starts the beats on `handle`'s loop, which must run on the calling
/// thread, and the thread that watches them.
pub fn watch(handle: &LoopHandle<'static, Tileception>) {
    let Some(task) = own_task() else {
        tracing::debug!("stall watch off: no /proc/thread-self");
        return;
    };
    let (beats, heard) = channel::<()>();
    let inserted = handle.insert_source(Timer::from_duration(BEAT), move |_, _, _| {
        let _ = beats.send(());
        TimeoutAction::ToDuration(BEAT)
    });
    if inserted.is_err() {
        return;
    }
    let started = std::thread::Builder::new().name("stall-watch".into()).spawn(move || {
        let mut last = Instant::now();
        loop {
            match heard.recv_timeout(BEAT + LATE) {
                Ok(()) => last = Instant::now(),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    let mut stall = Stall::begin(&task);
                    let ended = loop {
                        stall.look(&task);
                        match heard.recv_timeout(LOOK) {
                            Ok(()) => break true,
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => break false,
                        }
                    };
                    // The beat due at `last + BEAT` came this late.
                    let gone = last.elapsed().saturating_sub(BEAT);
                    tracing::warn!("{}", stall.line(&task, gone));
                    if !ended {
                        return;
                    }
                    last = Instant::now();
                }
            }
        }
    });
    if let Err(error) = started {
        tracing::warn!("stall watch off: {error}");
    }
}

/// `/proc/self/task/<id>` of the calling thread.
fn own_task() -> Option<PathBuf> {
    let link = std::fs::read_link("/proc/thread-self").ok()?;
    let id = link.file_name()?;
    Some(PathBuf::from("/proc/self/task").join(id))
}

/// What the watcher saw while the compositor's thread was gone.
struct Stall {
    /// The thread's counters when the watcher first looked.
    first: Option<Counters>,
    /// How often each state was seen, such as `waiting in futex`.
    seen: BTreeMap<String, u32>,
    /// The session cgroup's `low` events when the watcher first looked.
    low_events: Option<u64>,
}

impl Stall {
    fn begin(task: &std::path::Path) -> Self {
        Self {
            first: counters(task),
            seen: BTreeMap::new(),
            low_events: session_memory().and_then(|memory| memory.low_events),
        }
    }

    fn look(&mut self, task: &std::path::Path) {
        let state = read(task, "stat").and_then(|stat| parse_stat(&stat)).map(|counters| counters.state);
        let syscall = read(task, "syscall");
        let wchan = read(task, "wchan");
        let what = doing(state, syscall.as_deref(), wchan.as_deref());
        *self.seen.entry(what).or_default() += 1;
    }

    fn line(&self, task: &std::path::Path, gone: Duration) -> String {
        let mut line = format!("stall: compositor thread did not answer for {:.2} s", gone.as_secs_f64());
        line.push_str("; ");
        line.push_str(&seen(&self.seen));
        if let (Some(first), Some(last)) = (&self.first, counters(task)) {
            line.push_str(&format!(
                "; {} major and {} minor page faults, {:.2} s on a CPU",
                last.major_faults.saturating_sub(first.major_faults),
                last.minor_faults.saturating_sub(first.minor_faults),
                last.cpu_ticks.saturating_sub(first.cpu_ticks) as f64 / ticks_per_second(),
            ));
        }
        let pressure: Vec<String> = ["cpu", "memory", "io"]
            .into_iter()
            .filter_map(|kind| {
                let text = std::fs::read_to_string(format!("/proc/pressure/{kind}")).ok()?;
                Some(format!("{kind} {}", some_avg10(&text)?))
            })
            .collect();
        if !pressure.is_empty() {
            line.push_str(&format!("; pressure (avg10, % of time) {}", pressure.join(", ")));
        }
        if let Some(memory) = session_memory() {
            line.push_str(&format!("; {}", memory.describe(self.low_events)));
        }
        line
    }
}

fn read(task: &std::path::Path, file: &str) -> Option<String> {
    std::fs::read_to_string(task.join(file)).ok()
}

/// The fields of `/proc/<pid>/task/<tid>/stat` the line uses.
#[derive(Debug, PartialEq, Eq)]
struct Counters {
    state: char,
    minor_faults: u64,
    major_faults: u64,
    /// User and system time, in clock ticks.
    cpu_ticks: u64,
}

fn counters(task: &std::path::Path) -> Option<Counters> {
    parse_stat(&read(task, "stat")?)
}

fn parse_stat(stat: &str) -> Option<Counters> {
    // The command name, in parentheses, may itself hold spaces and ')'.
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // Fields after the name, counted from 0: state, then ppid, …; minflt is
    // stat field 10, so 7 here; majflt 9, utime 11, stime 12.
    let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
    Some(Counters {
        state: fields.first()?.chars().next()?,
        minor_faults: number(7)?,
        major_faults: number(9)?,
        cpu_ticks: number(11)? + number(12)?,
    })
}

fn ticks_per_second() -> f64 {
    // Linux has reported times in /proc in units of USER_HZ, 100 on every
    // architecture it supports, since 2.6.
    100.0
}

/// One word for what the thread was doing, from its state, its
/// `syscall` file and its `wchan` (the kernel function it sleeps in).
fn doing(state: Option<char>, syscall: Option<&str>, wchan: Option<&str>) -> String {
    let wchan = wchan.map(str::trim).filter(|name| !name.is_empty() && *name != "0");
    let place = |what: String| match wchan {
        Some(name) => format!("{what} ({name})"),
        None => what,
    };
    let call = syscall.and_then(|text| text.split_whitespace().next());
    match (state, call) {
        (Some('R'), _) | (_, Some("running")) => "running or waiting for a CPU".to_owned(),
        // Blocked outside a system call: a page fault, reading from swap or
        // a file, or waiting for reclaim.
        (_, Some("-1")) => place("in a page fault".to_owned()),
        (state, Some(number)) => {
            let name = number.parse().ok().map_or_else(|| number.to_owned(), syscall_name);
            let how = if state == Some('D') { "blocked in" } else { "waiting in" };
            place(format!("{how} {name}"))
        }
        (Some(state), None) => place(format!("state {state}")),
        (None, None) => "unknown".to_owned(),
    }
}

/// Names for the system calls a compositor is likely to wait in.
fn syscall_name(number: i64) -> String {
    let names: &[(i64, &str)] = &[
        (libc::SYS_read, "read"),
        (libc::SYS_write, "write"),
        (libc::SYS_openat, "openat"),
        (libc::SYS_close, "close"),
        (libc::SYS_ioctl, "ioctl (GPU or device)"),
        (libc::SYS_futex, "futex (a lock or another thread)"),
        (libc::SYS_ppoll, "ppoll"),
        (libc::SYS_epoll_pwait, "epoll_pwait"),
        (libc::SYS_recvmsg, "recvmsg"),
        (libc::SYS_sendmsg, "sendmsg"),
        (libc::SYS_recvfrom, "recvfrom"),
        (libc::SYS_sendto, "sendto"),
        (libc::SYS_connect, "connect"),
        (libc::SYS_fsync, "fsync"),
        (libc::SYS_fdatasync, "fdatasync"),
        (libc::SYS_wait4, "wait4"),
        (libc::SYS_clone3, "clone3"),
        (libc::SYS_execve, "execve"),
        (libc::SYS_mmap, "mmap"),
        (libc::SYS_munmap, "munmap"),
        (libc::SYS_madvise, "madvise"),
        (libc::SYS_getdents64, "getdents64"),
        (libc::SYS_statx, "statx"),
        (libc::SYS_newfstatat, "newfstatat"),
        (libc::SYS_renameat2, "renameat2"),
        (libc::SYS_nanosleep, "nanosleep"),
        (libc::SYS_clock_nanosleep, "clock_nanosleep"),
    ];
    #[cfg(target_arch = "x86_64")]
    let names = [names, &[(libc::SYS_poll, "poll"), (libc::SYS_epoll_wait, "epoll_wait")]].concat();
    names
        .iter()
        .find(|(known, _)| *known == number)
        .map_or_else(|| format!("system call {number}"), |(_, name)| (*name).to_owned())
}

/// The states seen, most often first: `running … ×3, in a page fault ×12`.
fn seen(seen: &BTreeMap<String, u32>) -> String {
    let mut seen: Vec<(&String, &u32)> = seen.iter().collect();
    seen.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
    let parts: Vec<String> = seen.iter().map(|(what, times)| format!("{what} ×{times}")).collect();
    if parts.is_empty() { "not looked at".to_owned() } else { format!("seen {}", parts.join(", ")) }
}

/// `avg10` of the `some` line in a `/proc/pressure` file.
fn some_avg10(text: &str) -> Option<String> {
    let line = text.lines().find(|line| line.starts_with("some "))?;
    line.split_whitespace().find_map(|field| field.strip_prefix("avg10=")).map(str::to_owned)
}

/// The memory of the cgroup the compositor runs in: on a desktop session,
/// logind's `session-N.scope`, which the `MemoryLow` drop-ins protect.
struct SessionMemory {
    current: Option<u64>,
    low: Option<String>,
    min: Option<String>,
    low_events: Option<u64>,
}

impl SessionMemory {
    fn describe(&self, low_events_before: Option<u64>) -> String {
        let size =
            |bytes: Option<u64>| bytes.map_or_else(|| "?".to_owned(), |bytes| format!("{} MiB", bytes / (1024 * 1024)));
        let limit = |value: &Option<String>| match value.as_deref().map(str::trim) {
            Some("max") => "max".to_owned(),
            Some(text) => size(text.parse().ok()),
            None => "?".to_owned(),
        };
        let mut line = format!(
            "session cgroup uses {} (memory.low {}, memory.min {})",
            size(self.current),
            limit(&self.low),
            limit(&self.min)
        );
        if let (Some(before), Some(after)) = (low_events_before, self.low_events)
            && after > before
        {
            line.push_str(&format!(", reclaimed under its protection {} times meanwhile", after - before));
        }
        line
    }
}

fn session_memory() -> Option<SessionMemory> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = unified_cgroup(&cgroup)?;
    let dir = PathBuf::from("/sys/fs/cgroup").join(path.trim_start_matches('/'));
    let file = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
    let events = file("memory.events");
    Some(SessionMemory {
        current: file("memory.current").and_then(|text| text.trim().parse().ok()),
        low: file("memory.low"),
        min: file("memory.min"),
        low_events: events.as_deref().and_then(|text| event(text, "low")),
    })
}

/// The cgroup v2 path in `/proc/self/cgroup`: the `0::` line.
fn unified_cgroup(text: &str) -> Option<&str> {
    text.lines().find_map(|line| line.strip_prefix("0::")).map(str::trim).filter(|path| *path != "/")
}

fn event(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(' ')?.trim().parse().ok())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn reads_the_thread_counters() {
        let stat = "4242 (tile ception) D 1 4242 4242 0 -1 4194560 9000 0 37 0 250 80 0 0 20 0 9 0 100 1 1";
        assert_eq!(
            parse_stat(stat),
            Some(Counters { state: 'D', minor_faults: 9000, major_faults: 37, cpu_ticks: 330 })
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn names_what_the_thread_was_doing() {
        let futex = format!("{} 0x1 0x2", libc::SYS_futex);
        assert_eq!(
            doing(Some('S'), Some(&futex), Some("futex_wait_queue")),
            "waiting in futex (a lock or another thread) (futex_wait_queue)"
        );
        assert_eq!(
            doing(Some('D'), Some("-1 0x7ff 0x55"), Some("folio_wait_bit_common")),
            "in a page fault (folio_wait_bit_common)"
        );
        assert_eq!(doing(Some('R'), Some("running"), Some("0")), "running or waiting for a CPU");
        let fsync = format!("{} 0x3", libc::SYS_fsync);
        assert_eq!(doing(Some('D'), Some(&fsync), None), "blocked in fsync");
        assert_eq!(doing(Some('S'), Some("9999 0x0"), None), "waiting in system call 9999");
    }

    #[test]
    fn lists_the_most_seen_first() {
        let mut map = BTreeMap::new();
        map.insert("running or waiting for a CPU".to_owned(), 2);
        map.insert("in a page fault".to_owned(), 9);
        assert_eq!(seen(&map), "seen in a page fault ×9, running or waiting for a CPU ×2");
        assert_eq!(seen(&BTreeMap::new()), "not looked at");
    }

    #[test]
    fn reads_pressure_and_cgroups() {
        let pressure =
            "some avg10=12.50 avg60=3.00 avg300=1.00 total=99\nfull avg10=4.00 avg60=1.00 avg300=0.10 total=9\n";
        assert_eq!(some_avg10(pressure).as_deref(), Some("12.50"));
        assert_eq!(
            unified_cgroup("0::/user.slice/user-1000.slice/session-2.scope\n"),
            Some("/user.slice/user-1000.slice/session-2.scope")
        );
        assert_eq!(unified_cgroup("0::/\n"), None);
        let events = "low 17\nhigh 0\nmax 0\noom 0\noom_kill 0\n";
        assert_eq!(event(events, "low"), Some(17));
        assert_eq!(event(events, "oom"), Some(0));
    }

    #[test]
    fn describes_the_session_memory() {
        let memory = SessionMemory {
            current: Some(400 * 1024 * 1024),
            low: Some("268435456\n".to_owned()),
            min: Some("0\n".to_owned()),
            low_events: Some(20),
        };
        assert_eq!(
            memory.describe(Some(17)),
            "session cgroup uses 400 MiB (memory.low 256 MiB, memory.min 0 MiB), reclaimed under its protection 3 times meanwhile"
        );
    }
}
