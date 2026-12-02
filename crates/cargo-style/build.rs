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
    let mut program_sources = Vec::new();
    for root in PROGRAM_ROOTS {
        println!("cargo:rerun-if-changed={root}");
        collect_files(Path::new(root), &mut program_sources)?;
    }
    program_sources.sort();
    println!(
        "cargo:rustc-env=CARGO_STYLE_PROGRAM_VERSION={}",
        digest(&program_sources)?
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

fn digest(sources: &[PathBuf]) -> Result<String, Box<dyn Error>> {
    let mut digest = Sha256::new();
    for source in sources {
        let bytes = fs::read(source)?;
        digest.update(source.to_string_lossy().as_bytes());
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
