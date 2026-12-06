//! Build script: cargo compiles and runs it before building the crate, like
//! an MSBuild target that runs before compilation. It puts the linker scripts
//! (`link.x` for the system SRAM, `link-dram.x` for DRAM) on the linker search
//! path for crates that link against this one, so a `-T` argument finds them.

use std::{env, fs, path::PathBuf};

fn main() {
    if env::var_os("CARGO_FEATURE_RT").is_none() {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
    for script in ["link.x", "link-dram.x"] {
        fs::copy(script, out.join(script)).expect("copying a linker script to OUT_DIR");
        println!("cargo:rerun-if-changed={script}");
    }
    println!("cargo:rustc-link-search={}", out.display());
}
