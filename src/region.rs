//! The benchmark's side of region counting: mark the part of the program
//! instbench should count, so setup (building inputs, loading data) and
//! teardown stay out of the numbers.
//!
//! The protocol is two pipes, named by the environment variable
//! `INSTBENCH_CTL=<write fd>,<read fd>`. The program writes `start\n` or
//! `stop\n` to the first and waits for one byte on the second: instbench
//! switches the counters on or off before it answers, so nothing the program
//! does after the answer is missed or miscounted. Any language can do this;
//! the README has a Python version.
//!
//! ```no_run
//! let mut region = instbench::region::Region::from_env();
//! let input = vec![1u64; 1_000_000]; // not counted
//! let sum: u64 = region.measure(|| input.iter().sum()); // counted
//! # let _ = sum;
//! ```

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;

/// The environment variable that carries the two pipe descriptors.
pub const ENV: &str = "INSTBENCH_CTL";

/// The program's handle on the counted region. Without instbench (the
/// variable unset) every call does nothing, so the program runs as usual.
pub struct Region {
    pipes: Option<(File, File)>,
}

impl Region {
    /// The handle instbench passed in, if any.
    pub fn from_env() -> Self {
        let pipes = std::env::var(ENV)
            .ok()
            .and_then(|v| parse(&v))
            .map(|(w, r)| {
                // SAFETY: instbench opened these descriptors for this process and
                // nothing else in it uses them.
                unsafe { (File::from_raw_fd(w), File::from_raw_fd(r)) }
            });
        Region { pipes }
    }

    /// Whether instbench is counting this run's regions.
    pub fn active(&self) -> bool {
        self.pipes.is_some()
    }

    /// Switches counting on.
    pub fn start(&mut self) {
        self.send(b"start\n");
    }

    /// Switches counting off.
    pub fn stop(&mut self) {
        self.send(b"stop\n");
    }

    /// Runs `f` with counting on.
    pub fn measure<T>(&mut self, f: impl FnOnce() -> T) -> T {
        self.start();
        let out = f();
        self.stop();
        out
    }

    fn send(&mut self, line: &[u8]) {
        if let Some((ctl, ack)) = &mut self.pipes {
            ctl.write_all(line).expect("instbench control pipe");
            let mut byte = [0u8];
            ack.read_exact(&mut byte).expect("instbench answer");
        }
    }
}

pub(crate) fn parse(value: &str) -> Option<(i32, i32)> {
    let (w, r) = value.split_once(',')?;
    Some((w.trim().parse().ok()?, r.trim().parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_names_two_descriptors() {
        assert_eq!(parse("5,7"), Some((5, 7)));
        assert_eq!(parse("5"), None);
        assert_eq!(parse("a,7"), None);
    }

    #[test]
    fn without_instbench_a_region_does_nothing() {
        // The test runner isn't started by instbench.
        let mut region = Region { pipes: None };
        assert!(!region.active());
        assert_eq!(region.measure(|| 3), 3);
    }
}
