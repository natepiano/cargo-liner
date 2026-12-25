//! The patch that each commit of two histories has for each path.

use std::path::Path;

use super::command;
use super::constants::GIT_COMBINED_MERGE_DIFF_ARG;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_FULL_HISTORY_ARG;
use super::constants::GIT_IGNORE_NO_SUBMODULES_ARG;
use super::constants::GIT_LEFT_COMMIT_MARK;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_NO_ABBREV_ARG;
use super::constants::GIT_NO_COLOR_ARG;
use super::constants::GIT_NO_EXTERNAL_DIFF_ARG;
use super::constants::GIT_NO_FOLLOW_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NO_SHOW_SIGNATURE_ARG;
use super::constants::GIT_NO_TEXT_CONVERSION_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PATCH_ARG;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_RAW_ARG;
use super::constants::GIT_RIGHT_COMMIT_MARK;
use super::constants::GIT_ROOT_ARG;
use super::constants::GIT_SHORT_SUBMODULE_DIFF_ARG;
use super::constants::GIT_SYMMETRIC_RANGE_INFIX;
use super::constants::GIT_THREE_CONTEXT_LINES_ARG;
use super::constants::HUNK_START;
use super::constants::PATCH_SECTION_START;
use super::constants::PATH_PATCH_RECORD_MARKER;
use super::constants::RAW_ENTRY_START;
use super::constants::RAW_MERGE_ENTRY_START;
use super::error::GitError;
use super::error::GitOutputSource;
use crate::ids::GitObjectId;

/// Whether two commits can be compared by their change of one path.
pub(super) enum PathPatch {
    /// The file modes, the status and the hunks. The hunks have no line numbers, so an equal change
    /// at another line is equal. A change without a hunk has the object IDs of both files.
    Identified(Vec<u8>),
    /// A merge wrote content that no parent has, or Git gave no patch for the path.
    Unidentified,
}

/// The change of one path in one commit.
pub(super) struct CommitPathPatch {
    pub(super) commit: GitObjectId,
    path:              Vec<u8>,
    pub(super) patch:  PathPatch,
}

impl CommitPathPatch {
    pub(super) fn changes(&self, path: &str) -> bool { self.path == path.as_bytes() }
}

/// The patches of the commits that only one of two histories has.
#[derive(Default)]
pub(super) struct PathPatches {
    pub(super) protected: Vec<CommitPathPatch>,
    pub(super) target:    Vec<CommitPathPatch>,
}

impl PathPatches {
    /// Read the patches of `paths` after `phase_start_head` with one `git log`.
    pub(super) fn read(
        repository_root: &Path,
        phase_start_head: &GitObjectId,
        protected_tip: &GitObjectId,
        target: &GitObjectId,
        paths: &[&str],
    ) -> Result<Self, GitError> {
        let mut arguments = Vec::from(
            [
                GIT_LOG_COMMAND,
                GIT_NUL_TERMINATED_ARG,
                GIT_RAW_ARG,
                GIT_PATCH_ARG,
                GIT_NO_ABBREV_ARG,
                GIT_NO_RENAMES_ARG,
                GIT_IGNORE_NO_SUBMODULES_ARG,
                GIT_NO_COLOR_ARG,
                GIT_NO_EXTERNAL_DIFF_ARG,
                GIT_NO_TEXT_CONVERSION_ARG,
                GIT_SHORT_SUBMODULE_DIFF_ARG,
                GIT_THREE_CONTEXT_LINES_ARG,
                GIT_NO_FOLLOW_ARG,
                GIT_FULL_HISTORY_ARG,
                GIT_COMBINED_MERGE_DIFF_ARG,
                GIT_ROOT_ARG,
                GIT_NO_SHOW_SIGNATURE_ARG,
            ]
            .map(str::to_owned),
        );
        arguments.extend([
            format!("--format=%x00{PATH_PATCH_RECORD_MARKER}%x00%m%H"),
            format!("{protected_tip}{GIT_SYMMETRIC_RANGE_INFIX}{target}"),
            format!("{GIT_EXCLUDE_REVISION_PREFIX}{phase_start_head}"),
            GIT_PATHSPEC_SEPARATOR.to_owned(),
        ]);
        arguments.extend(
            paths
                .iter()
                .map(|path| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{path}")),
        );
        let reply = command::query(repository_root, arguments)?.success()?;
        Self::parse(GitOutputSource::Child(&reply.source), &reply.output.stdout)
    }

    fn parse(source: GitOutputSource<'_>, output: &[u8]) -> Result<Self, GitError> {
        let separator = format!("\0{PATH_PATCH_RECORD_MARKER}\0");
        let mut path_patches = Self::default();
        let mut records = split_at(output, separator.as_bytes()).into_iter();
        if let Some(before_first) = records.next().filter(|before| !before.is_empty()) {
            return Err(invalid_record(source, before_first));
        }
        for record in records {
            let (header, changes) = split_field(record);
            let header_text =
                std::str::from_utf8(header).map_err(|_| invalid_record(source, header))?;
            let mut header_characters = header_text.chars();
            let patches = match header_characters.next() {
                Some(GIT_LEFT_COMMIT_MARK) => &mut path_patches.protected,
                Some(GIT_RIGHT_COMMIT_MARK) => &mut path_patches.target,
                _ => return Err(invalid_record(source, header)),
            };
            let commit = source.object_id(header_characters.as_str())?;
            patches.extend(parse_changes(changes).into_iter().map(|(path, patch)| {
                CommitPathPatch {
                    commit: commit.clone(),
                    path,
                    patch,
                }
            }));
        }
        Ok(path_patches)
    }
}

/// Parse the raw entries of one commit and the patch text after them.
fn parse_changes(changes: &[u8]) -> Vec<(Vec<u8>, PathPatch)> {
    let start = changes
        .iter()
        .position(|byte| !matches!(byte, b'\0' | b'\n'))
        .unwrap_or(changes.len());
    let mut rest = &changes[start..];
    let mut entries = Vec::new();
    while rest.first() == Some(&RAW_ENTRY_START) {
        let (entry, after_entry) = split_field(rest);
        let (path, after_path) = split_field(after_entry);
        entries.push((entry, path));
        rest = after_path;
    }
    let sections = patch_sections(rest.strip_prefix(b"\0").unwrap_or(rest));
    let one_section_for_each_entry = sections.len() == entries.len();
    entries
        .into_iter()
        .enumerate()
        .map(|(index, (entry, path))| {
            let patch = match sections.get(index) {
                Some(hunks)
                    if one_section_for_each_entry && !entry.starts_with(RAW_MERGE_ENTRY_START) =>
                {
                    identify(entry, hunks)
                },
                _ => PathPatch::Unidentified,
            };
            (path.to_vec(), patch)
        })
        .collect()
}

/// Read the hunks of each file in `text`, without the line numbers.
///
/// A file without a hunk has an empty section, for example a binary file.
fn patch_sections(text: &[u8]) -> Vec<Vec<u8>> {
    let mut sections = Vec::<Vec<u8>>::new();
    for line in text.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(PATCH_SECTION_START) {
            sections.push(Vec::new());
        } else if let Some(hunks) = sections.last_mut() {
            if line.starts_with(HUNK_START) {
                hunks.extend(HUNK_START);
            } else if !hunks.is_empty() {
                hunks.extend(line);
            }
        }
    }
    sections
}

/// Combine a raw entry (`:<mode> <mode> <object ID> <object ID> <status>`) with its hunks.
fn identify(entry: &[u8], hunks: &[u8]) -> PathPatch {
    if hunks.is_empty() {
        return PathPatch::Identified(entry.to_vec());
    }
    let fields = entry.split(|byte| *byte == b' ').collect::<Vec<_>>();
    let [old_mode, new_mode, _, _, status] = fields.as_slice() else {
        return PathPatch::Unidentified;
    };
    PathPatch::Identified([*old_mode, *new_mode, *status, hunks].join(&b' '))
}

/// Split `bytes` at its first NUL.
fn split_field(bytes: &[u8]) -> (&[u8], &[u8]) {
    let Some(end) = bytes.iter().position(|byte| *byte == b'\0') else {
        return (bytes, &[]);
    };
    (&bytes[..end], &bytes[end + 1..])
}

fn split_at<'bytes>(mut bytes: &'bytes [u8], separator: &[u8]) -> Vec<&'bytes [u8]> {
    let mut parts = Vec::new();
    while let Some(start) = bytes
        .windows(separator.len())
        .position(|window| window == separator)
    {
        parts.push(&bytes[..start]);
        bytes = &bytes[start + separator.len()..];
    }
    parts.push(bytes);
    parts
}

fn invalid_record(source: GitOutputSource<'_>, record: &[u8]) -> GitError {
    source.invalid_record(String::from_utf8_lossy(record).into_owned())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::GitOutputSource;
    use super::PATH_PATCH_RECORD_MARKER;
    use super::PathPatch;
    use super::PathPatches;

    const COMMIT: &str = "1111111111111111111111111111111111111111";
    const MODES: &str = "100644 100644";
    const OBJECTS: &str =
        "2222222222222222222222222222222222222222 3333333333333333333333333333333333333333";

    fn parse(records: &str) -> Result<PathPatches, Box<dyn Error>> {
        Ok(PathPatches::parse(
            GitOutputSource::Child("git log"),
            records.as_bytes(),
        )?)
    }

    fn record(mark: char, changes: &str) -> String {
        format!("\0{PATH_PATCH_RECORD_MARKER}\0{mark}{COMMIT}\0{changes}")
    }

    /// The last line of the first file has the text of a hunk header.
    #[test]
    fn a_patch_has_no_line_numbers() -> Result<(), Box<dyn Error>> {
        let changes = |first_line: u8| {
            format!(
                "\n:{MODES} {OBJECTS} M\0a.rs\0:{MODES} {OBJECTS} M\0b.bin\0\0diff --git a/a.rs b/a.rs\nindex 2222222..3333333 100644\n--- a/a.rs\n+++ b/a.rs\n@@ -{first_line} +{first_line} @@ fn name()\n-old\n+@@ new\ndiff --git a/b.bin b/b.bin\nindex 2222222..3333333 100644\nBinary files a/b.bin and b/b.bin differ\n"
            )
        };
        let path_patches = parse(&format!(
            "{}{}",
            record('<', &changes(1)),
            record('>', &changes(7))
        ))?;
        for commit_path_patches in [&path_patches.protected, &path_patches.target] {
            let [text, binary] = commit_path_patches.as_slice() else {
                return Err("expected the patches of two files".into());
            };
            assert!(text.changes("a.rs"));
            assert!(matches!(
                &text.patch,
                PathPatch::Identified(patch)
                    if patch == format!(":{MODES} M @@-old\n+@@ new\n").as_bytes()
            ));
            assert!(binary.changes("b.bin"));
            assert!(matches!(
                &binary.patch,
                PathPatch::Identified(patch)
                    if patch == format!(":{MODES} {OBJECTS} M").as_bytes()
            ));
        }
        Ok(())
    }

    /// Git gives two patches when a file becomes a symbolic link.
    #[test]
    fn a_merge_and_an_unclear_patch_are_unidentified() -> Result<(), Box<dyn Error>> {
        let section = "diff --git a/a b/a\n@@ -1 +1 @@\n-old\n+new\n";
        for changes in [
            format!(
                "\0::100644 {MODES} {COMMIT} {OBJECTS} MM\0a\0\0diff --combined a\n@@@ -1,1 -1,1 +1,1 @@@\n++new\n"
            ),
            format!("\n:100644 120000 {OBJECTS} T\0a\0\0{section}{section}"),
        ] {
            let path_patches = parse(&record('>', &changes))?;
            assert!(matches!(
                path_patches.target.as_slice(),
                [commit_path_patch] if matches!(commit_path_patch.patch, PathPatch::Unidentified)
            ));
        }
        Ok(())
    }

    #[test]
    fn a_merge_without_a_changed_path_has_no_patch() -> Result<(), Box<dyn Error>> {
        assert_eq!(parse(&record('>', "\0"))?.target.len(), 0);
        Ok(())
    }

    #[test]
    fn a_malformed_log_is_refused() {
        for records in [
            "text before a record".to_owned(),
            record('=', ""),
            format!("\0{PATH_PATCH_RECORD_MARKER}\0>1111\0"),
        ] {
            assert!(parse(&records).is_err(), "{records:?}");
        }
    }
}
