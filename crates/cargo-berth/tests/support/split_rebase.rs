//! Real interactive split rebase steps shared by lifecycle and gate regressions.

use std::path::Path;

use super::BERTH_EXECUTABLE;
use super::GIT;
use super::git_command;
use crate::fixtures::DirectorySnapshot;
use crate::git::CommandDeadlineExt as _;

/// Stop at the first commit and uncommit it while preserving update-ref todo entries.
pub(super) fn stop_for_split(holder: &Path, editor: &Path, trunk: &str) {
    write_first_rebase_action(editor, "edit");
    stop_with_editor(holder, editor, trunk, &["--update-refs", trunk]);
}

/// Stop a forced interactive rebase using the caller's editor and revision arguments.
pub(super) fn stop_with_editor(holder: &Path, editor: &Path, upstream: &str, revisions: &[&str]) {
    // A replay in the same second gives the original commit ID. Use a later time, so that the ID
    // always changes, as in a real rebase.
    let times = GIT.stdout(
        holder,
        [
            "log",
            "--reverse",
            "--format=%ct",
            &format!("{upstream}..HEAD"),
        ],
    );
    let first = times.lines().next().expect("the split needs a commit");
    let replay = first.parse::<u64>().expect("read the commit time") + 1;
    let stopped = git_command(BERTH_EXECUTABLE)
        .args(["rebase", "--force-rebase", "-i"])
        .env("GIT_COMMITTER_DATE", format!("@{replay} +0000"))
        .args(revisions)
        .env("GIT_SEQUENCE_EDITOR", editor)
        .current_dir(holder)
        .bounded_output()
        .expect("interactive rebase should stop for splitting");
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    let administrative_directory = GIT.stdout(holder, ["rev-parse", "--absolute-git-dir"]);
    assert!(
        Path::new(&administrative_directory)
            .join("rebase-merge/stopped-sha")
            .is_file()
    );
    GIT.run(holder, ["reset", "HEAD^"]);
}

/// Finish the split through Git's real branch reference transactions.
pub(super) fn continue_rebase(holder: &Path) {
    let continued = git_command(BERTH_EXECUTABLE)
        .args(["rebase", "--continue"])
        .env("GIT_EDITOR", "true")
        .current_dir(holder)
        .bounded_output()
        .expect("split rebase should continue");
    assert!(
        continued.status.success(),
        "{}",
        String::from_utf8_lossy(&continued.stderr)
    );
}

/// Edit the first picked commit while preserving update-ref commands in the todo.
pub(super) fn write_first_rebase_action(editor: &Path, action: &str) {
    let script = r#"#!/bin/sh
# Read the todo completely before opening it for writing. Shell builtins keep
# the real rebase editor without starting sed and mv for every split.
todo=''
first=1
newline='
'
while :; do
    terminator=$newline
    if ! IFS= read -r line; then
        [ -n "$line" ] || break
        terminator=''
    fi
    if [ "$first" -eq 1 ]; then
        case $line in
            'pick '*) line='__ACTION__ '"${line#pick }" ;;
        esac
        first=0
    fi
    todo=$todo$line$terminator
    [ -n "$terminator" ] || break
done < "$1"
printf '%s' "$todo" > "$1"
"#;
    DirectorySnapshot::write_shared_shell_script(editor, &script.replace("__ACTION__", action));
}
