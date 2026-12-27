//! `instbench.toml`: the benchmarks of one project.
//!
//! ```toml
//! [settings]
//! build = "cargo build --release --example decode"  # compare runs it in each tree
//! repeat = 5            # runs per benchmark; the minimum counts
//! threshold = 3.0       # compare fails above +3% instructions per op
//! cpu = 2               # pin here; default: the last P-core of a hybrid CPU
//! memory = true         # also count allocations (separate runs, see crate::memory)
//!
//! [settings.gate]        # when compare fails on allocations (per op)
//! allocs = { pct = 5.0 }
//! alloc_bytes = { pct = 10.0, floor = 64.0, steep = 8.0, steep_floor = 8.0 }
//!
//! [[bench]]
//! name = "decode 3000 ints"
//! cmd = ["{root}/target/release/examples/decode", "ints"]
//! ops = 600000          # what one run does, to report per op
//! region = true         # the program marks what to count (instbench::region)
//!
//! [[bench]]
//! name = "parse"
//! cmd = ["{root}/target/release/examples/parse"]
//! env = { MODE = "full" }
//! base = { env = { MODE = "setup-only" } }  # same run without the work, subtracted
//! ```
//!
//! `{root}` is the tree being measured: the repository's top level, or the
//! base revision's temporary worktree under `compare`. `{config_dir}` is the
//! directory of this file. Both work in `build`, `cmd`, `env` and `base`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::measure::Backend;
use crate::report::{Gate, Gates};

/// The parsed file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default, rename = "bench")]
    pub benches: Vec<Bench>,
    /// Where the file was read from, for `{config_dir}`.
    #[serde(skip)]
    pub dir: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub build: Option<String>,
    #[serde(default = "default_repeat")]
    pub repeat: usize,
    #[serde(default = "default_threshold")]
    pub threshold: f64,
    pub cpu: Option<usize>,
    #[serde(default)]
    pub backend: Backend,
    /// Also count allocations, in runs of their own.
    #[serde(default)]
    pub memory: bool,
    /// Memory runs per benchmark: allocation counts move far less between
    /// runs than instructions, so fewer are needed.
    #[serde(default = "default_memory_repeat")]
    pub memory_repeat: usize,
    #[serde(default)]
    pub gate: GateSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            build: None,
            repeat: default_repeat(),
            threshold: default_threshold(),
            cpu: None,
            backend: Backend::default(),
            memory: false,
            memory_repeat: default_memory_repeat(),
            gate: GateSettings::default(),
        }
    }
}

impl Settings {
    /// The gates `compare` applies; `threshold` overrides the instructions'
    /// growth bound.
    pub fn gates(&self, threshold: Option<f64>) -> Gates {
        Gates {
            instructions: Gate::pct(threshold.unwrap_or(self.threshold)),
            allocs: self.gate.allocs,
            alloc_bytes: self.gate.alloc_bytes,
        }
    }
}

/// `[settings.gate]`: when allocation counts fail `compare`. The floors are
/// per op. Instructions use `settings.threshold`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateSettings {
    #[serde(default = "default_allocs_gate")]
    pub allocs: Gate,
    #[serde(default = "default_alloc_bytes_gate")]
    pub alloc_bytes: Gate,
}

impl Default for GateSettings {
    fn default() -> Self {
        GateSettings {
            allocs: default_allocs_gate(),
            alloc_bytes: default_alloc_bytes_gate(),
        }
    }
}

fn default_memory_repeat() -> usize {
    3
}

fn default_allocs_gate() -> Gate {
    Gate::pct(5.0)
}

fn default_alloc_bytes_gate() -> Gate {
    Gate::pct(10.0)
}

fn default_repeat() -> usize {
    5
}

fn default_threshold() -> f64 {
    3.0
}

/// One benchmark: a program to run, and what one run does.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bench {
    pub name: String,
    pub cmd: Vec<String>,
    #[serde(default = "default_ops")]
    pub ops: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub region: bool,
    pub base: Option<Base>,
    /// The directory to run in; default `{root}`.
    pub cwd: Option<String>,
}

fn default_ops() -> u64 {
    1
}

/// The same benchmark without the work being measured: its counts are
/// subtracted. `cmd` replaces the command; `env` is added to the bench's.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    pub cmd: Option<Vec<String>>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

/// A command ready to run in one tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}

impl Config {
    /// Reads and checks `path`.
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut config = Self::parse(&text).with_context(|| format!("in {}", path.display()))?;
        config.dir = path
            .canonicalize()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        Ok(config)
    }

    /// Parses and checks a file's text.
    pub fn parse(text: &str) -> Result<Self> {
        let config: Config = toml::from_str(text)?;
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> Result<()> {
        if self.settings.repeat == 0 {
            bail!("settings.repeat must be at least 1");
        }
        if self.settings.memory_repeat == 0 {
            bail!("settings.memory_repeat must be at least 1");
        }
        let mut names = std::collections::BTreeSet::new();
        for b in &self.benches {
            if !names.insert(b.name.as_str()) {
                bail!("two benchmarks are named {:?}", b.name);
            }
            if b.cmd.is_empty() {
                bail!("benchmark {:?} has an empty cmd", b.name);
            }
            if b.ops == 0 {
                bail!("benchmark {:?}: ops must be at least 1", b.name);
            }
            if b.region && b.base.is_some() {
                bail!("benchmark {:?}: use region or base, not both", b.name);
            }
            if b.base
                .as_ref()
                .is_some_and(|base| base.cmd.as_ref().is_some_and(Vec::is_empty))
            {
                bail!("benchmark {:?} has an empty base.cmd", b.name);
            }
        }
        Ok(())
    }

    /// The benchmarks whose name contains one of `filters`; all if none.
    pub fn selected(&self, filters: &[String]) -> Vec<&Bench> {
        self.benches
            .iter()
            .filter(|b| filters.is_empty() || filters.iter().any(|f| b.name.contains(f.as_str())))
            .collect()
    }

    /// Replaces `{root}` and `{config_dir}` in `s`.
    pub fn expand(&self, s: &str, root: &Path) -> String {
        s.replace("{root}", &root.to_string_lossy())
            .replace("{config_dir}", &self.dir.to_string_lossy())
    }

    /// The benchmark's command in `root`, and its base's if it has one.
    pub fn commands(&self, bench: &Bench, root: &Path) -> (Command, Option<Command>) {
        let x = |s: &String| self.expand(s, root);
        let cwd = bench
            .cwd
            .as_ref()
            .map_or_else(|| root.to_path_buf(), |c| PathBuf::from(x(c)));
        let env: BTreeMap<String, String> =
            bench.env.iter().map(|(k, v)| (k.clone(), x(v))).collect();
        let main = Command {
            argv: bench.cmd.iter().map(x).collect(),
            env: env.clone(),
            cwd: cwd.clone(),
        };
        let base = bench.base.as_ref().map(|base| {
            let mut env = env.clone();
            env.extend(base.env.iter().map(|(k, v)| (k.clone(), x(v))));
            Command {
                argv: base
                    .cmd
                    .as_ref()
                    .unwrap_or(&bench.cmd)
                    .iter()
                    .map(x)
                    .collect(),
                env,
                cwd: cwd.clone(),
            }
        });
        (main, base)
    }
}

/// A starting `instbench.toml`, written by `instbench init`.
pub const SAMPLE: &str = r#"# instbench benchmarks for this project. Reference: instbench's README.

[settings]
# Built in each tree by `instbench compare` before measuring.
build = "cargo build --release --examples"
repeat = 5        # runs per benchmark; the minimum of each count is kept
threshold = 3.0   # compare fails when instructions per op grow more than this (%)
# cpu = 2         # pin benchmarks here; default: the last P-core of a hybrid CPU
# backend = "valgrind"
# memory = true   # also count allocations and bytes per op, and peak memory
# PYTHONMALLOC=malloc, RAYON_NUM_THREADS=4 and the like go in a bench's env:
# allocations follow the allocator and the thread count.

[[bench]]
name = "example"
# {root} is the tree being measured (a temporary worktree for the base).
cmd = ["{root}/target/release/examples/example"]
ops = 1           # operations one run does; results are per operation
# region = true   # the program marks what to count with instbench::region
# base = { env = { BENCH_MODE = "setup" } }  # a run without the work, subtracted
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_parses() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(c.benches.len(), 1);
        assert_eq!(c.settings.repeat, 5);
        assert_eq!(c.settings.backend, Backend::Perf);
    }

    #[test]
    fn memory_gates_default_and_parse() {
        let bench = "[[bench]]\nname='a'\ncmd=['x']\n";
        let d = Config::parse(bench).unwrap().settings.gates(None);
        assert_eq!(
            (d.instructions, d.allocs, d.alloc_bytes),
            (Gate::pct(3.0), Gate::pct(5.0), Gate::pct(10.0))
        );
        // The README's example.
        let c = Config::parse(&format!(
            "[settings]\nmemory = true\nmemory_repeat = 3\n\n[settings.gate]\nallocs = {{ pct = 5.0 }}\n\
             alloc_bytes = {{ pct = 10.0, floor = 64.0, steep = 8.0, steep_floor = 8.0 }}\n{bench}"
        ))
        .unwrap();
        assert!(c.settings.memory);
        let g = c.settings.gates(Some(1.0));
        assert_eq!(g.instructions, Gate::pct(1.0));
        assert_eq!(
            g.alloc_bytes,
            Gate {
                pct: 10.0,
                floor: 64.0,
                steep: Some(8.0),
                steep_floor: 8.0
            }
        );
        assert!(
            Config::parse(&format!(
                "[settings.gate]\nallocs = {{ pc = 5.0 }}\n{bench}"
            ))
            .is_err()
        );
    }

    #[test]
    fn mistakes_are_refused_with_the_benchmark_named() {
        for (text, want) in [
            ("[[bench]]\nname='a'\ncmd=[]", "empty cmd"),
            ("[[bench]]\nname='a'\ncmd=['x']\nops=0", "ops must be"),
            (
                "[[bench]]\nname='a'\ncmd=['x']\n[[bench]]\nname='a'\ncmd=['y']",
                "two benchmarks",
            ),
            (
                "[[bench]]\nname='a'\ncmd=['x']\nregion=true\nbase={}",
                "region or base",
            ),
            ("[settings]\nrepeat=0", "repeat"),
            ("[[bench]]\nname='a'\ncmd=['x']\ntypo=1", "unknown field"),
        ] {
            let err = format!("{:#}", Config::parse(text).unwrap_err());
            assert!(err.contains(want), "{want:?} in {err}");
        }
    }

    #[test]
    fn commands_expand_the_root_and_merge_the_base_env() {
        let mut c = Config::parse(
            "[[bench]]\nname='a'\ncmd=['{root}/bin','{config_dir}/data']\nenv={K='{root}'}\nbase={env={MODE='base'}}",
        )
        .unwrap();
        c.dir = PathBuf::from("/cfg");
        let (main, base) = c.commands(&c.benches[0], Path::new("/tree"));
        assert_eq!(main.argv, ["/tree/bin", "/cfg/data"]);
        assert_eq!(main.env["K"], "/tree");
        assert_eq!(main.cwd, Path::new("/tree"));
        let base = base.unwrap();
        assert_eq!(base.argv, main.argv);
        assert_eq!(base.env["MODE"], "base");
        assert_eq!(base.env["K"], "/tree");
    }

    #[test]
    fn filters_select_by_substring() {
        let c = Config::parse(
            "[[bench]]\nname='decode ints'\ncmd=['x']\n[[bench]]\nname='parse'\ncmd=['y']",
        )
        .unwrap();
        assert_eq!(c.selected(&[]).len(), 2);
        let names: Vec<_> = c
            .selected(&["dec".to_string()])
            .iter()
            .map(|b| b.name.clone())
            .collect();
        assert_eq!(names, ["decode ints"]);
    }
}
