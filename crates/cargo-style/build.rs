//! Set the program version from the crate sources.

use std::error::Error;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use sha2::Digest;
use sha2::Sha256;

const PROGRAM_ROOTS: &[&str] = &["build.rs", "Cargo.toml", "src"];

fn main() -> Result<(), Box<dyn Error>> {
    let root = if env!("CARGO_PKG_NAME") == "cargo-style-ticket" {
        Path::new("../../..")
    } else {
        Path::new("")
    };
    let mut program_sources = Vec::new();
    for entry in PROGRAM_ROOTS {
        let path = root.join(entry);
        println!("cargo:rerun-if-changed={}", path.display());
        collect_files(&path, &mut program_sources)?;
    }
    program_sources.sort();
    println!(
        "cargo:rustc-env=CARGO_STYLE_PROGRAM_VERSION={}",
        digest(root, &program_sources)?
    );
    Ok(())
}

fn collect_files(path: &Path, files: &mut Vec<PathBuf>) -> Result<(), Box<dyn Error>> {
    if path.is_dir() {
        for entry in fs::read_dir(path)? {
            collect_files(&entry?.path(), files)?;
        }
    } else {
        files.push(path.to_owned());
    }
    Ok(())
}

fn digest(root: &Path, sources: &[PathBuf]) -> Result<String, Box<dyn Error>> {
    let mut digest = Sha256::new();
    for source in sources {
        let bytes = fs::read(source)?;
        digest.update(source.strip_prefix(root)?.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(u64::try_from(bytes.len())?.to_le_bytes());
        digest.update(bytes);
    }
    let mut version = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(version, "{byte:02x}")?;
    }
    Ok(version)
}
