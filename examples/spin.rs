//! A program with a known amount of work, for instbench's tests and as a
//! region example:
//!
//! - `spin <iterations> [region]` runs a loop;
//! - `spin alloc <count> <bytes> [region|exec|fork]` makes `count`
//!   allocations of `bytes` each, in this process, in a child it execs (with
//!   every inherited descriptor closed, as Python's `subprocess` does), or in
//!   a child it forks;
//! - `spin errno` checks that a failing `posix_memalign` leaves `errno` alone.
//!
//! In region mode it does three times the work outside the region (setup
//! that must not be counted), then the asked-for work inside it.

use std::hint::black_box;

fn work(n: u64) -> u64 {
    let mut acc = 0u64;
    for i in 0..n {
        acc = black_box(acc.wrapping_mul(31).wrapping_add(i));
    }
    acc
}

/// `count` allocations of `bytes`, each freed before the next.
fn allocate(count: u64, bytes: usize) {
    for _ in 0..count {
        black_box(Vec::<u8>::with_capacity(bytes));
    }
}

fn alloc_mode(mut args: impl Iterator<Item = String>) {
    let usage = "spin alloc <count> <bytes> [region|exec|fork]";
    let count: u64 = args.next().and_then(|a| a.parse().ok()).expect(usage);
    let bytes: usize = args.next().and_then(|a| a.parse().ok()).expect(usage);
    match args.next().as_deref() {
        None => allocate(count, bytes),
        Some("region") => {
            let mut r = instbench::region::Region::from_env();
            allocate(3 * count, bytes);
            r.measure(|| allocate(count, bytes));
            allocate(3 * count, bytes);
        }
        Some("exec") => {
            use std::os::unix::process::CommandExt;
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["alloc", &count.to_string(), &bytes.to_string()]);
            // SAFETY: close_range is async-signal-safe.
            unsafe {
                child.pre_exec(|| {
                    libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32);
                    Ok(())
                });
            }
            let status = child.status().unwrap();
            assert!(status.success());
        }
        Some("fork") => {
            // SAFETY: the child only allocates and exits.
            match unsafe { libc::fork() } {
                0 => {
                    allocate(count, bytes);
                    // SAFETY: ends the child without running the parent's exit code.
                    unsafe { libc::_exit(0) };
                }
                pid if pid > 0 => {
                    let mut status = 0;
                    // SAFETY: waits for the child just forked.
                    unsafe { libc::waitpid(pid, &mut status, 0) };
                    assert_eq!(status, 0);
                }
                _ => panic!("fork failed"),
            }
        }
        Some(other) => panic!("{usage}: unknown {other:?}"),
    }
}

/// Exits non-zero unless a failing `posix_memalign` returns ENOMEM and
/// leaves `errno` as it was, as POSIX requires.
fn errno_mode() {
    let mut p = std::ptr::null_mut();
    // SAFETY: sets this thread's errno, then asks for an impossible block.
    let (r, after) = unsafe {
        *libc::__errno_location() = 1234;
        let r = libc::posix_memalign(&mut p, 64, usize::MAX / 2);
        (r, *libc::__errno_location())
    };
    if r != libc::ENOMEM || after != 1234 {
        eprintln!("posix_memalign returned {r}, errno {after} (want ENOMEM, 1234)");
        std::process::exit(1);
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let first = args.next().expect("spin <iterations> [region]");
    if first == "alloc" {
        return alloc_mode(args);
    }
    if first == "errno" {
        return errno_mode();
    }
    let n: u64 = first.parse().expect("spin <iterations> [region]");
    let region = args.next().as_deref() == Some("region");
    if region {
        let mut r = instbench::region::Region::from_env();
        black_box(work(3 * n));
        let out = r.measure(|| work(n));
        black_box(out);
        black_box(work(3 * n));
    } else {
        black_box(work(n));
    }
}
