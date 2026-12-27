//! The valgrind backend: cachegrind counts every instruction the program
//! executes on a simulated CPU. Exact and repeatable on any machine, with
//! no hardware counters or privileges, but 20-100x slower, and it has no
//! cycles: it counts work, not time.

use std::path::Path;
use std::process::Command as Process;

use anyhow::{Context, Result, bail};

use crate::config::Command;
use crate::counters::Event;
use crate::measure::{self, Counts, Options};

/// Runs `cmd` under cachegrind and returns its instruction count, summed
/// over every process it started.
pub fn run(cmd: &Command, opts: &Options) -> Result<Counts> {
    let dir = tempfile::tempdir().context("creating a temporary directory")?;
    let out = dir.path().join("cg.%p");
    let mut argv = vec![
        "valgrind".to_string(),
        "--tool=cachegrind".to_string(),
        "--cache-sim=no".to_string(),
        "--branch-sim=no".to_string(),
        "--trace-children=yes".to_string(),
        "--quiet".to_string(),
        format!("--cachegrind-out-file={}", out.display()),
        "--".to_string(),
    ];
    argv.extend(cmd.argv.iter().cloned());
    let (mut p, errors) = measure::process(&argv, cmd, opts)?;
    let status = p
        .spawn()
        .context("starting valgrind; is it installed? (`instbench doctor`)")?
        .wait()?;
    measure::check_exit(status, &cmd.argv, errors)?;
    let instructions = total(dir.path())?;
    Ok(Counts {
        values: [(Event::Instructions, instructions)].into(),
        multiplexed: false,
        max_rss_kib: None,
    })
}

/// The sum of the `summary:` lines of every cachegrind output in `dir`.
fn total(dir: &Path) -> Result<u64> {
    let mut sum = 0;
    let mut files = 0;
    for entry in std::fs::read_dir(dir)? {
        let text = std::fs::read_to_string(entry?.path())?;
        sum += summary(&text).context("a cachegrind output without a summary line")?;
        files += 1;
    }
    if files == 0 {
        bail!("cachegrind wrote no output");
    }
    Ok(sum)
}

/// The instruction count on a cachegrind output's `summary:` line (the
/// first number; with cache simulation off it is the only one).
fn summary(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("summary:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
}

/// valgrind's version, if it is installed.
pub fn version() -> Option<String> {
    let out = Process::new("valgrind").arg("--version").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_line_holds_the_instruction_count() {
        let text = "desc: I1 cache: ...\ncmd: ./a\nevents: Ir\nfl=x\n1 2\nsummary: 123456\n";
        assert_eq!(summary(text), Some(123456));
        assert_eq!(summary("events: Ir\n"), None);
    }

    #[test]
    fn outputs_of_child_processes_add_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cg.1"), "events: Ir\nsummary: 100\n").unwrap();
        std::fs::write(dir.path().join("cg.2"), "events: Ir\nsummary: 23\n").unwrap();
        assert_eq!(total(dir.path()).unwrap(), 123);
    }
}
