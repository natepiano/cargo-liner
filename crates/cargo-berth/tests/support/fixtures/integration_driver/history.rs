//! Git histories shared by recorded builders and live board operations.

use std::fs;
use std::path::Path;

use tempfile::tempdir;

use crate::fixtures::git_driver::GitDriver;

/// A sequence editor command that writes the lines of the rebase list in the opposite order.
const REVERSE_REBASE_LIST: &str =
    r#"reverse() { sed '1!G;h;$!d' "$1" > "$1.new" && mv "$1.new" "$1"; }; reverse"#;

impl GitDriver {
    /// Rebase the branch of `checkout` onto `base` with its commits in the opposite order.
    ///
    /// # Panics
    /// Panics when the rebase fails.
    pub(crate) fn rebase_in_reverse_order(self, checkout: &Path, base: &str) {
        let rebase = self.output_with_environment(
            checkout,
            &["rebase", "--quiet", "-i", base],
            "GIT_SEQUENCE_EDITOR",
            REVERSE_REBASE_LIST,
        );
        assert!(
            rebase.status.success(),
            "{}",
            String::from_utf8_lossy(&rebase.stderr)
        );
    }

    /// Commit the library source on the selected base and return its tip.
    ///
    /// # Panics
    /// Panics when a Git command or a fixture file fails.
    #[must_use]
    pub(crate) fn commit_library_target_from_base(
        self,
        repository_root: &Path,
        phase_start_head: &str,
        source: &str,
        message: &str,
    ) -> String {
        self.run(
            repository_root,
            [
                "-c",
                "core.hooksPath=/dev/null",
                "reset",
                "--hard",
                phase_start_head,
            ],
        );
        fs::write(repository_root.join("src/lib.rs"), source).expect("target source should write");
        self.run(repository_root, ["add", "src/lib.rs"]);
        self.run(
            repository_root,
            [
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                message,
            ],
        );
        self.stdout(repository_root, ["rev-parse", "HEAD"])
    }

    /// Commit a competing scope with a private index and return its tip.
    ///
    /// # Panics
    /// Panics when a Git command or a fixture file fails.
    #[must_use]
    pub(crate) fn commit_competitor_scope(
        self,
        repository_root: &Path,
        scope_path: &str,
        phase_start_head: &str,
        reservation_index: usize,
    ) -> String {
        let scratch = tempdir().expect("competitor scratch directory should exist");
        let index_path = scratch.path().join("index");
        let source_path = scratch.path().join("competitor.rs");
        fs::write(&source_path, "pub fn competitor() {}\n")
            .expect("competitor source should write");

        self.git_with_index(
            repository_root,
            &index_path,
            &["read-tree", phase_start_head],
        );
        let blob = self.git_with_index(
            repository_root,
            &index_path,
            &[
                "hash-object",
                "-w",
                "--path",
                scope_path,
                source_path
                    .to_str()
                    .expect("competitor source path should be UTF-8"),
            ],
        );
        self.git_with_index(
            repository_root,
            &index_path,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("100644,{blob},{scope_path}"),
            ],
        );
        let tree = self.git_with_index(repository_root, &index_path, &["write-tree"]);
        let protected_tip = self.git_with_index(
            repository_root,
            &index_path,
            &[
                "commit-tree",
                &tree,
                "-p",
                phase_start_head,
                "-m",
                "competitor work inside its own scope",
            ],
        );
        // The reference keeps the competitor commit reachable for the reservation.
        self.run(
            repository_root,
            [
                "update-ref",
                &format!("refs/heads/competitor-{reservation_index}"),
                &protected_tip,
            ],
        );
        protected_tip
    }

    /// Commit outside the protected scopes and return the new trunk tip.
    ///
    /// # Panics
    /// Panics when a Git command or a fixture file fails.
    #[must_use]
    pub(crate) fn advance_trunk(self, repository_root: &Path, marker: &str) -> String {
        let advancing_source = format!("src/advanced-{marker}.rs");
        let message = format!("{marker} advance past the proof");
        fs::write(
            repository_root.join(&advancing_source),
            "pub fn advanced() {}\n",
        )
        .expect("advancing source should write");
        self.run(repository_root, ["add", &advancing_source]);
        self.run(
            repository_root,
            [
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                &message,
            ],
        );
        self.stdout(repository_root, ["rev-parse", "HEAD"])
    }

    fn git_with_index(
        self,
        repository_root: &Path,
        index_path: &Path,
        arguments: &[&str],
    ) -> String {
        let output = self.output_with_environment(
            repository_root,
            arguments,
            "GIT_INDEX_FILE",
            index_path.to_str().expect("index path should be UTF-8"),
        );
        assert!(
            output.status.success(),
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git output should be UTF-8")
            .trim()
            .to_owned()
    }
}

/// Remove the loose object of `commit`, so that Git cannot read it.
///
/// # Panics
/// Panics when `commit` is not a loose object of `repository_root`.
pub fn remove_loose_object(repository_root: &Path, commit: &str) {
    let (object_directory, object_file) = commit.split_at(2);
    fs::remove_file(
        repository_root
            .join(".git/objects")
            .join(object_directory)
            .join(object_file),
    )
    .expect("commit object should delete");
}
