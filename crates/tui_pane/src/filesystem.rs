//! Filesystem helpers.

use std::fs;
use std::path::Path;

use walkdir::WalkDir;

/// Stat `target_path`, returning zero on every metadata error.
#[must_use]
pub fn file_size_or_zero(target_path: &Path) -> u64 {
    fs::metadata(target_path).map_or(0, |meta| meta.len())
}

/// Sum regular file sizes under `root`. Skip traversal and metadata errors.
#[must_use]
pub fn total_bytes_under(root: &Path) -> u64 {
    WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            entry
                .file_type()
                .is_file()
                .then(|| entry.metadata().ok().map(|metadata| metadata.len()))
                .flatten()
        })
        .sum()
}

/// Keep ASCII letters, digits, hyphens, periods, and underscores.
/// Replace each other character with a hyphen.
#[must_use]
pub fn ascii_filename_component(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect()
}

/// Keep ASCII letters, digits, hyphens, and underscores.
/// Replace each other character with a hyphen, then trim edge hyphens.
/// The result can be empty. This filter permits names reserved by some platforms.
#[must_use]
pub fn ascii_trimmed_filename_stem(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    sanitized.trim_matches('-').to_string()
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;

    #[test]
    fn ascii_filename_component_replaces_disallowed_characters() {
        // `ascii_filename_component` replaces colons with hyphens because Windows paths forbid
        // colons. It keeps the digits, periods, and existing hyphens so the timestamp still
        // identifies the run.
        assert_eq!(
            ascii_filename_component("2026-05-25T17:20:44.592-04:00"),
            "2026-05-25T17-20-44.592-04-00"
        );
        assert_eq!(ascii_filename_component("run-abc"), "run-abc");
    }

    #[test]
    fn metadata_errors_return_zero_and_files_report_their_length() {
        let directory = tempfile::tempdir().expect("tempdir");
        let file = directory.path().join("payload");
        assert_eq!(file_size_or_zero(&file), 0);
        fs::write(&file, b"payload").expect("write");
        assert_eq!(file_size_or_zero(&file), 7);
        assert_eq!(file_size_or_zero(&file.join("not-a-directory")), 0);
    }

    #[cfg(unix)]
    #[test]
    fn metadata_follows_symbolic_links() {
        let directory = tempfile::tempdir().expect("tempdir");
        let file = directory.path().join("payload");
        let link = directory.path().join("link");
        fs::write(&file, b"payload").expect("write");
        std::os::unix::fs::symlink(&file, &link).expect("symlink");
        assert_eq!(file_size_or_zero(&link), file_size_or_zero(&file));
    }
}
