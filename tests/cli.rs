//! End-to-end tests of the binary. Tests that need hardware counters or
//! valgrind skip themselves (with a note) where those aren't available, as
//! on most CI runners and in the Nix build sandbox.

use std::path::{Path, PathBuf};
use std::process::Command;

fn instbench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_instbench"))
}

/// The spin example, built by `cargo test` next to the test binary.
fn spin() -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_instbench"));
    let dir = exe.parent().unwrap();
    let spin = dir.join("examples").join("spin");
    assert!(
        spin.exists(),
        "build the examples first: {}",
        spin.display()
    );
    spin
}

fn perf_available() -> bool {
    let layout = instbench::cpu::CpuLayout::detect();
    match instbench::counters::check(&layout) {
        Ok(()) => true,
        Err(e) => {
            eprintln!("skipped: no hardware counters here ({e})");
            false
        }
    }
}

fn valgrind_available() -> bool {
    let ok = instbench::valgrind::version().is_some();
    if !ok {
        eprintln!("skipped: valgrind is not installed");
    }
    ok
}

/// Instructions per op from `instbench exec`'s table.
fn instructions(args: &[&str], cmd: &[&str]) -> f64 {
    let out = instbench()
        .arg("exec")
        .args(args)
        .arg("--")
        .args(cmd)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let row = text.lines().nth(2).expect("a result row");
    // The first number after the (possibly spaced) command name.
    let cells: Vec<&str> = row.split_whitespace().collect();
    let first_num = cells.len() - 5;
    cells[first_num]
        .parse()
        .unwrap_or_else(|_| panic!("a count in {row:?}"))
}

#[test]
fn exec_counts_scale_with_the_work() {
    if !perf_available() {
        return;
    }
    let spin = spin();
    let spin = spin.to_str().unwrap();
    let one = instructions(&["-r", "3"], &[spin, "2000000"]);
    let two = instructions(&["-r", "3"], &[spin, "4000000"]);
    let ratio = two / one;
    assert!((1.9..2.1).contains(&ratio), "{one} -> {two}: {ratio}");
}

#[test]
fn a_region_counts_only_the_marked_work() {
    if !perf_available() {
        return;
    }
    let spin = spin();
    let spin = spin.to_str().unwrap();
    let region = instructions(&["-r", "3", "--region"], &[spin, "2000000", "region"]);
    let double = instructions(&["-r", "3", "--region"], &[spin, "4000000", "region"]);
    let whole = instructions(&["-r", "3"], &[spin, "2000000", "region"]);
    // Outside the region the program does six times the work inside it.
    assert!(region * 5.0 < whole, "region {region} whole {whole}");
    let ratio = double / region;
    assert!(
        (1.98..2.02).contains(&ratio),
        "{region} -> {double}: {ratio}"
    );
}

#[test]
fn a_region_run_fails_when_the_program_marks_nothing() {
    if !perf_available() {
        return;
    }
    let out = instbench()
        .args(["exec", "--region", "--", "true"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("marked no region"));
}

#[test]
fn valgrind_counts_are_exact_and_scale() {
    if !valgrind_available() {
        return;
    }
    let spin = spin();
    let spin = spin.to_str().unwrap();
    let a = instructions(&["-r", "2", "--backend", "valgrind"], &[spin, "200000"]);
    let b = instructions(&["-r", "2", "--backend", "valgrind"], &[spin, "200000"]);
    assert_eq!(a, b, "valgrind counts repeat exactly");
    let two = instructions(&["-r", "1", "--backend", "valgrind"], &[spin, "400000"]);
    let ratio = two / a;
    assert!((1.8..2.1).contains(&ratio), "{a} -> {two}: {ratio}");
}

#[test]
fn a_failing_program_fails_the_run_with_its_stderr() {
    if !perf_available() {
        return;
    }
    let out = instbench()
        .args([
            "exec",
            "--no-pin",
            "--",
            "sh",
            "-c",
            "echo boom >&2; exit 3",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("boom"), "{err}");
}

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// A repository whose benchmark runs `spin` with the arguments in
/// `work.txt`; the base commit has `base`, the working tree `head`.
fn repo(base: impl ToString, head: impl ToString) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(
        d.join("instbench.toml"),
        format!(
            "[settings]\nrepeat = 2\nthreshold = 5.0\n\n[[bench]]\nname = \"spin\"\ncmd = [\"sh\", \"-c\", \"exec {} $(cat {{root}}/work.txt)\"]\n",
            spin().display()
        ),
    )
    .unwrap();
    std::fs::write(d.join("work.txt"), base.to_string()).unwrap();
    git(d, &["init", "-q"]);
    git(d, &["add", "."]);
    git(d, &["commit", "-q", "-m", "base"]);
    std::fs::write(d.join("work.txt"), head.to_string()).unwrap();
    dir
}

#[test]
fn compare_with_memory_fails_when_allocated_bytes_grow() {
    if !perf_available() {
        return;
    }
    // Twice the bytes in as many allocations, for about the same instructions.
    let bigger = repo("alloc 20000 64", "alloc 20000 128");
    let out = instbench()
        .args(["compare", "--base", "HEAD", "--memory"])
        .current_dir(bigger.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("REGRESSION (alloc-bytes)"), "{text}");
}

#[test]
fn compare_fails_on_a_regression_and_passes_without_one() {
    if !perf_available() {
        return;
    }
    let slower = repo(2_000_000, 3_000_000);
    let out = instbench()
        .args(["compare", "--base", "HEAD"])
        .current_dir(slower.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(1),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("REGRESSION"), "{text}");

    let same = repo(2_000_000, 2_000_000);
    let out = instbench()
        .args(["compare", "--base", "HEAD", "--json", "out.json"])
        .current_dir(same.path())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(same.path().join("out.json")).unwrap())
            .unwrap();
    assert_eq!(json[0]["name"], "spin");
    // The temporary worktree is gone.
    let list = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(same.path())
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&list.stdout).lines().count(), 1);
}
