//! Hardware counters through `perf_event_open`, user space only.
//!
//! The counters are opened on instbench's own thread, disabled, and inherited
//! by every process that thread starts afterwards. With `on_exec`, a child's
//! copy switches on when it calls `exec`, so counting starts at the
//! benchmark's first instruction; instbench's own copy never execs and stays
//! off. When the child exits, the kernel adds its counts into instbench's
//! counter, which is read after `wait`.
//!
//! Without `on_exec` the counters stay off until [`Counters::enable`]; an
//! ioctl on instbench's counter reaches the child's copies too. That is how
//! regions marked by the benchmark are counted (see [`crate::region`]).

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

use perf_event_open_sys as sys;
use serde::{Deserialize, Serialize};

/// Something instbench counts per operation: a hardware event, or (with
/// `--memory`) an allocation count from [`crate::memory`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Event {
    Instructions,
    Cycles,
    BranchMisses,
    /// Allocations through the malloc family.
    Allocs,
    /// Bytes those allocations asked for.
    AllocBytes,
}

impl Event {
    /// Every event, in report order.
    pub const ALL: [Event; 5] = [
        Event::Instructions,
        Event::Cycles,
        Event::BranchMisses,
        Event::Allocs,
        Event::AllocBytes,
    ];

    /// The events the CPU's counters count.
    pub const HARDWARE: [Event; 3] = [Event::Instructions, Event::Cycles, Event::BranchMisses];

    fn hardware_id(self) -> Option<u64> {
        let id = match self {
            Event::Instructions => sys::bindings::PERF_COUNT_HW_INSTRUCTIONS,
            Event::Cycles => sys::bindings::PERF_COUNT_HW_CPU_CYCLES,
            Event::BranchMisses => sys::bindings::PERF_COUNT_HW_BRANCH_MISSES,
            Event::Allocs | Event::AllocBytes => return None,
        };
        Some(u64::from(id))
    }

    /// The event's name in reports.
    pub fn name(self) -> &'static str {
        match self {
            Event::Instructions => "instructions",
            Event::Cycles => "cycles",
            Event::BranchMisses => "branch-misses",
            Event::Allocs => "allocs",
            Event::AllocBytes => "alloc-bytes",
        }
    }
}

/// One counter's value, and whether the kernel had to share the hardware
/// counter with other events (then the value is an estimate).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub value: u64,
    pub multiplexed: bool,
}

/// A set of open counters, one per event.
pub struct Counters {
    counters: Vec<(Event, File)>,
}

impl Counters {
    /// Opens `events` on the calling thread, disabled and inherited by the
    /// processes it starts from now on. `pmu_type` is the PMU a hybrid CPU's
    /// events must name ([`crate::cpu::CpuLayout::pmu_type`]).
    pub fn open_inherited(
        events: &[Event],
        pmu_type: Option<u32>,
        on_exec: bool,
    ) -> io::Result<Self> {
        let counters = events
            .iter()
            .map(|&event| Ok((event, open(event, pmu_type, on_exec, true)?)))
            .collect::<io::Result<_>>()?;
        Ok(Counters { counters })
    }

    /// The file descriptors, for a thread that enables and disables them.
    pub fn raw_fds(&self) -> Vec<RawFd> {
        self.counters.iter().map(|(_, f)| f.as_raw_fd()).collect()
    }

    /// Switches every counter on, in this process and its children.
    pub fn enable(&self) -> io::Result<()> {
        set_enabled(&self.raw_fds(), true)
    }

    /// Switches every counter off, in this process and its children.
    pub fn disable(&self) -> io::Result<()> {
        set_enabled(&self.raw_fds(), false)
    }

    /// Reads every counter. Call it after the children have been waited for,
    /// so their counts have been added.
    pub fn read(&mut self) -> io::Result<Vec<(Event, Reading)>> {
        self.counters
            .iter_mut()
            .map(|(event, file)| {
                // read_format: value, time enabled, time running.
                let mut buf = [0u8; 24];
                file.read_exact(&mut buf)?;
                let word = |i: usize| u64::from_ne_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap());
                let (value, enabled, running) = (word(0), word(1), word(2));
                let multiplexed = running < enabled;
                let value = if multiplexed && running > 0 {
                    (value as f64 * enabled as f64 / running as f64) as u64
                } else {
                    value
                };
                Ok((*event, Reading { value, multiplexed }))
            })
            .collect()
    }
}

/// Switches the counters behind `fds` on or off. Safe to call from another
/// thread while the counters are open.
pub fn set_enabled(fds: &[RawFd], on: bool) -> io::Result<()> {
    for &fd in fds {
        // SAFETY: fd is an open perf event; ENABLE/DISABLE take no pointer.
        let r = unsafe {
            if on {
                sys::ioctls::ENABLE(fd, 0)
            } else {
                sys::ioctls::DISABLE(fd, 0)
            }
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Whether user-space counting works here: tries to open the instructions
/// counter on this thread. The error explains why not.
pub fn probe(pmu_type: Option<u32>) -> io::Result<()> {
    open(Event::Instructions, pmu_type, false, false).map(drop)
}

/// Whether counts on `layout` can be trusted: its counters open, and it
/// isn't a hybrid CPU seen without its PMUs.
pub fn check(layout: &crate::cpu::CpuLayout) -> io::Result<()> {
    if let Some(problem) = layout.perf_problem() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, problem));
    }
    probe(layout.pmu_type)
}

fn open(event: Event, pmu_type: Option<u32>, on_exec: bool, inherit: bool) -> io::Result<File> {
    // SAFETY: perf_event_attr is a C struct for which all zeroes is valid.
    let mut attr: sys::bindings::perf_event_attr = unsafe { std::mem::zeroed() };
    attr.type_ = sys::bindings::PERF_TYPE_HARDWARE;
    attr.size = std::mem::size_of::<sys::bindings::perf_event_attr>() as u32;
    // A hybrid CPU's generic events carry the PMU's type in the high bits.
    let id = event.hardware_id().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} isn't a hardware event", event.name()),
        )
    })?;
    attr.config = id | (u64::from(pmu_type.unwrap_or(0)) << 32);
    attr.read_format = u64::from(
        sys::bindings::PERF_FORMAT_TOTAL_TIME_ENABLED
            | sys::bindings::PERF_FORMAT_TOTAL_TIME_RUNNING,
    );
    attr.set_disabled(1);
    attr.set_inherit(u64::from(inherit));
    attr.set_enable_on_exec(u64::from(on_exec));
    attr.set_exclude_kernel(1);
    attr.set_exclude_hv(1);
    // SAFETY: attr is initialised above; pid 0 / cpu -1 is this thread on
    // any CPU; no group.
    let fd = unsafe {
        sys::perf_event_open(
            &mut attr,
            0,
            -1,
            -1,
            sys::bindings::PERF_FLAG_FD_CLOEXEC as _,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return Err(explain(event, err));
    }
    // SAFETY: fd was just returned by the kernel and nothing else owns it.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn explain(event: Event, err: io::Error) -> io::Error {
    let hint = match err.raw_os_error() {
        Some(libc::EACCES) | Some(libc::EPERM) => {
            "the kernel refuses unprivileged counters: set kernel.perf_event_paranoid to 2 or less (see `instbench doctor`)"
        }
        Some(libc::ENOENT) | Some(libc::EOPNOTSUPP) | Some(libc::ENODEV) => {
            "this CPU or VM exposes no hardware counters; use --backend valgrind"
        }
        _ => "see `instbench doctor`",
    };
    io::Error::new(
        err.kind(),
        format!("can't open the {} counter: {err}; {hint}", event.name()),
    )
}
