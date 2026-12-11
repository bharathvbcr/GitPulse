//! Core disk/sensor/Windows-process probes plus pluggable host-load governor hooks.

pub mod disk;
pub mod probe;
pub mod sensor;
pub mod winproc;

#[cfg(test)]
pub fn try_thread_cpu() -> Option<std::time::Duration> {
    if no_clock::forced() {
        return None;
    }
    probe::thread_cpu_ns().map(std::time::Duration::from_nanos)
}

#[cfg(test)]
pub mod no_clock {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static FORCED: Cell<bool> = const { Cell::new(false) };
        static SKIPPED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub(super) fn forced() -> bool {
        FORCED.with(Cell::get)
    }

    pub(super) fn record(test: &str) {
        SKIPPED.with(|skipped| skipped.borrow_mut().push(test.to_owned()));
    }

    pub struct NoClock;

    impl NoClock {
        pub fn new() -> Self {
            FORCED.with(|forced| forced.set(true));
            SKIPPED.with(|skipped| skipped.borrow_mut().clear());
            Self
        }

        pub fn skipped(&self) -> Vec<String> {
            SKIPPED.with(|skipped| skipped.borrow().clone())
        }
    }

    impl Drop for NoClock {
        fn drop(&mut self) {
            FORCED.with(|forced| forced.set(false));
        }
    }

    pub fn assert_skips(name: &str, body: impl FnOnce()) {
        let guard = NoClock::new();
        body();
        assert_eq!(guard.skipped(), [name], "{name} did not take its skip");
    }

    #[cfg(unix)]
    pub fn assert_runs_unmeasured(name: &str, body: impl FnOnce()) {
        let guard = NoClock::new();
        body();
        assert_eq!(guard.skipped(), Vec::<String>::new(), "{name} skipped");
    }
}

#[cfg(test)]
fn skip_notice(test: &str) -> String {
    format!("{test}: skipped, no thread CPU clock on this platform")
}

#[cfg(test)]
pub fn if_clock<T>(test: &str, measured: Option<T>, check: impl FnOnce(T)) {
    match measured {
        Some(measured) => check(measured),
        None => {
            eprintln!("{}", skip_notice(test));
            no_clock::record(test);
        }
    }
}

#[cfg(test)]
pub fn cpu_since(started: std::time::Duration) -> std::time::Duration {
    try_thread_cpu()
        .expect("the thread CPU clock answered at the start of the measurement and not now")
        - started
}

pub use disk::{block_size, free_bytes, FreeSpace, LowDisk, LowDiskCause, LOW_DISK_FLOOR};
pub use sensor::{Reading, Why};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    MemoryPressure,
    CompressorThrash,
    CompressorSegments,
    Swap,
    LowDisk,
    DiskFilling,
    Thermal,
    CpuLoad,
    Battery,
    ExecLatency,
}

impl Binding {
    pub fn cause_phrase(self) -> &'static str {
        match self {
            Self::MemoryPressure => "the kernel reports memory pressure",
            Self::CompressorThrash => "the memory compressor is thrashing",
            Self::CompressorSegments => "the memory compressor is nearly out of segments",
            Self::Swap => "swap in use is above Waylode's limit for it",
            Self::LowDisk => "free disk space is below Waylode's floor",
            Self::DiskFilling => "free disk space is falling fast toward Waylode's floor",
            Self::Thermal => "the Mac is thermally throttled",
            Self::CpuLoad => "the CPU load average is above Waylode's limit for it",
            Self::Battery => "the Mac is running on battery",
            Self::ExecLatency => "process start-up is slow",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecLatency {
    pub median_ms: u64,
}

pub fn format_latency(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{ms}ms")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shed {
    pub background: bool,
    pub reactive: bool,
    pub cause: Option<Binding>,
}

impl Shed {
    pub const NONE: Self = Self {
        background: false,
        reactive: false,
        cause: None,
    };

    pub fn cause_phrase(&self) -> &'static str {
        self.cause.unwrap_or(Binding::MemoryPressure).cause_phrase()
    }
}

pub fn shed() -> Shed {
    crate::host::sysload_hooks().map_or(Shed::NONE, |h| (h.shed)())
}

pub fn exec_latency() -> Option<ExecLatency> {
    crate::host::sysload_hooks().and_then(|h| (h.exec_latency)())
}

pub fn disk_remedy_due() -> bool {
    crate::host::sysload_hooks().is_some_and(|h| (h.disk_remedy_due)())
}

pub mod procscan {
    use std::path::Path;

    pub use crate::host::{ProcessFacts, ProcessIdent};

    pub fn probe_one(pid: i32) -> Option<ProcessFacts> {
        if let Some(h) = crate::host::sysload_hooks() {
            return (h.probe_one)(pid);
        }
        standalone_probe_one(pid)
    }

    pub fn parent_of(pid: i32) -> Option<(i32, u64)> {
        if let Some(h) = crate::host::sysload_hooks() {
            return (h.parent_of)(pid);
        }
        let child = standalone_probe_one(pid)?;
        let parent = standalone_probe_one(child.ppid)?;
        Some((parent.pid, parent.start_us))
    }

    pub fn processes_using(dir: &Path) -> Result<Vec<i32>, String> {
        if let Some(h) = crate::host::sysload_hooks() {
            return (h.processes_using)(dir);
        }
        Ok(standalone_working_in(dir))
    }

    pub fn working_in(dir: &Path) -> Result<Vec<i32>, String> {
        if let Some(h) = crate::host::sysload_hooks() {
            return (h.working_in)(dir);
        }
        Ok(standalone_working_in(dir))
    }

    #[cfg(target_os = "linux")]
    fn standalone_probe_one(pid: i32) -> Option<ProcessFacts> {
        if pid <= 0 {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let open = stat.find('(')?;
        let close = stat.rfind(')')?;
        let name = stat[open + 1..close].to_string();
        let rest: Vec<&str> = stat[close + 1..].split_whitespace().collect();
        let ppid = rest.get(1)?.parse::<i32>().ok()?;
        let start_ticks = rest.get(19)?.parse::<u64>().ok()?;
        let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        let start_us = start_ticks.saturating_mul(1_000_000) / ticks_per_sec;
        let uid = std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|s| {
                s.lines().find_map(|line| {
                    line.strip_prefix("Uid:")
                        .and_then(|v| v.split_whitespace().next())
                        .and_then(|v| v.parse::<u32>().ok())
                })
            })
            .unwrap_or(0);
        Some(ProcessFacts {
            pid,
            ppid,
            uid,
            start_us,
            ident: ProcessIdent {
                name,
                memguard: false,
                launch: None,
                kind: None,
            },
        })
    }

    #[cfg(not(target_os = "linux"))]
    fn standalone_probe_one(_pid: i32) -> Option<ProcessFacts> {
        None
    }

    #[cfg(target_os = "linux")]
    fn standalone_working_in(dir: &Path) -> Vec<i32> {
        let target = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let me = i32::try_from(std::process::id()).unwrap_or(-1);
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return out;
        };
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            if pid == me {
                continue;
            }
            if let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) {
                if cwd.starts_with(&target) {
                    out.push(pid);
                }
            }
        }
        out
    }

    #[cfg(not(target_os = "linux"))]
    fn standalone_working_in(_dir: &Path) -> Vec<i32> {
        Vec::new()
    }
}
