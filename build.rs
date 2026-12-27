//! Builds the allocation counter (shim/alloc_shim.c) as a shared library,
//! which the binary embeds and preloads into benchmarks for `--memory`.

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=shim/alloc_shim.c");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("libinstbench_alloc.so");
    // to_command keeps the target's flags, sysroot, environment and any
    // compiler wrapper that cc chose, so a cross build makes a target shim.
    let status = cc::Build::new()
        .get_compiler()
        .to_command()
        .args(["-shared", "-fPIC", "-O2", "-Wall", "-Wextra", "-o"])
        .arg(&out)
        .arg("shim/alloc_shim.c")
        .status()
        .expect("running the C compiler for shim/alloc_shim.c (instbench needs one, e.g. gcc)");
    assert!(status.success(), "compiling shim/alloc_shim.c failed");
}
