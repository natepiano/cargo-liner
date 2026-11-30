//! Build script for `cargo-mend`.
//!
//! Stamps the binary with the git commit and a per-build id that mend's
//! findings cache is keyed on, records the sysroot the driver was built
//! against, records the rustc release, and on Unix points the linker and runtime loader at the
//! `librustc_driver` and LLVM shared libraries that `rustc_private` needs.

use std::env;
use std::env::consts::EXE_SUFFIX;
use std::ffi::OsStr;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

#[path = "src/rustc_release.rs"]
mod rustc_release;

use rustc_release::RUSTC_BIN;
use rustc_release::RUSTC_ENV;

const TOOLCHAIN_ENVIRONMENT: [&str; 3] = [RUSTC_ENV, "RUSTUP_HOME", "RUSTUP_TOOLCHAIN"];

pub(crate) fn main() {
    // Cargo reruns this script when a watched path changes.
    // Watch Git refs for `MEND_GIT_HASH` and package inputs for `MEND_BUILD_ID`.
    // The findings cache keys on `MEND_BUILD_ID`, so a new id after each source
    // edit stops the cache from reusing findings of an older build.
    // Cargo resolves these paths from the package root.
    println!("cargo:rerun-if-changed=../../.git/HEAD");
    println!("cargo:rerun-if-changed=../../.git/refs/heads");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    for variable in TOOLCHAIN_ENVIRONMENT {
        println!("cargo:rerun-if-env-changed={variable}");
    }

    if let Some(git_hash) = git_commit_hash() {
        println!("cargo:rustc-env=MEND_GIT_HASH={git_hash}");
    }
    if let Some(build_id) = build_id() {
        println!("cargo:rustc-env=MEND_BUILD_ID={build_id}");
    }
    if let Err(error) = configure_compiler() {
        eprintln!("cargo-mend build script failed: {error}");
        std::process::exit(1);
    }
}

fn configure_compiler() -> Result<(), String> {
    let rustc = env::var_os(RUSTC_ENV).unwrap_or_else(|| RUSTC_BIN.into());
    let sysroot = build_sysroot(&rustc)?;
    let release = rustc_release::read(&rustc)?;
    // Cargo reruns this script if a move removes the recorded compiler path.
    let recorded_rustc = sysroot.join("bin").join(format!("{RUSTC_BIN}{EXE_SUFFIX}"));
    println!("cargo:rerun-if-changed={}", recorded_rustc.display());
    println!("cargo:rustc-env=MEND_BUILD_SYSROOT={}", sysroot.display());
    println!("cargo:rustc-env=MEND_BUILD_RUSTC_RELEASE={release}");

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    configure_unix_rpath(&sysroot)?;
    Ok(())
}

fn build_id() -> Option<String> {
    let duration = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    Some(duration.as_nanos().to_string())
}

fn git_commit_hash() -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let hash = stdout.trim();
    if hash.is_empty() {
        return None;
    }
    Some(hash.to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn configure_unix_rpath(sysroot: &Path) -> Result<(), String> {
    let host = env::var("HOST").map_err(|error| format!("Cargo did not supply HOST: {error}"))?;
    let rustc_lib_dir = sysroot.join("lib");
    let target_lib_dir = sysroot.join("lib").join("rustlib").join(host).join("lib");

    // `librustc_driver` is NEEDED-linked against the bundled LLVM shared library,
    // which lives in `rustc_lib_dir` (`<sysroot>/lib`), outside the rustlib library
    // directory rustc searches. Without this `-L`, the linker cannot resolve
    // `-lLLVM-*` and the build fails with `cannot find -lLLVM-...`. The rpath
    // below covers runtime lookup; `configure_unix_rpath` emits this link-time search path.
    println!("cargo:rustc-link-search=native={}", rustc_lib_dir.display());

    println!(
        "cargo:rustc-link-arg=-Wl,-rpath,{}",
        rustc_lib_dir.display()
    );
    println!(
        "cargo:rustc-link-arg=-Wl,-rpath,{}",
        target_lib_dir.display()
    );
    Ok(())
}

fn build_sysroot(rustc: &OsStr) -> Result<PathBuf, String> {
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .map_err(|error| format!("failed to run `rustc --print sysroot`: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "`rustc --print sysroot` failed with status {}",
            output.status
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("sysroot output was not UTF-8: {error}"))?;
    Ok(PathBuf::from(stdout.trim()))
}
