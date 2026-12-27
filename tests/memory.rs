//! Allocation counting, end to end. These need no hardware counters, so they
//! run everywhere, the Nix build sandbox included.

use std::path::PathBuf;

use instbench::config::Command;
use instbench::counters::Event;
use instbench::measure::{self, Backend, Options};

fn spin() -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_instbench"));
    let spin = exe.parent().unwrap().join("examples").join("spin");
    assert!(
        spin.exists(),
        "build the examples first: {}",
        spin.display()
    );
    spin
}

fn options() -> Options {
    Options {
        backend: Backend::Perf,
        cpu: None,
        layout: instbench::cpu::CpuLayout::detect(),
        show_output: false,
        memory_runs: 1,
    }
}

fn command(argv: &[&str]) -> Command {
    Command {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        env: Default::default(),
        cwd: std::env::current_dir().unwrap(),
    }
}

/// (allocations, bytes) of one memory run of `spin alloc <count> <bytes> [how]`.
fn counted(count: u64, bytes: u64, how: Option<&str>) -> (u64, u64) {
    let spin = spin();
    let (count, bytes) = (count.to_string(), bytes.to_string());
    let mut argv = vec![spin.to_str().unwrap(), "alloc", &count, &bytes];
    argv.extend(how);
    let c = measure::run_memory(&command(&argv), how == Some("region"), &options()).unwrap();
    assert!(c.max_rss_kib.is_some_and(|k| k > 0), "{c:?}");
    (c.values[&Event::Allocs], c.values[&Event::AllocBytes])
}

#[test]
fn every_allocation_and_byte_is_counted() {
    // The difference cancels the runtime's own start-up allocations.
    let (a1, b1) = counted(1000, 100, None);
    let (a2, b2) = counted(3000, 100, None);
    assert_eq!((a2 - a1, b2 - b1), (2000, 200_000));
}

#[test]
fn a_region_counts_only_its_own_allocations() {
    assert_eq!(counted(500, 64, Some("region")), (500, 32_000));
}

// spin's exec mode closes every inherited descriptor first.
#[test]
fn an_execd_child_is_counted() {
    let (a1, b1) = counted(1000, 100, Some("exec"));
    let (a2, b2) = counted(3000, 100, Some("exec"));
    assert_eq!((a2 - a1, b2 - b1), (2000, 200_000));
}

#[test]
fn a_forked_child_is_counted() {
    let (a1, b1) = counted(1000, 100, Some("fork"));
    let (a2, b2) = counted(3000, 100, Some("fork"));
    assert_eq!((a2 - a1, b2 - b1), (2000, 200_000));
}

#[test]
fn a_failing_posix_memalign_leaves_errno_alone() {
    let spin = spin();
    measure::run_memory(
        &command(&[spin.to_str().unwrap(), "errno"]),
        false,
        &options(),
    )
    .unwrap();
}

/// Compiles C `sources` (name, text) in `dir` with `args`; false (with a
/// note) when there is no C compiler.
fn cc(dir: &std::path::Path, sources: &[(&str, &str)], args: &[&str]) -> bool {
    for (name, text) in sources {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    match std::process::Command::new(&cc)
        .args(args)
        .current_dir(dir)
        .status()
    {
        Ok(s) if s.success() => true,
        other => {
            eprintln!("skipped: no C compiler ({other:?})");
            false
        }
    }
}

#[test]
fn allocations_in_a_linked_librarys_constructor_are_counted() {
    // The program's own libraries run their constructors before the
    // preloaded counter's (libstdc++ allocates its exception pool there).
    let dir = tempfile::tempdir().unwrap();
    let lib = "#include <stdlib.h>\nvoid *kept;\n\
               __attribute__((constructor)) static void init(void) { kept = malloc(12345); }\n";
    // Using `kept` links the library even under --as-needed (Ubuntu's
    // default), and fails the run if its constructor didn't run.
    let main = "extern void *kept;\nint main(void) { return kept ? 0 : 1; }\n";
    if !cc(
        dir.path(),
        &[("lib.c", lib)],
        &["-shared", "-fPIC", "-o", "libctor.so", "lib.c"],
    ) || !cc(
        dir.path(),
        &[("main.c", main)],
        &[
            "-o",
            "main",
            "main.c",
            "-L.",
            "-lctor",
            "-Wl,-rpath,$ORIGIN",
        ],
    ) {
        return;
    }
    let exe = dir.path().join("main");
    let c = measure::run_memory(&command(&[exe.to_str().unwrap()]), false, &options()).unwrap();
    assert!(c.values[&Event::AllocBytes] >= 12345, "{c:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn a_statically_linked_program_is_refused() {
    // A freestanding program that only exits: static, so the dynamic loader
    // (and LD_PRELOAD) never runs.
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("exit.c");
    let exe = dir.path().join("exit");
    std::fs::write(
        &src,
        "void _start(void) { __asm__ volatile(\"mov $60, %eax\\n xor %edi, %edi\\n syscall\"); }\n",
    )
    .unwrap();
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    match std::process::Command::new(&cc)
        .args(["-static", "-nostdlib", "-o"])
        .arg(&exe)
        .arg(&src)
        .status()
    {
        Ok(s) if s.success() => {}
        other => {
            eprintln!("skipped: no C compiler to build a static program ({other:?})");
            return;
        }
    }
    let cmd = command(&[exe.to_str().unwrap()]);
    let err = measure::run_memory(&cmd, false, &options()).unwrap_err();
    assert!(
        format!("{err:#}").contains("didn't load instbench's allocation counter"),
        "{err:#}"
    );
}
