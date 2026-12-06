use std::path::Path;

use notify::event::EventKind;

use crate::constants::CARGO_CONFIG;
use crate::constants::CARGO_CONFIG_TOML;
use crate::constants::CARGO_LOCK;
use crate::constants::CARGO_TOML;
use crate::constants::DOT_CARGO_DIR;
use crate::constants::GIT_DIR;
use crate::constants::RUST_TOOLCHAIN;
use crate::constants::RUST_TOOLCHAIN_TOML;
use crate::constants::TARGET_DIR;
use crate::project::AbsolutePath;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LintTriggerKind {
    Manifest,
    Lockfile,
    RustSource,
    /// Synthetic trigger fired by the app's post-startup staleness check
    /// (see `App::kick_off_startup_lints`), not produced by a watcher event.
    Startup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LintEventKind {
    CreateOrModify,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LintTriggerEvent {
    pub project_root: AbsolutePath,
    pub trigger:      LintTriggerKind,
    pub event_kind:   LintEventKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LintTriggerDecision {
    Ignore,
    Trigger(LintTriggerEvent),
}

impl LintTriggerEvent {
    pub const fn is_removal(&self) -> bool { matches!(self.event_kind, LintEventKind::Remove) }
}

/// Kind of trigger for a `cargo metadata` refresh. Driven by the same
/// watcher events that drive lint runs; callers dispatch a refresh on any
/// match. See `docs/cargo_metadata.md` → **In-flight race handling** for
/// why the fingerprint — rather than the kind — decides whether a pending
/// spawn is still relevant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CargoMetadataTriggerKind {
    Manifest,
    Lockfile,
    Toolchain,
    Config,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CargoMetadataRefreshDecision {
    Ignore,
    Refresh(CargoMetadataTriggerKind),
}

/// Does `path` (under `project_root`) warrant a `cargo metadata` refresh?
///
/// Hits:
/// - `<any>/Cargo.toml`
/// - `<any>/Cargo.lock`
/// - `<any>/rust-toolchain` or `<any>/rust-toolchain.toml`
/// - `<any>/.cargo/config` or `<any>/.cargo/config.toml`
///
/// Skips events under `target/` and `.git/` directories. The
/// `path.starts_with(project_root)` gate ensures out-of-tree hits do not
/// leak in through the shared recursive watch — the ancestor
/// `.cargo/config` case that lives *above* the project is handled
/// separately by the ancestor watch-set subsystem.
pub(crate) fn classify_cargo_metadata_event_path(
    project_root: &Path,
    path: &Path,
) -> CargoMetadataRefreshDecision {
    if !path.starts_with(project_root) {
        return CargoMetadataRefreshDecision::Ignore;
    }
    if path.components().any(|component| {
        let part = component.as_os_str();
        part == TARGET_DIR || part == GIT_DIR
    }) {
        return CargoMetadataRefreshDecision::Ignore;
    }
    classify_cargo_metadata_basename(path)
}

/// Basename-only variant used by the ancestor `.cargo/` watch-set path,
/// where the `starts_with(project_root)` gate does not apply.
pub(crate) fn classify_cargo_metadata_basename(path: &Path) -> CargoMetadataRefreshDecision {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return CargoMetadataRefreshDecision::Ignore;
    };
    let kind = match file_name {
        CARGO_TOML => CargoMetadataTriggerKind::Manifest,
        CARGO_LOCK => CargoMetadataTriggerKind::Lockfile,
        RUST_TOOLCHAIN | RUST_TOOLCHAIN_TOML => CargoMetadataTriggerKind::Toolchain,
        CARGO_CONFIG | CARGO_CONFIG_TOML
            if path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|name| name == DOT_CARGO_DIR) =>
        {
            CargoMetadataTriggerKind::Config
        },
        _ => return CargoMetadataRefreshDecision::Ignore,
    };
    CargoMetadataRefreshDecision::Refresh(kind)
}

pub(crate) fn classify_event_path(
    project_root: &Path,
    event_kind: EventKind,
    path: &Path,
) -> LintTriggerDecision {
    if !path.starts_with(project_root) {
        return LintTriggerDecision::Ignore;
    }
    if path.components().any(|component| {
        let part = component.as_os_str();
        part == TARGET_DIR || part == GIT_DIR
    }) {
        return LintTriggerDecision::Ignore;
    }

    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return LintTriggerDecision::Ignore;
    };
    let trigger = if file_name == CARGO_TOML {
        LintTriggerKind::Manifest
    } else if file_name == CARGO_LOCK {
        LintTriggerKind::Lockfile
    } else if path.extension().is_some_and(|ext| ext == "rs") {
        LintTriggerKind::RustSource
    } else {
        return LintTriggerDecision::Ignore;
    };

    let event_kind = match event_kind {
        EventKind::Remove(_) => LintEventKind::Remove,
        EventKind::Any | EventKind::Create(_) | EventKind::Modify(_) => {
            LintEventKind::CreateOrModify
        },
        EventKind::Access(_) | EventKind::Other => {
            // EventKind::Access (file opens/reads/closes) is not a reason to re-lint.
            // The Linux inotify backend can surface these; ignore them so a bare
            // read never triggers a run. The watcher already masks them out via
            // `EventKindMask::CORE`; this keeps the classifier correct regardless
            // of the watcher's config. EventKind::Other remains ignored too.
            return LintTriggerDecision::Ignore;
        },
    };

    LintTriggerDecision::Trigger(LintTriggerEvent {
        project_root: AbsolutePath::from(project_root),
        trigger,
        event_kind,
    })
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::Path;

    use notify::event::DataChange;
    use notify::event::ModifyKind;

    use super::*;

    #[test]
    fn relevant_changes_ignore_git_and_target_paths() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        let modify_kind = EventKind::Modify(ModifyKind::Data(DataChange::Any));

        assert!(matches!(
            classify_event_path(
                project_dir.path(),
                modify_kind,
                &project_dir.path().join("src/main.rs")
            ),
            LintTriggerDecision::Trigger(LintTriggerEvent {
                trigger: LintTriggerKind::RustSource,
                ..
            })
        ));
        assert!(matches!(
            classify_event_path(
                project_dir.path(),
                modify_kind,
                &project_dir.path().join("Cargo.toml")
            ),
            LintTriggerDecision::Trigger(LintTriggerEvent {
                trigger: LintTriggerKind::Manifest,
                ..
            })
        ));
        assert_eq!(
            classify_event_path(
                project_dir.path(),
                modify_kind,
                &project_dir.path().join("target/debug/app")
            ),
            LintTriggerDecision::Ignore
        );
        assert_eq!(
            classify_event_path(
                project_dir.path(),
                modify_kind,
                &project_dir.path().join(".git/index")
            ),
            LintTriggerDecision::Ignore
        );
    }

    #[test]
    fn cargo_metadata_basename_classifier_matches_irrespective_of_project_root() {
        // The basename-only variant is how the (future) ancestor `.cargo/`
        // watch-set subsystem will classify events that live *above* any
        // registered project, where the `starts_with(project_root)` gate
        // on `classify_cargo_metadata_event_path` would filter them out.

        let hits = [
            (
                Path::new("/home/user/.cargo/config.toml"),
                CargoMetadataTriggerKind::Config,
            ),
            (
                Path::new("/home/user/.cargo/config"),
                CargoMetadataTriggerKind::Config,
            ),
            (
                Path::new("/opt/proj/Cargo.toml"),
                CargoMetadataTriggerKind::Manifest,
            ),
            (
                Path::new("/opt/proj/Cargo.lock"),
                CargoMetadataTriggerKind::Lockfile,
            ),
            (
                Path::new("/opt/proj/rust-toolchain"),
                CargoMetadataTriggerKind::Toolchain,
            ),
            (
                Path::new("/opt/proj/rust-toolchain.toml"),
                CargoMetadataTriggerKind::Toolchain,
            ),
        ];
        for (path, expected) in hits {
            assert_eq!(
                classify_cargo_metadata_basename(path),
                CargoMetadataRefreshDecision::Refresh(expected),
                "expected basename hit for {}",
                path.display()
            );
        }

        // `classify_cargo_metadata_basename` rejects `CARGO_CONFIG_TOML` and
        // `CARGO_CONFIG` outside `DOT_CARGO_DIR`, preventing unrelated TOML files
        // from refreshing metadata.
        let misses = [
            Path::new("/home/user/some/config.toml"),
            Path::new("/etc/config"),
            Path::new("/home/user/Cargo.toml.bak"),
        ];
        for path in misses {
            assert_eq!(
                classify_cargo_metadata_basename(path),
                CargoMetadataRefreshDecision::Ignore,
                "unexpected basename hit for {}",
                path.display()
            );
        }
    }

    #[test]
    fn cargo_metadata_classifier_hits_manifest_lock_toolchain_and_cargo_config() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        let root = project_dir.path();

        let hits = [
            (root.join("Cargo.toml"), CargoMetadataTriggerKind::Manifest),
            (root.join("Cargo.lock"), CargoMetadataTriggerKind::Lockfile),
            (
                root.join("rust-toolchain.toml"),
                CargoMetadataTriggerKind::Toolchain,
            ),
            (
                root.join("rust-toolchain"),
                CargoMetadataTriggerKind::Toolchain,
            ),
            (
                root.join(".cargo/config.toml"),
                CargoMetadataTriggerKind::Config,
            ),
            (root.join(".cargo/config"), CargoMetadataTriggerKind::Config),
            (
                root.join("nested/member/Cargo.toml"),
                CargoMetadataTriggerKind::Manifest,
            ),
        ];
        for (path, expected) in hits {
            assert_eq!(
                classify_cargo_metadata_event_path(root, &path),
                CargoMetadataRefreshDecision::Refresh(expected),
                "expected metadata trigger for {}",
                path.display()
            );
        }

        let misses = [
            root.join("src/main.rs"),
            root.join("README.md"),
            root.join("Cargo.toml.bak"),
            root.join("target/debug/build.lock"),
            root.join(".git/config"),
            // `classify_cargo_metadata_event_path` must reject this config.toml
            // because its parent is not `DOT_CARGO_DIR`.
            root.join("docs/config.toml"),
        ];
        for path in &misses {
            assert_eq!(
                classify_cargo_metadata_event_path(root, path),
                CargoMetadataRefreshDecision::Ignore,
                "unexpected metadata trigger for {}",
                path.display()
            );
        }
    }
}
