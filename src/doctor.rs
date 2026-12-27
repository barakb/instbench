//! `instbench doctor`: what works on this machine, and how to fix what
//! doesn't.

use std::fmt::Write as _;

use crate::counters;
use crate::cpu::{self, CpuLayout};
use crate::valgrind;

/// The findings, and whether at least one backend works.
pub struct Report {
    pub text: String,
    pub perf_ok: bool,
    pub valgrind_ok: bool,
}

pub fn check() -> Report {
    let mut t = String::new();
    let layout = CpuLayout::detect();
    let _ = writeln!(t, "CPU:        {}", cpu::model_name());
    if layout.hybrid() {
        let _ = writeln!(
            t,
            "            hybrid (P-cores and E-cores); counting on {} (CPUs {}), pinning to CPU {} by default",
            layout.pmu,
            list(&layout.cpus),
            layout.default_cpu.map_or("?".into(), |c| c.to_string())
        );
    } else {
        let _ = writeln!(
            t,
            "            one core type; runs are not pinned unless you pass --cpu or set settings.cpu"
        );
    }

    let paranoid = std::fs::read_to_string("/proc/sys/kernel/perf_event_paranoid")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok());
    let _ = writeln!(
        t,
        "paranoid:   kernel.perf_event_paranoid = {}",
        paranoid.map_or("unknown".into(), |p| p.to_string())
    );
    let probe = counters::check(&layout);
    let perf_ok = probe.is_ok();
    match &probe {
        Ok(()) => {
            let _ = writeln!(
                t,
                "perf:       ok — user-space hardware counters open without privileges"
            );
        }
        Err(e) => {
            let _ = writeln!(t, "perf:       NOT available: {e}");
            if paranoid.is_some_and(|p| p > 2) {
                let _ = writeln!(
                    t,
                    "            fix (Ubuntu and most distributions):\n              echo 'kernel.perf_event_paranoid = 2' | sudo tee /etc/sysctl.d/60-perf.conf\n              sudo sysctl --system\n            fix (NixOS): boot.kernel.sysctl.\"kernel.perf_event_paranoid\" = 2;"
                );
            }
        }
    }
    if let Some(cpu) = layout.default_cpu
        && let Ok(g) = std::fs::read_to_string(format!(
            "/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"
        ))
    {
        let g = g.trim();
        let note = if g == "performance" {
            ""
        } else {
            " (cycles vary with frequency; instructions don't)"
        };
        let _ = writeln!(t, "governor:   CPU {cpu}: {g}{note}");
    }

    let valgrind = valgrind::version();
    let valgrind_ok = valgrind.is_some();
    let _ = writeln!(
        t,
        "valgrind:   {}",
        valgrind.unwrap_or_else(|| {
            "not installed (optional: apt install valgrind / nixpkgs#valgrind)".into()
        })
    );
    let _ = writeln!(
        t,
        "verdict:    {}",
        match (perf_ok, valgrind_ok) {
            (true, true) => "both backends work",
            (true, false) => "perf works; the valgrind backend needs valgrind",
            (false, true) => "only --backend valgrind works",
            (false, false) => "no backend works yet; see the fixes above",
        }
    );
    Report {
        text: t,
        perf_ok,
        valgrind_ok,
    }
}

fn list(cpus: &[usize]) -> String {
    match (cpus.first(), cpus.last()) {
        (Some(a), Some(b)) if cpus.len() == b - a + 1 => format!("{a}-{b}"),
        _ => cpus
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(","),
    }
}
