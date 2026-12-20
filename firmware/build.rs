//! Stamps the programs' version from git before the crate compiles: the
//! analog of the `MSBuild` target that `Nerdbank.GitVersioning` runs before a
//! .NET build, reading the `version.json` at the repository root.
//! `env!("FIRMWARE_VERSION")` in the programs reads it.
//!
//! It also picks each program's linker script: `link-dram.x` for a program
//! named `dram-*`, which `rockchip-run` loads into DRAM after Rockchip's DDR
//! init blob, `link-loader.x` for the resident loader (`dram-loader`), at
//! the top of DRAM, and `link.x`, for the system SRAM, for the rest.

use std::{fs, process::Command};

use nerdbank_gitversioning::{GitContext, GitEngine, VersionOracle};

fn main() {
    let version = nbgv_version().unwrap_or_else(|reason| {
        // Not worth failing a build over, but worth saying why it looks odd.
        println!("cargo:warning=falling back to git describe: {reason}");
        git(&["describe", "--tags", "--always", "--dirty"])
            .unwrap_or_else(|| "0.0.0-unknown".to_owned())
    });
    println!("cargo:rustc-env=FIRMWARE_VERSION={version}");
    // The same as one number, as signed updates carry it (ab-boot's
    // `update::version`): major, minor and patch. 0 if it is not one.
    println!(
        "cargo:rustc-env=FIRMWARE_VERSION_NUMBER={}",
        number(&version)
    );

    link_scripts();

    println!("cargo:rerun-if-changed=../version.json");
    // Rerun on a commit or checkout. In a worktree `.git` is a file, so ask
    // git where HEAD, its log and the index are rather than naming `.git/HEAD`.
    for path in ["HEAD", "logs/HEAD", "index"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
}

/// `major.minor.patch`, with anything after a `+` or `-`, as one number:
/// major, minor and patch in 16, 16 and 32 bits.
fn number(version: &str) -> u64 {
    let core = version.split(['+', '-']).next().unwrap_or("");
    let parts: Vec<u64> = core.split('.').filter_map(|p| p.parse().ok()).collect();
    match parts[..] {
        [major, minor, patch] if major <= 0xFFFF && minor <= 0xFFFF && patch <= 0xFFFF_FFFF => {
            (major << 48) | (minor << 32) | patch
        }
        _ => 0,
    }
}

fn link_scripts() {
    println!("cargo:rerun-if-changed=src/bin");
    let bins = fs::read_dir("src/bin").expect("reading src/bin");
    for entry in bins {
        let path = entry.expect("reading src/bin").path();
        // Programs are files; folders such as `common` hold shared modules.
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|n| n.to_str()) else {
            continue;
        };
        let script = if name == "dram-loader" {
            "link-loader.x"
        } else if name.starts_with("dram-") {
            "link-dram.x"
        } else {
            "link.x"
        };
        println!("cargo:rustc-link-arg-bin={name}=-T{script}");
    }
}

/// The version Nerdbank.GitVersioning calculates from `version.json` and the
/// number of commits since it last changed.
fn nbgv_version() -> Result<String, String> {
    let context = GitContext::create(".", None, GitEngine::ReadOnly)
        .map_err(|e| format!("opening the repository: {e}"))?;
    let oracle =
        VersionOracle::new(&context, None).map_err(|e| format!("calculating the version: {e}"))?;
    Ok(oracle.assembly_informational_version())
}

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
