use std::collections::BTreeMap;
use std::env;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

pub(crate) use tui_pane::FileContentHash as FileStamp;

use crate::constants::CARGO_CONFIG;
use crate::constants::CARGO_CONFIG_TOML;
use crate::constants::CARGO_LOCK;
use crate::constants::CARGO_TOML;
use crate::constants::DOT_CARGO_DIR;
use crate::constants::RUST_TOOLCHAIN;
use crate::constants::RUST_TOOLCHAIN_TOML;

/// Inputs whose bytes determine a cargo-metadata invocation's result.
/// Equality on the whole fingerprint decides whether a pending metadata
/// spawn is still relevant or needs to be discarded.
///
/// See `docs/cargo_metadata.md` → `ManifestFingerprint` for the full
/// rationale (content-hash authoritative, `(mtime, len)` as a pre-check,
/// inode deliberately omitted).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ManifestFingerprint {
    pub manifest:       FileStamp,
    pub lockfile:       Option<FileStamp>,
    pub rust_toolchain: Option<FileStamp>,
    /// Every ancestor `.cargo/config[.toml]` candidate path, recorded as
    /// present (`Some`) or absent (`None`). A `None → Some` transition is
    /// itself a diff and invalidates the cached metadata.
    pub configs:        BTreeMap<PathBuf, Option<FileStamp>>,
}

#[cfg(test)]
thread_local! {
    /// Counts fingerprint captures for cost tests.
    pub(crate) static FINGERPRINT_CAPTURES: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

impl ManifestFingerprint {
    /// Capture every input that can affect `cargo metadata`'s output for a
    /// workspace: the manifest, the lockfile, an optional `rust-toolchain`
    /// file, and every ancestor `.cargo/config[.toml]` candidate up to
    /// `CARGO_HOME`.
    ///
    /// Missing files are represented as `None` in [`Self::configs`]; a
    /// `None → Some` transition on any config slot is a real change and
    /// invalidates the cached metadata even though no tracked-file edit occurred.
    pub(crate) fn capture(workspace_root: &Path) -> io::Result<Self> {
        #[cfg(test)]
        FINGERPRINT_CAPTURES.with(|captures| captures.set(captures.get() + 1));
        let manifest = FileStamp::from_path(&workspace_root.join(CARGO_TOML))?;
        let lockfile = optional_stamp(&workspace_root.join(CARGO_LOCK))?;
        let rust_toolchain = toolchain_stamp(workspace_root)?;
        let configs = capture_config_chain(workspace_root)?;
        Ok(Self {
            manifest,
            lockfile,
            rust_toolchain,
            configs,
        })
    }
}

fn optional_stamp(path: &Path) -> io::Result<Option<FileStamp>> {
    match FileStamp::from_path(path) {
        Ok(stamp) => Ok(Some(stamp)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Find `rust-toolchain.toml` or `rust-toolchain` in `workspace_root` or any
/// ancestor up to (and including) the filesystem root. Cargo uses the first
/// match it finds walking upward, and toolchain selection can shift
/// `target_directory` (e.g. via `[build] target = ...`), so the file is
/// part of the fingerprint.
fn toolchain_stamp(workspace_root: &Path) -> io::Result<Option<FileStamp>> {
    for ancestor in workspace_root.ancestors() {
        for name in [RUST_TOOLCHAIN_TOML, RUST_TOOLCHAIN] {
            let candidate = ancestor.join(name);
            if let Some(stamp) = optional_stamp(&candidate)? {
                return Ok(Some(stamp));
            }
        }
    }
    Ok(None)
}

/// Walk from `workspace_root` up to `CARGO_HOME`, recording a `FileStamp`
/// for every `.cargo/config` and `.cargo/config.toml` candidate path —
/// present files as `Some`, absent as `None`. Both legal filenames are
/// probed at each level; the `BTreeMap` keeps the keyset stable across
/// runs for equality comparisons.
fn capture_config_chain(workspace_root: &Path) -> io::Result<BTreeMap<PathBuf, Option<FileStamp>>> {
    let cargo_home = resolve_cargo_home();
    let mut configs = BTreeMap::new();
    let mut visited: Option<PathBuf> = None;

    for ancestor in workspace_root.ancestors() {
        for name in [CARGO_CONFIG_TOML, CARGO_CONFIG] {
            let candidate = ancestor.join(DOT_CARGO_DIR).join(name);
            configs.insert(candidate.clone(), optional_stamp(&candidate)?);
        }
        visited = Some(ancestor.to_path_buf());
        if cargo_home.as_ref().is_some_and(|home| ancestor == home) {
            return Ok(configs);
        }
    }

    // If the ancestor walk never reaches `cargo_home`, add its config candidates
    // to `configs` through `optional_stamp`, so user-wide ~/.cargo/config.toml
    // outside the project ancestry still affects the fingerprint.
    if let Some(home) = cargo_home
        && visited.as_deref() != Some(home.as_path())
    {
        for name in [CARGO_CONFIG_TOML, CARGO_CONFIG] {
            let candidate = home.join(name);
            configs.insert(candidate.clone(), optional_stamp(&candidate)?);
        }
    }
    Ok(configs)
}

/// Resolve `CARGO_HOME`: explicit env var wins; otherwise fall back to
/// `$HOME/.cargo`. Returns `None` only when neither is available — rare
/// enough that we tolerate an incomplete config chain rather than failing
/// the whole capture.
fn resolve_cargo_home() -> Option<PathBuf> {
    if let Ok(home) = env::var("CARGO_HOME")
        && !home.is_empty()
    {
        return Some(PathBuf::from(home));
    }
    dirs::home_dir().map(|home| home.join(DOT_CARGO_DIR))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn write_file(path: &Path, body: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
    }

    #[test]
    fn config_chain_records_absent_files_as_none() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        write_file(&workspace.join("Cargo.toml"), b"[package]\nname=\"x\"\n");

        let fp = ManifestFingerprint::capture(&workspace).unwrap();
        assert!(
            fp.configs.values().any(Option::is_none),
            "absent configs are recorded as None, not omitted"
        );
    }

    #[test]
    fn config_chain_none_to_some_invalidates() {
        let tmp = TempDir::new().unwrap();
        let workspace = tmp.path().join("ws");
        write_file(&workspace.join("Cargo.toml"), b"[package]\nname=\"x\"\n");

        let before = ManifestFingerprint::capture(&workspace).unwrap();

        // When `write_file` creates .cargo/config.toml in the ancestor chain,
        // `ManifestFingerprint::capture` must replace an absent `before.configs`
        // candidate with a present `FileStamp` in `after.configs`, changing the fingerprint.
        write_file(&workspace.join(".cargo/config.toml"), b"[build]\n");
        let after = ManifestFingerprint::capture(&workspace).unwrap();

        assert_ne!(
            before, after,
            "None → Some on a tracked config slot invalidates"
        );
    }
}
