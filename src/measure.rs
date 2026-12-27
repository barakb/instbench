//! Running one command and counting what it executes, with either backend.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command as Process, Stdio};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::config::Command;
use crate::counters::{self, Counters, Event};
use crate::cpu::{self, CpuLayout};
use crate::memory;
use crate::region;
use crate::valgrind;

/// How instructions are counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// The CPU's hardware counters (perf_event_open): real runs, native
    /// speed; instructions, cycles and branch misses.
    #[default]
    Perf,
    /// Valgrind's cachegrind: a simulated CPU, 20-100x slower; exact
    /// instruction counts only, the same on every run and machine.
    Valgrind,
}

/// Where and how to run.
#[derive(Clone, Debug)]
pub struct Options {
    pub backend: Backend,
    /// The core to pin to; `None` runs unpinned.
    pub cpu: Option<usize>,
    pub layout: CpuLayout,
    /// Show the program's output instead of hiding it.
    pub show_output: bool,
    /// Runs with the allocation counter (`--memory`), after the instruction
    /// runs; 0 measures no memory.
    pub memory_runs: usize,
}

/// One run's counts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    pub values: BTreeMap<Event, u64>,
    /// A hardware counter was shared, so its value is an estimate.
    pub multiplexed: bool,
    /// The process tree's peak resident memory, in KiB (memory runs only).
    #[serde(default)]
    pub max_rss_kib: Option<u64>,
}

/// Runs `cmd` once and counts it. With `region`, only what the program
/// marks (see [`crate::region`]) is counted.
pub fn run_once(cmd: &Command, region: bool, opts: &Options) -> Result<Counts> {
    run_with(cmd, region, opts, false)
}

/// Runs `cmd` once with the allocation counter instead (see [`memory`]),
/// whichever backend counts instructions.
pub fn run_memory(cmd: &Command, region: bool, opts: &Options) -> Result<Counts> {
    run_with(cmd, region, opts, true)
}

fn run_with(cmd: &Command, region: bool, opts: &Options, memory: bool) -> Result<Counts> {
    if memory {
        return memory::run(cmd, region, opts);
    }
    match opts.backend {
        Backend::Perf => run_perf(cmd, region, opts),
        Backend::Valgrind => {
            if region {
                bail!(
                    "region counting needs the perf backend; use `base` to subtract setup under valgrind"
                );
            }
            valgrind::run(cmd, opts)
        }
    }
}

/// A process ready to start: the command with its cwd, environment, CPU
/// pinning and output handling. Shared by both backends.
pub(crate) fn process(argv: &[String], cmd: &Command, opts: &Options) -> Result<(Process, File)> {
    let mut p = Process::new(&argv[0]);
    p.args(&argv[1..])
        .envs(&cmd.env)
        .current_dir(&cmd.cwd)
        .stdin(Stdio::null());
    // The program's stderr goes to a file, shown if it fails.
    let errors = tempfile::tempfile().context("creating a temporary file")?;
    if opts.show_output {
        p.stdout(Stdio::inherit()).stderr(Stdio::inherit());
    } else {
        p.stdout(Stdio::null()).stderr(errors.try_clone()?);
    }
    if let Some(cpu) = opts.cpu {
        // SAFETY: pin_to makes one system call and doesn't allocate, which
        // is allowed between fork and exec.
        unsafe {
            p.pre_exec(move || cpu::pin_to(cpu));
        }
    }
    Ok((p, errors))
}

/// Fails with the program's stderr when it exited badly.
pub(crate) fn check_exit(
    status: std::process::ExitStatus,
    argv: &[String],
    mut errors: File,
) -> Result<()> {
    if status.success() {
        return Ok(());
    }
    let mut text = String::new();
    errors.rewind().ok();
    errors.read_to_string(&mut text).ok();
    let tail: Vec<&str> = text.lines().rev().take(20).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    bail!(
        "`{}` failed ({status})\n{}",
        argv.join(" "),
        tail.join("\n")
    )
}

fn run_perf(cmd: &Command, region: bool, opts: &Options) -> Result<Counts> {
    if let Some(problem) = opts.layout.perf_problem() {
        bail!("{problem}");
    }
    let mut control = if region { Some(Control::new()?) } else { None };
    let mut counters = Counters::open_inherited(&Event::HARDWARE, opts.layout.pmu_type, !region)?;
    let (mut p, errors) = process(&cmd.argv, cmd, opts)?;
    if let Some(control) = &mut control {
        let fds = counters.raw_fds();
        control.attach(
            &mut p,
            Box::new(move |on| counters::set_enabled(&fds, on).map_err(Into::into)),
        )?;
    }
    let mut child = p
        .spawn()
        .with_context(|| format!("starting `{}`", cmd.argv[0]))?;
    if let Some(control) = &mut control {
        control.close_child_ends();
    }
    let status = child.wait()?;
    let marks = match control {
        Some(control) => control.finish()?,
        None => 0,
    };
    check_exit(status, &cmd.argv, errors)?;
    if region && marks == 0 {
        bail!(
            "`{}` marked no region: it must call instbench::region (or speak the INSTBENCH_CTL protocol)",
            cmd.argv.join(" ")
        );
    }
    let readings = counters.read()?;
    Ok(Counts {
        multiplexed: readings.iter().any(|(_, r)| r.multiplexed),
        values: readings.into_iter().map(|(e, r)| (e, r.value)).collect(),
        max_rss_kib: None,
    })
}

/// Waits for `child` and returns its exit status and the peak resident
/// memory of it and its waited-for descendants, in KiB.
pub(crate) fn wait_with_max_rss(
    child: std::process::Child,
) -> Result<(std::process::ExitStatus, u64)> {
    use std::os::unix::process::ExitStatusExt;
    let pid = child.id() as libc::pid_t;
    let mut status = 0;
    // SAFETY: rusage is plain data; wait4 fills it and status.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: waits for our own child, which nothing else waits for.
        let r = unsafe { libc::wait4(pid, &mut status, 0, &mut usage) };
        if r == pid {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err).context("waiting for the benchmark");
        }
    }
    // The child is reaped; dropping the handle doesn't wait again.
    drop(child);
    Ok((
        std::process::ExitStatus::from_raw(status),
        usage.ru_maxrss as u64,
    ))
}

/// What the control thread does when the program starts (`true`) or stops
/// (`false`) a region, before it answers.
pub(crate) type OnMark = Box<dyn FnMut(bool) -> Result<()> + Send>;

/// instbench's side of region counting: a thread that acts on the program's
/// `start` and `stop` (switching the counters, or reading the allocation
/// page) and then answers.
///
/// For instruction runs the thread is started before the counters are
/// opened, so it doesn't inherit them and its own work isn't counted.
pub(crate) struct Control {
    /// The program's ends: it writes commands to the first and reads
    /// answers from the second.
    child_ends: Option<(OwnedFd, OwnedFd)>,
    on_mark_tx: Option<std::sync::mpsc::Sender<OnMark>>,
    thread: Option<std::thread::JoinHandle<Result<usize>>>,
}

impl Control {
    pub(crate) fn new() -> Result<Self> {
        let (cmd_read, cmd_write) = pipe()?;
        let (ack_read, ack_write) = pipe()?;
        let (on_mark_tx, on_mark_rx) = std::sync::mpsc::channel::<OnMark>();
        let thread = std::thread::spawn(move || -> Result<usize> {
            let mut on_mark = on_mark_rx
                .recv()
                .context("the region handler never arrived")?;
            let mut ack = File::from(ack_write);
            let mut marks = 0;
            for line in BufReader::new(File::from(cmd_read)).lines() {
                let on = match line?.as_str() {
                    "start" => true,
                    "stop" => false,
                    other => bail!("unknown region command {other:?}"),
                };
                on_mark(on)?;
                marks += usize::from(on);
                ack.write_all(b"k")?;
            }
            Ok(marks)
        });
        Ok(Control {
            child_ends: Some((cmd_write, ack_read)),
            on_mark_tx: Some(on_mark_tx),
            thread: Some(thread),
        })
    }

    /// Hands `on_mark` to the thread and the pipes to the program.
    pub(crate) fn attach(&mut self, p: &mut Process, on_mark: OnMark) -> Result<()> {
        self.on_mark_tx
            .take()
            .expect("attach once")
            .send(on_mark)
            .ok();
        let (w, r) = self.child_ends.as_ref().expect("attach before spawn");
        let (w, r) = (w.as_raw_fd(), r.as_raw_fd());
        p.env(region::ENV, format!("{w},{r}"));
        // SAFETY: fcntl on two descriptors this process owns; allowed
        // between fork and exec.
        unsafe {
            p.pre_exec(move || {
                for fd in [w, r] {
                    if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        Ok(())
    }

    /// Closes instbench's copies of the program's ends, so the thread sees
    /// end-of-file when the program exits.
    pub(crate) fn close_child_ends(&mut self) {
        self.child_ends = None;
    }

    /// The number of regions the program started.
    pub(crate) fn finish(mut self) -> Result<usize> {
        self.child_ends = None;
        drop(self.on_mark_tx.take());
        self.thread
            .take()
            .expect("finish once")
            .join()
            .map_err(|_| anyhow::anyhow!("region thread panicked"))?
    }
}

fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2 writes two descriptors into fds.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: both descriptors are new and owned here.
    use std::os::fd::FromRawFd;
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// What a benchmark costs per operation, from several runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// Each event's count per operation: the minimum over the runs, minus
    /// the base's minimum, divided by the operations.
    pub per_op: BTreeMap<Event, f64>,
    /// How far the runs' instruction counts spread: (max - min) / min, in %.
    pub spread_pct: f64,
    pub runs: usize,
    pub multiplexed: bool,
    /// The lowest peak resident memory of the memory runs, in KiB: for the
    /// whole run, not per op, and the base isn't subtracted.
    #[serde(default)]
    pub max_rss_kib: Option<u64>,
}

/// Summarises the runs of a benchmark and, if it has one, of its base.
pub fn summarize(runs: &[Counts], bases: &[Counts], ops: u64) -> Sample {
    let min =
        |list: &[Counts], e: Event| list.iter().filter_map(|c| c.values.get(&e)).min().copied();
    let mut per_op = BTreeMap::new();
    for e in Event::ALL {
        if let Some(v) = min(runs, e) {
            let base = if bases.is_empty() {
                Some(0)
            } else {
                min(bases, e)
            };
            if let Some(b) = base {
                per_op.insert(e, (v as f64 - b as f64) / ops as f64);
            }
        }
    }
    let instr: Vec<u64> = runs
        .iter()
        .filter_map(|c| c.values.get(&Event::Instructions).copied())
        .collect();
    let spread_pct = match (instr.iter().min(), instr.iter().max()) {
        (Some(&lo), Some(&hi)) if lo > 0 => (hi - lo) as f64 / lo as f64 * 100.0,
        _ => 0.0,
    };
    Sample {
        per_op,
        spread_pct,
        runs: runs.iter().filter(|c| c.max_rss_kib.is_none()).count(),
        multiplexed: runs.iter().chain(bases).any(|c| c.multiplexed),
        max_rss_kib: runs.iter().filter_map(|c| c.max_rss_kib).min(),
    }
}

/// The root of the git repository holding `dir`, if any.
pub fn git_root(dir: &Path) -> Option<std::path::PathBuf> {
    let out = Process::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(dir)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| std::path::PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(i: u64, c: u64) -> Counts {
        Counts {
            values: [(Event::Instructions, i), (Event::Cycles, c)].into(),
            multiplexed: false,
            max_rss_kib: None,
        }
    }

    #[test]
    fn a_sample_keeps_the_minimum_and_subtracts_the_base() {
        let runs = [counts(1_100, 900), counts(1_000, 1_000)];
        let bases = [counts(150, 200), counts(100, 210)];
        let s = summarize(&runs, &bases, 10);
        assert_eq!(s.per_op[&Event::Instructions], 90.0);
        assert_eq!(s.per_op[&Event::Cycles], 70.0);
        assert!((s.spread_pct - 10.0).abs() < 1e-9);
        assert_eq!(s.runs, 2);
    }

    #[test]
    fn without_a_base_the_whole_run_counts() {
        let s = summarize(&[counts(500, 50)], &[], 5);
        assert_eq!(s.per_op[&Event::Instructions], 100.0);
        assert_eq!(s.spread_pct, 0.0);
    }

    #[test]
    fn a_valgrind_run_has_instructions_only() {
        let run = Counts {
            values: [(Event::Instructions, 40)].into(),
            multiplexed: false,
            max_rss_kib: None,
        };
        let s = summarize(&[run], &[], 4);
        assert_eq!(s.per_op.len(), 1);
        assert_eq!(s.per_op[&Event::Instructions], 10.0);
    }
}
