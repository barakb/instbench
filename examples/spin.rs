//! A program with a known amount of work, for instbench's tests and as a
//! region example: `spin <iterations> [region]`.
//!
//! In region mode it does three times the work outside the region (setup
//! that must not be counted), then `iterations` inside it.

use std::hint::black_box;

fn work(n: u64) -> u64 {
    let mut acc = 0u64;
    for i in 0..n {
        acc = black_box(acc.wrapping_mul(31).wrapping_add(i));
    }
    acc
}

fn main() {
    let mut args = std::env::args().skip(1);
    let n: u64 = args
        .next()
        .and_then(|a| a.parse().ok())
        .expect("spin <iterations> [region]");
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
