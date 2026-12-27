//! instbench: count the instructions and cycles a benchmark spends, and
//! compare a change against its base, on your own machine.
//!
//! The binary is the tool; this library holds its parts, and
//! [`region`], which a benchmark program uses to mark the part to count.

pub mod compare;
pub mod config;
pub mod counters;
pub mod cpu;
pub mod doctor;
pub mod measure;
pub mod memory;
pub mod region;
pub mod report;
pub mod valgrind;
