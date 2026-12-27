# instbench

[![crates.io](https://img.shields.io/crates/v/instbench.svg)](https://crates.io/crates/instbench)
[![docs.rs](https://img.shields.io/docsrs/instbench)](https://docs.rs/instbench)
[![CI](https://github.com/barakb/instbench/actions/workflows/ci.yml/badge.svg)](https://github.com/barakb/instbench/actions/workflows/ci.yml)

Count the instructions and cycles a benchmark spends, and compare a change
against its base, on your own machine.

Wall-clock benchmarks on a laptop move 5–20% between runs: frequency
scaling, other programs, which core the scheduler picked. That hides the
2–3% regressions you want to catch. The number of **instructions** a
program executes barely moves (0.01–0.1% here), so a change of a few
percent is visible on the first try. instbench reads it from the CPU's
hardware counters (or, optionally, from valgrind), runs the base and your
working tree alternately, and fails when instructions per operation grew
past a threshold.

A real run, on a change to a reply decoder (per decoded value):

```
$ instbench compare --base origin/feat/graph-r2a-core
base origin/feat/graph-r2a-core (01ab6f3ae287) vs the working tree, 5 runs each, alternating
benchmark       instr/op base → head       Δ  cycles/op base → head       Δ     verdict
───────────────────────────────────────────────────────────────────────────────────────
decode/ints              1105 → 1140   +3.2%              283 → 303   +7.2%  REGRESSION
decode/strings           1179 → 1193   +1.2%              310 → 324   +4.5%        same
decode/doubles           1105 → 1140   +3.2%              283 → 307   +8.6%  REGRESSION
decode/scalars             729 → 735   +0.8%              195 → 197   +1.1%        same
decode/lists               555 → 458  -17.4%              152 → 119  -22.1%      faster
decode/maps              1119 → 1063   -5.0%              343 → 325   -5.4%      faster
decode/nodes             4902 → 5025   +2.5%            1383 → 1463   +5.8%        same
decode/deep              1059 → 1148   +8.4%              489 → 294  -39.9%  REGRESSION
decode/ints, decode/doubles, decode/deep grew more than 3% in instructions per op
```

The `ints` and `doubles` rows point at a real cost: the compiler had stopped
inlining the row loop. `deep` shows the limit of the method: 8% more
instructions, but 40% fewer cycles.

Instructions are a proxy, not the truth: fewer instructions usually means
faster, but not when the change trades instructions for cache misses or
branch mispredictions. instbench shows cycles next to them, and the verdict
uses only instructions because cycles are noisy. Confirm a surprising
result with a real benchmark.

## Install

### Nix (flake)

```sh
nix run github:barakb/instbench -- doctor          # try it
nix profile install github:barakb/instbench#full   # with valgrind for --backend valgrind
```

In a project's `flake.nix` dev shell:

```nix
inputs.instbench.url = "github:barakb/instbench";
# ...
devShells.default = pkgs.mkShell {
  packages = [ inputs.instbench.packages.${system}.default ];  # or .full
};
```

or through the overlay: `nixpkgs.overlays = [ inputs.instbench.overlays.default ];`
then `pkgs.instbench`. For a local checkout, `inputs.instbench.url =
"git+file:///path/to/instbench";` works the same way.

On NixOS, allow user-space counters (the default on most kernels already):

```nix
boot.kernel.sysctl."kernel.perf_event_paranoid" = 2;
```

### Ubuntu (and other distributions)

```sh
cargo install instbench                                   # needs Rust 1.88+; Linux only
sudo apt install valgrind                                 # optional: --backend valgrind
```

Ubuntu sets `kernel.perf_event_paranoid` to 4, which blocks hardware
counters for normal users. Level 2 allows counting your own processes'
user-space work, which is all instbench needs:

```sh
echo 'kernel.perf_event_paranoid = 2' | sudo tee /etc/sysctl.d/60-perf.conf
sudo sysctl --system
```

Then check:

```sh
instbench doctor
```

It reports the CPU (and, on a hybrid CPU, which cores it pins to), the
paranoid level and the fix if counters don't open, the frequency governor,
and whether valgrind is installed.

## Use

### One command

```sh
instbench exec -- ./target/release/examples/decode        # like perf stat, min of 3 runs
instbench exec --ops 10000 -- ./my-bench                  # per operation
instbench exec --backend valgrind -- ./my-bench           # exact, no counters needed
```

### A project's benchmarks

`instbench init` writes an `instbench.toml`:

```toml
[settings]
# Built in each tree by `instbench compare` before measuring.
build = "cargo build --release --examples"
repeat = 5        # runs per benchmark; the minimum of each count is kept
threshold = 3.0   # compare fails when instructions per op grow more than this (%)
# cpu = 2         # pin benchmarks here; default: the last P-core of a hybrid CPU
# backend = "valgrind"

[[bench]]
name = "example"
# {root} is the tree being measured (a temporary worktree for the base).
cmd = ["{root}/target/release/examples/example"]
ops = 1           # operations one run does; results are per operation
# region = true   # the program marks what to count with instbench::region
# base = { env = { BENCH_MODE = "setup" } }  # a run without the work, subtracted
```

`{config_dir}` is the directory holding the config, for a config kept
outside the repository (`--config`). Each benchmark can set `env` and `cwd`.

```sh
instbench run                     # measure the working tree
instbench run --build decode      # build first; only benchmarks whose name contains "decode"
instbench compare --base main     # base in a temporary git worktree vs the working tree
instbench compare --base HEAD~1 --json out.json --csv out.csv
```

`compare` exits 0 when no benchmark grew past the threshold, 1 when one
did (`--no-fail` reports only), and 2 on an error. Use it as a local gate:
a `pre-push` git hook, a `just bench-gate` recipe, or by hand before a PR.

### Counting only the interesting part

A benchmark program spends instructions on setup: starting up, building
inputs, loading data. Two ways to keep that out of the numbers:

- **`base`**: a second run of the program that does everything but the
  work (for example the same command with `BENCH_MODE=setup`). instbench
  subtracts its count. Works with both backends.
- **`region = true`**: the program marks the counted part itself. instbench
  switches the counters on and off as it asks, so only the marked code
  counts. The `start`/`stop` handshake costs about 360 instructions; use
  `ops` large enough that this is noise. perf backend only.

In Rust, add the crate to the benchmark (`cargo add instbench`, or as a
dev-dependency for an example or bench target) and:

```rust
let mut region = instbench::region::Region::from_env();
let input = build_input();                        // not counted
let out = region.measure(|| decode_all(&input));  // counted
```

Without instbench (the variable unset), `measure` just runs the closure.

The protocol, for any language: the environment variable
`INSTBENCH_CTL=<write fd>,<read fd>` names two pipes. Write `start\n` or
`stop\n` to the first, then read one byte from the second; by the time the
byte arrives the counters are switched.

```python
import os

def region():
    ctl = os.environ.get("INSTBENCH_CTL")
    if not ctl:
        return None
    w, r = (int(fd) for fd in ctl.split(","))
    return os.fdopen(w, "wb", buffering=0), os.fdopen(r, "rb", buffering=0)

def mark(pipes, what):
    if pipes:
        pipes[0].write(what + b"\n")
        pipes[1].read(1)

pipes = region()
data = setup()              # not counted
mark(pipes, b"start")
work(data)                  # counted
mark(pipes, b"stop")
```

(For an interpreted language this counts the interpreter's instructions,
which are still comparable between two versions of your code.)

## perf or valgrind

|                     | perf (default)                                      | valgrind (`--backend valgrind`)                          |
|---------------------|-----------------------------------------------------|----------------------------------------------------------|
| How it counts       | the CPU's hardware counters, on the real run         | simulates the CPU and counts each instruction            |
| Speed               | native                                              | 20–100× slower                                           |
| Repeatability       | instructions ±0.01–0.1%; cycles ±1–5%               | exact: the same count every run                          |
| Same on another machine | no: CPU model, kernel and libc change the count | close, not exact: libc picks CPU-specific routines (`memcpy`, `strlen`) |
| Cycles, branch misses | yes                                               | no (instructions only)                                   |
| Needs               | hardware counters: bare metal, `perf_event_paranoid` ≤ 2; most cloud VMs and CI runners have none | valgrind installed; works in any VM or container |
| Regions             | yes                                                 | no (use `base`)                                          |
| Sees                | what really ran, including the effect of the CPU    | a model: no real caches, no real timing                  |

Use perf on your workstation. Use valgrind where there are no counters
(CI runners, VMs), or when you need a count that is the same everywhere,
for example to record a baseline in a repository.

## How it works

- Counters are opened with `perf_event_open` on instbench's own thread
  with `inherit` and `enable_on_exec`, then the benchmark is started: the
  counters switch on when it execs and cover every thread and child process
  it starts, user-space only (`exclude_kernel`), which is what
  `perf_event_paranoid = 2` allows.
- On a hybrid CPU (Intel P-cores and E-cores), each core type has its own
  counters and its own instruction counts, so instbench pins the benchmark
  to one P-core (the last one; CPU 0 takes the most interrupts) and opens
  the P-core events.
- Each benchmark runs `repeat` times; the minimum of each count is kept
  (noise only adds), and the spread of the instruction counts is shown.
- `compare` checks the base revision out in a temporary `git worktree`,
  runs the `build` command in both trees, and alternates base and head run
  by run, so a slow drift of the machine affects both alike.
- The valgrind backend runs `valgrind --tool=cachegrind --cache-sim=no
  --branch-sim=no --trace-children=yes` and sums the instruction counts of
  every process.

## Releases and contributing

Releases are cut by [release-please](https://github.com/googleapis/release-please)
from Conventional Commit messages, so the title of every pull request matters:

- `main` is protected: changes land through pull requests, squash-merged, and
  the PR title becomes the commit message. CI (`test`, `nix`) and the PR title
  check must pass.
- Title it `type(scope): description`. `feat` makes a minor release (while
  0.x), `fix` and `perf` a patch release; `build`, `ci`, `chore`, `docs`,
  `refactor` and `test` wait for the next release. A `!` after the type, or a
  `BREAKING CHANGE:` footer, marks a breaking change.
- release-please keeps a release PR open (`chore(main): release X.Y.Z`) with
  the version bump and the CHANGELOG. Merging it tags `vX.Y.Z`, creates the
  GitHub release and publishes the crate to crates.io.
- Bots follow the same rules: Dependabot's weekly Cargo updates are
  `fix(deps): …` (a patch release, so users get them) and its GitHub Actions
  updates `ci(deps): …`; Renovate only updates `flake.lock`, as
  `build(deps): …`.

## License

MIT
