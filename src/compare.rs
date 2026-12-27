//! Measuring benchmarks, in one tree or in two: the working tree against a
//! base revision checked out in a temporary git worktree.

use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};

use anyhow::{Context, Result, bail};

use crate::config::{Bench, Config};
use crate::measure::{self, Counts, Options, Sample};
use crate::report::{CompareRow, Row};

/// A tree's runs of one benchmark so far.
#[derive(Default)]
struct Runs {
    main: Vec<Counts>,
    base: Vec<Counts>,
}

impl Runs {
    /// One run of the benchmark and its base: counting instructions, or with
    /// `memory` allocations.
    fn add(
        &mut self,
        config: &Config,
        bench: &Bench,
        root: &Path,
        opts: &Options,
        memory: bool,
    ) -> Result<()> {
        let run = if memory {
            measure::run_memory
        } else {
            measure::run_once
        };
        let what = if memory { " (memory run)" } else { "" };
        let (main, base) = config.commands(bench, root);
        self.main.push(
            run(&main, bench.region, opts)
                .with_context(|| format!("benchmark {:?}{what}", bench.name))?,
        );
        if let Some(base) = base {
            self.base.push(
                run(&base, false, opts)
                    .with_context(|| format!("base of benchmark {:?}{what}", bench.name))?,
            );
        }
        Ok(())
    }

    fn sample(&self, bench: &Bench) -> Sample {
        measure::summarize(&self.main, &self.base, bench.ops)
    }
}

/// Measures `benches` in `root`, `repeat` runs each.
pub fn run(
    config: &Config,
    benches: &[&Bench],
    root: &Path,
    repeat: usize,
    opts: &Options,
) -> Result<Vec<Row>> {
    benches
        .iter()
        .map(|bench| {
            let mut runs = Runs::default();
            for _ in 0..repeat {
                runs.add(config, bench, root, opts, false)?;
            }
            for _ in 0..opts.memory_runs {
                runs.add(config, bench, root, opts, true)?;
            }
            Ok(Row {
                name: bench.name.clone(),
                sample: runs.sample(bench),
            })
        })
        .collect()
}

/// A base revision checked out next to the repository; removed on drop
/// unless kept.
pub struct Worktree {
    repo: PathBuf,
    pub path: PathBuf,
    pub commit: String,
    keep: bool,
}

impl Worktree {
    /// Checks `rev` of the repository at `repo` out in a new temporary
    /// worktree (detached, so no branch is created).
    pub fn add(repo: &Path, rev: &str, keep: bool) -> Result<Self> {
        let commit = git(
            repo,
            &["rev-parse", "--verify", &format!("{rev}^{{commit}}")],
        )
        .with_context(|| format!("{rev:?} is not a commit in {}", repo.display()))?;
        let path = std::env::temp_dir().join(format!(
            "instbench-{}-{}",
            &commit[..12.min(commit.len())],
            std::process::id()
        ));
        git(
            repo,
            &[
                "worktree",
                "add",
                "--detach",
                "--quiet",
                &path.to_string_lossy(),
                &commit,
            ],
        )?;
        Ok(Worktree {
            repo: repo.to_path_buf(),
            path,
            commit,
            keep,
        })
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        if self.keep {
            eprintln!("kept the base worktree at {}", self.path.display());
            return;
        }
        let _ = git(
            &self.repo,
            &[
                "worktree",
                "remove",
                "--force",
                &self.path.to_string_lossy(),
            ],
        );
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Process::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Runs the config's `build` command in `root`, showing its output only if
/// it fails.
pub fn build(config: &Config, root: &Path, verbose: bool) -> Result<()> {
    let Some(build) = &config.settings.build else {
        return Ok(());
    };
    let cmd = config.expand(build, root);
    eprintln!("building in {}: {cmd}", root.display());
    let mut p = Process::new("sh");
    p.args(["-c", &cmd])
        .current_dir(root)
        .env("INSTBENCH_ROOT", root);
    let out = if verbose {
        p.status().map(|s| (s, Vec::new()))
    } else {
        p.stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map(|o| {
                let mut text = o.stdout;
                text.extend(o.stderr);
                (o.status, text)
            })
    }
    .context("running the build command")?;
    if !out.0.success() {
        let text = String::from_utf8_lossy(&out.1);
        let tail: Vec<&str> = text.lines().rev().take(30).collect();
        bail!(
            "build failed in {} ({})\n{}",
            root.display(),
            out.0,
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        );
    }
    Ok(())
}

/// Measures `benches` in the base tree and the head tree, alternating run
/// by run so slow drifts of the machine affect both alike.
pub fn compare(
    config: &Config,
    benches: &[&Bench],
    base_root: &Path,
    head_root: &Path,
    repeat: usize,
    opts: &Options,
) -> Result<Vec<CompareRow>> {
    benches
        .iter()
        .map(|bench| {
            let (mut base, mut head) = (Runs::default(), Runs::default());
            for _ in 0..repeat {
                base.add(config, bench, base_root, opts, false)?;
                head.add(config, bench, head_root, opts, false)?;
            }
            for _ in 0..opts.memory_runs {
                base.add(config, bench, base_root, opts, true)?;
                head.add(config, bench, head_root, opts, true)?;
            }
            Ok(CompareRow {
                name: bench.name.clone(),
                base: base.sample(bench),
                head: head.sample(bench),
            })
        })
        .collect()
}
