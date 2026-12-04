//! System memory pressure (PERF-10, ADR 0119).
//!
//! The browser process watches the operating system's memory pressure and,
//! when it rises, purges caches in every renderer and discards background
//! tabs. Each platform reports pressure differently; this module turns each
//! report into one [`MemoryPressure`] level, in safe Rust:
//!
//! - **Linux**: pressure stall information, `/proc/pressure/memory`
//!   ([`parse_psi`], [`PsiMemory::level`]), and the process's cgroup v2
//!   `memory.events` counters ([`CgroupEvents`]): a rise of `high`, `max` or
//!   `oom` between two samples is pressure. Read by [`PressureMonitor`].
//! - **macOS**: the kernel's `kern.memorystatus_vm_pressure_level`
//!   (1 normal, 2 warning, 4 critical; [`from_macos_level`]), polled through
//!   the `sysctl` command, because the dispatch memory-pressure source needs
//!   FFI (TD-295).
//! - **Android**: `ComponentCallbacks2.onTrimMemory(level)` in the host
//!   activity, mapped by [`from_android_trim_level`].
//! - **iOS**: `didReceiveMemoryWarning` / `UIApplicationDidReceiveMemoryWarningNotification`,
//!   which is always [`MemoryPressure::Critical`].
//! - **Windows**: `CreateMemoryResourceNotification` and
//!   `GlobalMemoryStatusEx` need FFI that no vetted dependency wraps safely;
//!   [`PressureMonitor`] reports nothing there (TD-295).
//!
//! The monitor polls: it samples at most once per
//! [`PressureMonitor::interval`] and only when its owner asks, so it adds no
//! wakeups of its own to an idle browser.

use std::time::{Duration, Instant};

/// How hard the system is pressed for memory.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum MemoryPressure {
    /// Nothing to do.
    #[default]
    Normal,
    /// Memory is getting short: purge caches that are cheap to rebuild.
    Moderate,
    /// Memory is short: purge everything purgeable and discard background
    /// tabs.
    Critical,
}

/// The memory line of Linux pressure stall information: the share of the
/// last 10 seconds in which some (or all) runnable tasks stalled on memory,
/// in percent.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PsiMemory {
    /// `some avg10`.
    pub some_avg10: f64,
    /// `full avg10`.
    pub full_avg10: f64,
}

/// `some avg10` at or above which pressure is moderate.
pub const PSI_MODERATE_SOME: f64 = 10.0;
/// `full avg10` at or above which pressure is critical.
pub const PSI_CRITICAL_FULL: f64 = 5.0;

impl PsiMemory {
    /// The pressure these stalls amount to.
    pub fn level(&self) -> MemoryPressure {
        if self.full_avg10 >= PSI_CRITICAL_FULL {
            MemoryPressure::Critical
        } else if self.some_avg10 >= PSI_MODERATE_SOME {
            MemoryPressure::Moderate
        } else {
            MemoryPressure::Normal
        }
    }
}

/// Parse `/proc/pressure/memory`:
///
/// ```text
/// some avg10=0.00 avg60=0.00 avg300=0.00 total=0
/// full avg10=0.00 avg60=0.00 avg300=0.00 total=0
/// ```
///
/// A missing `full` line (older kernels) reads as zero.
pub fn parse_psi(text: &str) -> Option<PsiMemory> {
    let avg10 = |kind: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(kind)?.strip_prefix(' '))
            .and_then(|fields| {
                fields
                    .split_whitespace()
                    .find_map(|field| field.strip_prefix("avg10="))
            })
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    Some(PsiMemory {
        some_avg10: avg10("some")?,
        full_avg10: avg10("full").unwrap_or(0.0),
    })
}

/// The cgroup v2 `memory.events` counters that signal pressure.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CgroupEvents {
    /// Times usage went over `memory.high` (the group was throttled).
    pub high: u64,
    /// Times usage hit `memory.max`.
    pub max: u64,
    /// Times the OOM killer was invoked in the group.
    pub oom: u64,
}

impl CgroupEvents {
    /// Parse `memory.events` (`key value` lines; unknown keys ignored).
    pub fn parse(text: &str) -> Option<Self> {
        let mut events = Self::default();
        let mut seen = false;
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let (Some(key), Some(value)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Ok(value) = value.parse::<u64>() else {
                continue;
            };
            match key {
                "high" => events.high = value,
                "max" => events.max = value,
                "oom" => events.oom = value,
                _ => continue,
            }
            seen = true;
        }
        seen.then_some(events)
    }

    /// The pressure the change from `earlier` to `self` amounts to: hitting
    /// `max` or the OOM killer is critical, crossing `high` moderate.
    pub fn level_since(&self, earlier: &Self) -> MemoryPressure {
        if self.max > earlier.max || self.oom > earlier.oom {
            MemoryPressure::Critical
        } else if self.high > earlier.high {
            MemoryPressure::Moderate
        } else {
            MemoryPressure::Normal
        }
    }
}

/// Android `ComponentCallbacks2.onTrimMemory` levels: `TRIM_MEMORY_RUNNING_LOW`
/// (10) and `TRIM_MEMORY_BACKGROUND` (40) are moderate;
/// `TRIM_MEMORY_RUNNING_CRITICAL` (15), `TRIM_MEMORY_MODERATE` (60) and
/// `TRIM_MEMORY_COMPLETE` (80) critical; `TRIM_MEMORY_RUNNING_MODERATE` (5)
/// and `TRIM_MEMORY_UI_HIDDEN` (20) are not memory pressure (the latter is
/// the app going to the background, which hides its tabs instead).
pub fn from_android_trim_level(level: i32) -> MemoryPressure {
    match level {
        15 | 60.. => MemoryPressure::Critical,
        10 | 40..=59 => MemoryPressure::Moderate,
        _ => MemoryPressure::Normal,
    }
}

/// macOS `kern.memorystatus_vm_pressure_level` (`DISPATCH_MEMORYPRESSURE_*`
/// values: 1 normal, 2 warning, 4 critical).
pub fn from_macos_level(level: u32) -> MemoryPressure {
    match level {
        4.. => MemoryPressure::Critical,
        2 | 3 => MemoryPressure::Moderate,
        _ => MemoryPressure::Normal,
    }
}

/// Where a [`PressureMonitor`] reads its samples (the real system, or text
/// a test supplies).
pub trait PressureSource {
    /// The current pressure stall information, if the platform has it.
    fn psi(&mut self) -> Option<String>;
    /// The current cgroup `memory.events`, if the process is in a cgroup v2
    /// group with a memory controller.
    fn cgroup_events(&mut self) -> Option<String>;
    /// macOS's pressure level, if this is macOS.
    fn macos_level(&mut self) -> Option<u32>;
}

/// The running system's [`PressureSource`].
#[derive(Clone, Debug, Default)]
pub struct SystemPressure {
    cgroup_events: Option<Option<std::path::PathBuf>>,
}

impl SystemPressure {
    fn events_path(&mut self) -> Option<&std::path::Path> {
        self.cgroup_events
            .get_or_insert_with(|| {
                if !cfg!(target_os = "linux") {
                    return None;
                }
                // `0::/path` is the cgroup v2 entry.
                let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
                let path = own.lines().find_map(|line| line.strip_prefix("0::"))?;
                let path = std::path::Path::new("/sys/fs/cgroup")
                    .join(path.trim_start_matches('/'))
                    .join("memory.events");
                path.is_file().then_some(path)
            })
            .as_deref()
    }
}

impl PressureSource for SystemPressure {
    fn psi(&mut self) -> Option<String> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        std::fs::read_to_string("/proc/pressure/memory").ok()
    }

    fn cgroup_events(&mut self) -> Option<String> {
        let path = self.events_path()?.to_owned();
        std::fs::read_to_string(path).ok()
    }

    fn macos_level(&mut self) -> Option<u32> {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let out = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.memorystatus_vm_pressure_level"])
            .output()
            .ok()?;
        String::from_utf8(out.stdout).ok()?.trim().parse().ok()
    }
}

/// Samples a [`PressureSource`] at most once per interval and reports
/// changes of level.
#[derive(Debug)]
pub struct PressureMonitor<S = SystemPressure> {
    source: S,
    interval: Duration,
    last_sample: Option<Instant>,
    events: Option<CgroupEvents>,
    level: MemoryPressure,
}

impl Default for PressureMonitor<SystemPressure> {
    fn default() -> Self {
        Self::new(SystemPressure::default(), Duration::from_secs(5))
    }
}

impl<S: PressureSource> PressureMonitor<S> {
    /// A monitor of `source` sampling at most once per `interval`.
    pub fn new(source: S, interval: Duration) -> Self {
        Self {
            source,
            interval,
            last_sample: None,
            events: None,
            level: MemoryPressure::Normal,
        }
    }

    /// The shortest time between samples.
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// The level of the last sample.
    pub fn level(&self) -> MemoryPressure {
        self.level
    }

    /// When the next sample may be taken.
    pub fn next_sample(&self) -> Option<Instant> {
        self.last_sample.map(|at| at + self.interval)
    }

    /// Sample now if the interval has passed; returns the new level when it
    /// changed.
    pub fn poll(&mut self, now: Instant) -> Option<MemoryPressure> {
        if self
            .last_sample
            .is_some_and(|at| now.saturating_duration_since(at) < self.interval)
        {
            return None;
        }
        self.last_sample = Some(now);
        let mut level = MemoryPressure::Normal;
        if let Some(psi) = self.source.psi().as_deref().and_then(parse_psi) {
            level = level.max(psi.level());
        }
        if let Some(events) = self
            .source
            .cgroup_events()
            .as_deref()
            .and_then(CgroupEvents::parse)
        {
            if let Some(earlier) = self.events.replace(events) {
                level = level.max(events.level_since(&earlier));
            }
        }
        if let Some(macos) = self.source.macos_level() {
            level = level.max(from_macos_level(macos));
        }
        (level != std::mem::replace(&mut self.level, level)).then_some(level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn psi_parses_and_maps_to_levels() {
        let quiet = "some avg10=0.00 avg60=0.10 avg300=0.00 total=12\n\
                     full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_psi(quiet).unwrap().level(), MemoryPressure::Normal);
        let some = "some avg10=12.50 avg60=3.00 avg300=1.00 total=99\nfull avg10=1.00 avg60=0 avg300=0 total=1";
        assert_eq!(parse_psi(some).unwrap().level(), MemoryPressure::Moderate);
        let full =
            "some avg10=40.0 avg60=0 avg300=0 total=0\nfull avg10=7.25 avg60=0 avg300=0 total=0";
        let parsed = parse_psi(full).unwrap();
        assert_eq!(parsed.full_avg10, 7.25);
        assert_eq!(parsed.level(), MemoryPressure::Critical);
        // Older kernels have no `full` line.
        assert_eq!(
            parse_psi("some avg10=0.00 avg60=0.00 avg300=0.00 total=0")
                .unwrap()
                .full_avg10,
            0.0
        );
        for bad in [
            "",
            "garbage",
            "some avg10=NaN",
            "some avg10=-1",
            "someavg10=1",
        ] {
            assert_eq!(parse_psi(bad), None, "{bad}");
        }
    }

    #[test]
    fn cgroup_events_rising_counters_are_pressure() {
        let text = "low 0\nhigh 3\nmax 1\noom 0\noom_kill 0\noom_group_kill 0\n";
        let first = CgroupEvents::parse(text).unwrap();
        assert_eq!(
            first,
            CgroupEvents {
                high: 3,
                max: 1,
                oom: 0
            }
        );
        assert_eq!(first.level_since(&first), MemoryPressure::Normal);
        let high = CgroupEvents { high: 4, ..first };
        assert_eq!(high.level_since(&first), MemoryPressure::Moderate);
        let oom = CgroupEvents { oom: 1, ..first };
        assert_eq!(oom.level_since(&first), MemoryPressure::Critical);
        assert_eq!(CgroupEvents::parse("nothing here"), None);
    }

    #[test]
    fn mobile_and_macos_levels_map() {
        assert_eq!(from_android_trim_level(5), MemoryPressure::Normal);
        assert_eq!(from_android_trim_level(10), MemoryPressure::Moderate);
        assert_eq!(from_android_trim_level(15), MemoryPressure::Critical);
        assert_eq!(from_android_trim_level(20), MemoryPressure::Normal);
        assert_eq!(from_android_trim_level(40), MemoryPressure::Moderate);
        assert_eq!(from_android_trim_level(60), MemoryPressure::Critical);
        assert_eq!(from_android_trim_level(80), MemoryPressure::Critical);
        assert_eq!(from_macos_level(1), MemoryPressure::Normal);
        assert_eq!(from_macos_level(2), MemoryPressure::Moderate);
        assert_eq!(from_macos_level(4), MemoryPressure::Critical);
    }

    #[derive(Default)]
    struct Scripted {
        psi: Vec<&'static str>,
        events: Vec<&'static str>,
    }

    impl PressureSource for Scripted {
        fn psi(&mut self) -> Option<String> {
            (!self.psi.is_empty()).then(|| self.psi.remove(0).to_owned())
        }
        fn cgroup_events(&mut self) -> Option<String> {
            (!self.events.is_empty()).then(|| self.events.remove(0).to_owned())
        }
        fn macos_level(&mut self) -> Option<u32> {
            None
        }
    }

    #[test]
    fn the_monitor_samples_at_most_once_per_interval_and_reports_changes() {
        let calm = "some avg10=0.00 avg60=0 avg300=0 total=0";
        let tight = "some avg10=20.00 avg60=0 avg300=0 total=0";
        let source = Scripted {
            psi: vec![calm, tight, tight, calm, calm],
            events: vec![
                "high 0\nmax 0\noom 0",
                "high 0\nmax 0\noom 0",
                "high 0\nmax 0\noom 0",
                "high 0\nmax 0\noom 0",
                "high 0\nmax 0\noom 1",
            ],
        };
        let second = Duration::from_secs(1);
        let mut monitor = PressureMonitor::new(source, second);
        let start = Instant::now();
        assert_eq!(monitor.poll(start), None);
        // Too soon: no sample taken.
        assert_eq!(monitor.poll(start + second / 2), None);
        assert_eq!(monitor.next_sample(), Some(start + second));
        assert_eq!(monitor.poll(start + second), Some(MemoryPressure::Moderate));
        assert_eq!(monitor.poll(start + 2 * second), None);
        assert_eq!(
            monitor.poll(start + 3 * second),
            Some(MemoryPressure::Normal)
        );
        // The OOM counter rose.
        assert_eq!(
            monitor.poll(start + 4 * second),
            Some(MemoryPressure::Critical)
        );
        assert_eq!(monitor.level(), MemoryPressure::Critical);
    }

    #[test]
    fn the_system_source_reads_without_failing() {
        // Whatever this machine offers, sampling it never panics.
        let mut monitor = PressureMonitor::default();
        let _ = monitor.poll(Instant::now());
    }
}
