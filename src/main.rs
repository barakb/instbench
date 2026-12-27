use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};

use instbench::compare::{self, Worktree};
use instbench::config::{self, Bench, Config};
use instbench::cpu::CpuLayout;
use instbench::measure::{self, Backend, Options};
use instbench::report::{self, Row};
use instbench::{doctor, valgrind};

/// Count the instructions and cycles a benchmark spends, and compare a
/// change against its base.
#[derive(Parser)]
#[command(version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check what works on this machine, and how to fix what doesn't.
    Doctor,
    /// Write a starting instbench.toml here.
    Init {
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Measure the benchmarks of instbench.toml in the working tree.
    Run {
        #[command(flatten)]
        common: Common,
        /// Run the config's build command first.
        #[arg(long)]
        build: bool,
    },
    /// Measure the benchmarks in a base revision and in the working tree,
    /// and fail when instructions (or, with --memory, allocations) per op
    /// grew past their gates.
    Compare {
        #[command(flatten)]
        common: Common,
        /// The base revision: a branch, tag or commit.
        #[arg(long, short)]
        base: String,
        /// Fail above this growth in instructions per op, in %; default
        /// settings.threshold.
        #[arg(long)]
        threshold: Option<f64>,
        /// Report only; exit 0 even on a regression.
        #[arg(long)]
        no_fail: bool,
        /// Keep the base worktree for inspection.
        #[arg(long)]
        keep: bool,
        /// Skip the build command (the trees are built already).
        #[arg(long)]
        no_build: bool,
    },
    /// Count one command, like `perf stat`.
    Exec {
        #[command(flatten)]
        how: How,
        /// Runs; the minimum of each count is kept.
        #[arg(long, short, default_value_t = 3)]
        repeat: usize,
        /// Operations one run does; results are per operation.
        #[arg(long, default_value_t = 1)]
        ops: u64,
        /// Count only what the program marks (instbench::region).
        #[arg(long)]
        region: bool,
        /// The command and its arguments.
        #[arg(required = true, last = true)]
        command: Vec<String>,
    },
}

#[derive(Args)]
struct How {
    /// The counting backend; default settings.backend, else perf.
    #[arg(long, value_enum)]
    backend: Option<Backend>,
    /// Pin runs to this CPU; default settings.cpu, else the last P-core of
    /// a hybrid CPU.
    #[arg(long)]
    cpu: Option<usize>,
    /// Don't pin runs to a CPU.
    #[arg(long, conflicts_with = "cpu")]
    no_pin: bool,
    /// Show the benchmark's output.
    #[arg(long, short)]
    verbose: bool,
    /// Also count allocations, allocated bytes and peak memory, in runs of
    /// their own (glibc programs; see the README). Default settings.memory.
    #[arg(long)]
    memory: bool,
}

#[derive(Args)]
struct Common {
    #[command(flatten)]
    how: How,
    /// The config file; default instbench.toml here or at the repository's
    /// top level.
    #[arg(long, short)]
    config: Option<PathBuf>,
    /// The tree to measure; default the git repository holding the current
    /// directory, else the current directory.
    #[arg(long)]
    root: Option<PathBuf>,
    /// Runs per benchmark; default settings.repeat.
    #[arg(long, short)]
    repeat: Option<usize>,
    /// Write the results as JSON here.
    #[arg(long)]
    json: Option<PathBuf>,
    /// Write the results as CSV here.
    #[arg(long)]
    csv: Option<PathBuf>,
    /// Only benchmarks whose name contains one of these.
    filters: Vec<String>,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("instbench: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.command {
        Cmd::Doctor => {
            let r = doctor::check();
            print!("{}", r.text);
            Ok(if r.perf_ok || r.valgrind_ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Init { force } => {
            let path = Path::new("instbench.toml");
            if path.exists() && !force {
                bail!("instbench.toml exists; pass --force to overwrite it");
            }
            std::fs::write(path, config::SAMPLE)?;
            println!("wrote instbench.toml");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Exec {
            how,
            repeat,
            ops,
            region,
            command,
        } => {
            if ops == 0 {
                bail!("--ops must be at least 1");
            }
            let opts = options(&how, None)?;
            let cmd = config::Command {
                argv: command.clone(),
                env: Default::default(),
                cwd: std::env::current_dir()?,
            };
            let mut runs = (0..repeat.max(1))
                .map(|_| measure::run_once(&cmd, region, &opts))
                .collect::<Result<Vec<_>>>()?;
            for _ in 0..opts.memory_runs {
                runs.push(measure::run_memory(&cmd, region, &opts)?);
            }
            let rows = [Row {
                name: command.join(" "),
                sample: measure::summarize(&runs, &[], ops),
            }];
            print!("{}", report::run_table(&rows));
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Run { common, build } => {
            let (config, root) = load(&common)?;
            let opts = options(&common.how, Some(&config))?;
            if build {
                compare::build(&config, &root, common.how.verbose)?;
            }
            let benches = selected(&config, &common.filters)?;
            let repeat = common.repeat.unwrap_or(config.settings.repeat).max(1);
            let rows = compare::run(&config, &benches, &root, repeat, &opts)?;
            print!("{}", report::run_table(&rows));
            write_outputs(&common, &rows, report::run_csv(&rows))?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Compare {
            common,
            base,
            threshold,
            no_fail,
            keep,
            no_build,
        } => {
            let (config, root) = load(&common)?;
            let opts = options(&common.how, Some(&config))?;
            let benches = selected(&config, &common.filters)?;
            let repo =
                measure::git_root(&root).context("compare needs a git repository (see --root)")?;
            let tree = Worktree::add(&repo, &base, keep)?;
            // The measured tree's place inside the repository, in the base.
            let base_root = tree
                .path
                .join(root.strip_prefix(&repo).unwrap_or(Path::new("")));
            if !no_build {
                compare::build(&config, &base_root, common.how.verbose)?;
                compare::build(&config, &root, common.how.verbose)?;
            }
            let repeat = common.repeat.unwrap_or(config.settings.repeat).max(1);
            eprintln!(
                "base {base} ({}) vs the working tree, {repeat} runs each, alternating",
                &tree.commit[..12.min(tree.commit.len())],
            );
            let rows = compare::compare(&config, &benches, &base_root, &root, repeat, &opts)?;
            let gates = config.settings.gates(threshold);
            print!("{}", report::compare_table(&rows, &gates));
            write_outputs(&common, &rows, report::compare_csv(&rows))?;
            let regressed: Vec<String> = rows
                .iter()
                .filter_map(|r| {
                    let crossed = r.crossed(&gates);
                    (!crossed.is_empty()).then(|| {
                        let names: Vec<&str> = crossed.iter().map(|e| e.name()).collect();
                        format!("{} ({})", r.name, names.join(", "))
                    })
                })
                .collect();
            if regressed.is_empty() {
                println!("no benchmark crossed a gate");
                Ok(ExitCode::SUCCESS)
            } else {
                println!(
                    "crossed a gate: {} (instructions: +{}% per op)",
                    regressed.join(", "),
                    gates.instructions.pct
                );
                Ok(if no_fail {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                })
            }
        }
    }
}

/// The config and the tree it measures.
fn load(common: &Common) -> Result<(Config, PathBuf)> {
    let cwd = std::env::current_dir()?;
    let root = match &common.root {
        Some(r) => r
            .canonicalize()
            .with_context(|| format!("--root {}", r.display()))?,
        None => measure::git_root(&cwd).unwrap_or_else(|| cwd.clone()),
    };
    let path = match &common.config {
        Some(p) => p.clone(),
        None => [cwd.join("instbench.toml"), root.join("instbench.toml")]
            .into_iter()
            .find(|p| p.exists())
            .context("no instbench.toml here or at the repository's top level (`instbench init` writes one)")?,
    };
    Ok((Config::load(&path)?, root))
}

fn selected<'a>(config: &'a Config, filters: &[String]) -> Result<Vec<&'a Bench>> {
    let benches = config.selected(filters);
    if benches.is_empty() {
        bail!("no benchmark matches {filters:?}");
    }
    Ok(benches)
}

fn options(how: &How, config: Option<&Config>) -> Result<Options> {
    let layout = CpuLayout::detect();
    let backend = how
        .backend
        .or(config.map(|c| c.settings.backend))
        .unwrap_or_default();
    if backend == Backend::Valgrind && valgrind::version().is_none() {
        bail!("--backend valgrind needs valgrind on PATH (`instbench doctor`)");
    }
    let cpu = if how.no_pin {
        None
    } else {
        how.cpu
            .or(config.and_then(|c| c.settings.cpu))
            .or(layout.default_cpu)
    };
    let memory = how.memory || config.is_some_and(|c| c.settings.memory);
    let memory_runs = match (memory, config) {
        (false, _) => 0,
        (true, Some(c)) => c.settings.memory_repeat,
        (true, None) => 3,
    };
    Ok(Options {
        backend,
        cpu,
        layout,
        show_output: how.verbose,
        memory_runs,
    })
}

fn write_outputs<T: serde::Serialize>(common: &Common, rows: &[T], csv: String) -> Result<()> {
    if let Some(path) = &common.json {
        std::fs::write(path, serde_json::to_string_pretty(rows)?)
            .with_context(|| format!("writing {}", path.display()))?;
    }
    if let Some(path) = &common.csv {
        std::fs::write(path, csv).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}
