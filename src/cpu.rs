//! The CPU layout: which performance-monitoring unit (PMU) to count on, and
//! which core to pin a benchmark to.
//!
//! Hybrid Intel CPUs (P-cores and E-cores) have one PMU per core type, and a
//! generic hardware event has to name the PMU it counts on. instbench counts
//! on the P-cores' PMU and pins the benchmark to a P-core, so every run
//! counts the same kind of core.

use std::fs;
use std::io;
use std::path::Path;

const PMU_DEVICES: &str = "/sys/bus/event_source/devices";

/// The PMU instbench counts on, and the core it pins to by default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuLayout {
    /// The PMU's name: `cpu` on most machines, `cpu_core` on hybrid ones.
    pub pmu: String,
    /// The PMU's type ID, which a hybrid CPU's events must carry; `None`
    /// when there is one PMU.
    pub pmu_type: Option<u32>,
    /// The CPUs the PMU covers: the P-cores on a hybrid CPU, every CPU else.
    pub cpus: Vec<usize>,
    /// The core benchmarks are pinned to unless the user names one: the
    /// last P-core on a hybrid CPU (CPU 0 takes the most interrupts), none
    /// otherwise.
    pub default_cpu: Option<usize>,
}

impl CpuLayout {
    /// Reads the layout from sysfs.
    pub fn detect() -> Self {
        Self::from_sysfs(Path::new(PMU_DEVICES))
    }

    fn from_sysfs(devices: &Path) -> Self {
        let core = devices.join("cpu_core");
        if core.is_dir() {
            let pmu_type = fs::read_to_string(core.join("type"))
                .ok()
                .and_then(|t| t.trim().parse().ok());
            let cpus = fs::read_to_string(core.join("cpus"))
                .ok()
                .and_then(|l| parse_cpu_list(l.trim()).ok())
                .unwrap_or_default();
            return CpuLayout {
                pmu: "cpu_core".to_string(),
                pmu_type,
                default_cpu: cpus.last().copied(),
                cpus,
            };
        }
        let cpus = fs::read_to_string("/sys/devices/system/cpu/online")
            .ok()
            .and_then(|l| parse_cpu_list(l.trim()).ok())
            .unwrap_or_default();
        CpuLayout {
            pmu: "cpu".to_string(),
            pmu_type: None,
            cpus,
            default_cpu: None,
        }
    }

    /// Whether the CPU has more than one core type.
    pub fn hybrid(&self) -> bool {
        self.pmu_type.is_some()
    }

    /// Why hardware counts on this layout would be wrong, if they would:
    /// a hybrid CPU whose P-core PMU isn't visible (no `/sys`, as in a
    /// container or the Nix build sandbox). Generic events would then count
    /// on one core type only, and a run that lands on the other counts
    /// nothing.
    pub fn perf_problem(&self) -> Option<String> {
        (!self.hybrid() && cpuid_hybrid()).then(|| {
            format!(
                "this CPU has two core types, but {PMU_DEVICES}/cpu_core isn't readable \
                 (a container or sandbox without /sys?), so counts would depend on the core \
                 a run lands on; mount /sys, or use --backend valgrind"
            )
        })
    }
}

/// Whether the CPU reports two core types (CPUID leaf 7, EDX bit 15),
/// which needs no `/sys`.
pub fn cpuid_hybrid() -> bool {
    #[cfg(target_arch = "x86_64")]
    #[allow(unused_unsafe)]
    {
        use std::arch::x86_64::{__cpuid, __cpuid_count};
        // SAFETY: CPUID exists on every x86-64 CPU and has no side effects.
        let max_leaf = unsafe { __cpuid(0) }.eax;
        if max_leaf >= 7 {
            return unsafe { __cpuid_count(7, 0) }.edx & (1 << 15) != 0;
        }
    }
    false
}

/// Parses a kernel CPU list such as `0-3,8,10-11`.
pub fn parse_cpu_list(list: &str) -> Result<Vec<usize>, String> {
    let mut cpus = Vec::new();
    for part in list.split(',').filter(|p| !p.is_empty()) {
        let bad = || format!("not a CPU list: {list:?}");
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (usize, usize) =
                    (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
                if a > b {
                    return Err(bad());
                }
                cpus.extend(a..=b);
            }
            None => cpus.push(part.parse().map_err(|_| bad())?),
        }
    }
    Ok(cpus)
}

/// Pins the calling thread (and what it executes next) to `cpu`. Safe to
/// call between fork and exec: it makes one system call and allocates
/// nothing.
pub fn pin_to(cpu: usize) -> io::Result<()> {
    // SAFETY: cpu_set_t is plain data; CPU_ZERO/CPU_SET write inside it, and
    // sched_setaffinity reads it for the calling thread (pid 0).
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        libc::CPU_SET(cpu, &mut set);
        if libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The CPU model name, for reports.
pub fn model_name() -> String {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|info| {
            info.lines().find_map(|l| {
                l.strip_prefix("model name")
                    .map(|r| r.trim_start_matches([' ', '\t', ':']).to_string())
            })
        })
        .unwrap_or_else(|| "unknown CPU".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_lists_parse_ranges_and_singles() {
        assert_eq!(
            parse_cpu_list("0-3,8,10-11").unwrap(),
            [0, 1, 2, 3, 8, 10, 11]
        );
        assert_eq!(parse_cpu_list("5").unwrap(), [5]);
        assert_eq!(parse_cpu_list("").unwrap(), Vec::<usize>::new());
        assert!(parse_cpu_list("3-1").is_err());
        assert!(parse_cpu_list("a").is_err());
    }

    #[test]
    fn a_hybrid_layout_counts_on_the_p_cores() {
        let dir = tempfile::tempdir().unwrap();
        let core = dir.path().join("cpu_core");
        fs::create_dir(&core).unwrap();
        fs::write(core.join("type"), "4\n").unwrap();
        fs::write(core.join("cpus"), "0-11\n").unwrap();
        let layout = CpuLayout::from_sysfs(dir.path());
        assert_eq!(layout.pmu, "cpu_core");
        assert_eq!(layout.pmu_type, Some(4));
        assert_eq!(layout.default_cpu, Some(11));
        assert!(layout.hybrid());
    }

    #[test]
    fn a_plain_layout_has_no_pmu_type() {
        let dir = tempfile::tempdir().unwrap();
        let layout = CpuLayout::from_sysfs(dir.path());
        assert_eq!(layout.pmu, "cpu");
        assert_eq!(layout.pmu_type, None);
        assert_eq!(layout.default_cpu, None);
    }

    #[test]
    fn a_hybrid_cpu_seen_without_its_pmus_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let plain = CpuLayout::from_sysfs(dir.path());
        // Only a hybrid CPU can be misread this way.
        assert_eq!(plain.perf_problem().is_some(), cpuid_hybrid());
        let hybrid = CpuLayout {
            pmu: "cpu_core".into(),
            pmu_type: Some(8),
            cpus: vec![0, 1],
            default_cpu: Some(1),
        };
        assert_eq!(hybrid.perf_problem(), None);
    }
}
