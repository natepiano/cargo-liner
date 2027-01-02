//! Read the reference words that follow a file rename.

use super::FileMoveParse;
use super::FileRenamePlan;
use super::SourcePresence;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingFollow;
use crate::ledger_read::FindingKind;
use crate::rename_classifiers::RenameIntent;
use crate::rename_classifiers::single_file;

const PATTERNS: [(&str, &super::InstructionPattern); 7] = [
    ("first", &super::FIRST),
    ("companion", &super::COMPANION),
    ("description", &super::DESCRIPTION),
    ("reference", &super::REFERENCE),
    ("end", &super::END),
    ("file_verb", &super::FILE_VERB),
    ("file_side", &super::FILE_SIDE),
];

const PATH: &str = "crates/cargo-port/src/http/client/github_jobs_and_meta/repo_metadata.rs";
const RENAMED: &str =
    "crates/cargo-port/src/http/client/github_jobs_and_meta/repo_metadata_availability.rs";

fn read(update: &str) -> FileMoveParse {
    let edit = FindingEdit {
        kind:   FindingKind::Rename,
        before: "repo_metadata.rs".to_owned(),
        after:  format!("Rename repo_metadata.rs to repo_metadata_availability.rs. {update}"),
    };
    FileRenamePlan::read(PATH, &edit)
}

#[test]
fn reference_updates_name_reexports_and_path_references() {
    for update in [
        "Update the module declaration, imports, re-exports, and any module path references.",
        "Update the module declaration and pub use paths.",
        "Update the parent declaration, re-exports and documentation references.",
        "Update the parent module declaration and re-exports. Update any path references.",
        "Update the module declaration and its imports, re-exports, documentation references, and any matching test paths.",
        "Update the module declaration and re-exports in rate_limit/mod.rs.",
        "Update the parent mod declaration and the decode_viewer_login re-export path.",
        "Update the module declaration and the four search re-export paths in github_pull_requests/mod.rs.",
        "Update the module declaration and both status re-export paths in github_pull_requests/mod.rs.",
        "Update the module declaration, caller imports, and pub use paths.",
    ] {
        assert!(
            matches!(
                read(update),
                FileMoveParse::Parsed(plan) if plan.first.new == RENAMED && plan.companions.is_empty()
            ),
            "not parsed: {update}"
        );
    }
}

#[test]
fn an_update_with_other_words_stays_invalid() {
    assert!(matches!(
        read("Update re-exports in lib.rs and move the tests."),
        FileMoveParse::Invalid
    ));
}

const LOCK: &str = "crates/cargo-berth/src/ledger/lock.rs";
const MUTATION: &str = "crates/cargo-berth/src/ledger/mutation_lock.rs";

fn instruction(before: &str, after: &str) -> FindingEdit {
    FindingEdit {
        kind:   FindingKind::Rename,
        before: before.to_owned(),
        after:  after.to_owned(),
    }
}

#[test]
fn follow_sources_at_the_synced_tip() {
    let moves = "Rename a.rs to b.rs and c.rs to d.rs.";
    let both = &["src/a.rs", "src/c.rs"][..];
    let one = &["src/a.rs"][..];
    let followed = &["parent.rs", "c.rs"][..];
    for (path, from, before, after, files, expected) in [
        ("parent.rs", "./a.rs", "c.rs", "d.rs", followed, true),
        ("./src//a.rs", "", "module", moves, both, true),
        ("parent.rs", "src/../a.rs", "c.rs", "d.rs", followed, false),
        (
            "src/parent.rs",
            "src/a.rs",
            "module",
            moves,
            &["src/parent.rs", "src/c.rs"][..],
            false,
        ),
        ("src/a.rs", "", "module", moves, both, true),
        (
            "src/a.rs",
            "",
            "module",
            "Rename a.rs to b.rs and c.rs to b.rs.",
            one,
            false,
        ),
        ("src/a.rs", "", "c.rs", "d.rs", one, false),
        (
            "src/a.RS",
            "",
            "module",
            "Rename a.RS to b.rs and c.rs to d.rs.",
            &["src/a.RS"][..],
            true,
        ),
    ] {
        let follow = if from.is_empty() {
            FindingFollow::NotFollowed {}
        } else {
            FindingFollow::Followed {
                from_path: from.to_owned(),
                from_line: 1,
                commit:    "tip".to_owned(),
            }
        };
        let edit = instruction(before, after);
        let sources = FileRenamePlan::source_presence(path, &follow, &edit, |p| files.contains(&p));
        assert_eq!(
            matches!(sources, SourcePresence::AllPresent),
            expected,
            "{path}: {after}"
        );
    }
}

#[test]
fn file_plans_consume_all_clauses() -> Result<(), &'static str> {
    let path = "src/foot.rs";
    for suffix in [
        " and foot_tests.rs to summary_foot_tests.rs.",
        ", plus `foot_tests.rs` to `summary_foot_tests.rs`.",
        ". Rename the companion file foot_tests.rs to summary_foot_tests.rs.",
        "; Rename foot_tests.rs to summary_foot_tests.rs. Update the module declaration, imports, path attribute and documentation references.",
    ] {
        let edit = instruction(
            "foot.rs",
            &format!("Rename foot.rs to summary_foot.rs{suffix}"),
        );
        let RenameIntent::FileMoves(plan) = RenameIntent::read(path, &edit) else {
            return Err("missing companion plan");
        };
        let moves = plan
            .moves()
            .map(|m| (m.old.as_str(), m.new.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            moves,
            [
                (path, "src/summary_foot.rs"),
                ("src/foot_tests.rs", "src/summary_foot_tests.rs")
            ],
            "{suffix}"
        );
    }
    for after in [
        "Rename foot.rs to summary_foot.rs. Apply the same prefix to its companion tests.",
        "Rename foot.rs to summary_foot.rs. Update imports and apply the same prefix to its tests.",
        "Rename the directory foot to summary_foot.",
        "Rename crate::foot to crate::summary_foot.",
    ] {
        assert!(
            matches!(
                RenameIntent::read(path, &instruction("foot.rs", after)),
                RenameIntent::Unparsed
            ),
            "{after}"
        );
    }
    let edit = instruction(
        "foot.rs",
        "Rename foot.rs to summary_foot.rs; update ledger/mod.rs and all super::lock paths",
    );
    assert!(
        matches!(RenameIntent::read(path,&edit),RenameIntent::FileMoves(plan) if plan.first.old == path && plan.first.new == "src/summary_foot.rs" && plan.companions.is_empty())
    );
    assert!(matches!(
        RenameIntent::read(path, &instruction("Foot::Old", "Foot::New")),
        RenameIntent::Qualified(_)
    ));
    Ok(())
}

#[test]
fn two_spellings_cannot_move_one_source_twice() {
    let edit = instruction(
        "foot.rs",
        "Rename foot.rs to summary_foot.rs and src/foot.rs to src/other.rs.",
    );
    let intent = RenameIntent::read("src/foot.rs", &edit);
    assert!(
        matches!(intent, RenameIntent::Unparsed)
            || matches!(intent,RenameIntent::FileMoves(plan) if plan.has_reused_paths())
    );
}

fn single_move(path: &str, edit: &FindingEdit) -> Option<String> {
    match FileRenamePlan::read(path, edit) {
        FileMoveParse::Parsed(plan) if plan.first.old == path && plan.companions.is_empty() => {
            Some(plan.first.new)
        },
        _ => None,
    }
}

#[test]
fn file_moves_resolve_the_source_folder() {
    for (after, expected) in [
        (
            "Rename ledger/lock.rs to ledger/mutation_lock.rs; update ledger/mod.rs and all super::lock paths",
            MUTATION,
        ),
        (
            "Rename ledger/lock.rs to ledger/mutation_lock.rs (the type it holds).",
            MUTATION,
        ),
        (
            "Rename src/ledger/lock.rs to src/ledger/guard.rs.",
            "crates/cargo-berth/src/ledger/guard.rs",
        ),
        (
            "Rename lock.rs to guard.rs",
            "crates/cargo-berth/src/ledger/guard.rs",
        ),
        (
            "Rename ledger/lock.rs to ledger/mutation_lock.rs, update the mod and pub use",
            MUTATION,
        ),
    ] {
        let moved = single_file::file_rename(&FindingKind::Rename, LOCK, after);
        assert!(
            matches!(moved, Ok(file) if file.old == LOCK && file.new == expected),
            "{after}"
        );
        assert_eq!(
            single_move(LOCK, &instruction("lock.rs", after)).as_deref(),
            Some(expected),
            "{after}"
        );
    }
}

#[test]
fn invalid_paths_and_extra_moves_refuse_a_single_move() {
    for (kind, after, path) in [
        (
            "rename",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs",
            "src/other/lock.rs",
        ),
        (
            "rename",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs",
            "src/my_ledger/lock.rs",
        ),
        (
            "type",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs",
            LOCK,
        ),
        (
            "rename",
            "Move ledger/lock.rs to ledger/mutation_lock.rs",
            LOCK,
        ),
        ("rename", "Rename ledger/lock.rs to store/lock.rs", LOCK),
        ("rename", "Rename ledger/lock.rs to ledger/lock.rs", LOCK),
        ("rename", "Rename ledger/lock.rs to ledger/mod.rs", LOCK),
        (
            "rename",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs.bak",
            LOCK,
        ),
        ("rename", "Rename ledger/lock.rs to ledger/1lock.rs", LOCK),
        ("rename", "Rename lock.rs to ../lock_guard.rs", LOCK),
        ("rename", "MutationLock::lock", LOCK),
        (
            "rename",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs and move LockError into ledger/error.rs",
            LOCK,
        ),
        (
            "rename",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs, ledger/guard.rs to ledger/mutation_guard.rs",
            LOCK,
        ),
        ("rename", "Rename ledger/lock.rs to ledger/type.rs", LOCK),
        (
            "rename",
            "Rename ledger/type.rs to ledger/kind.rs",
            "crates/cargo-berth/src/ledger/type.rs",
        ),
        (
            "rename",
            "Rename ledger/lock.rs to ledger/mutation_lock.rs; then ledger/mod.rs to ledger.rs",
            LOCK,
        ),
    ] {
        let mut edit = instruction("lock.rs", after);
        if kind == "type" {
            edit.kind = FindingKind::Type;
        }
        assert!(
            single_file::file_rename(&edit.kind, path, after).is_err(),
            "{path} {after}"
        );
        assert_eq!(single_move(path, &edit), None, "{path} {after}");
    }
}

#[test]
fn additional_changes_prevent_a_single_file_move() {
    for clause in [
        "move scroll_indicator to its title.rs sole caller.",
        "apply this to the residue after generic progress moves to tui_pane.",
        "line_offsets and offset move to imports/scan.rs.",
        "keep no facade, and move LockError into ledger/error.rs.",
        "no facade stays but split the guard into its own file.",
        "Merge LockError into ledger/error.rs.",
        "without delay move LockError into ledger/error.rs.",
        "move no fewer than two definitions into ledger/error.rs.",
        "rename ledger/error.rs TO ledger/failure.rs.",
        "with no further delay move LockError into ledger/error.rs.",
        "not only move LockError into ledger/error.rs.",
        "move nothing but LockError into ledger/error.rs.",
        "No doubt move LockError into ledger/error.rs.",
        "Do not introduce a facade or move any sibling definition.",
        "move nothing apart from LockError into ledger/error.rs.",
        "No longer needed compatibility helpers move into ledger/legacy.rs.",
        "no doubt LockError moves into ledger/error.rs.",
        "No fewer than two helpers move into ledger/legacy.rs.",
        "move no helpers, apart from LockError, into ledger/error.rs.",
        "no helpers move, apart from LockError.",
        "move no other helpers than LockError into ledger/error.rs.",
        "move no-op helpers into ledger/legacy.rs.",
        "it moves no item into an existing skipped file.",
        "move no other helpers into ledger/error.rs except LockError.",
    ] {
        let edit = instruction(
            "lock.rs",
            &format!("Rename ledger/lock.rs to ledger/mutation_lock.rs; {clause}"),
        );
        assert!(
            single_file::file_rename(&edit.kind, LOCK, &edit.after).is_err(),
            "{clause}"
        );
        assert_eq!(single_move(LOCK, &edit), None, "{clause}");
    }
}

#[test]
fn the_classifier_refuses_negated_clauses_after_a_file_move() {
    for clause in [
        "keep the dispatch and inline tests together; no existing definition moves from those callers.",
        "update the imports; no types or behavior move into skipped files.",
        "No existing definition moves into or out of a skipped file; callers update their paths.",
        "the dispatch doesn't move.",
        "this file cannot move.",
        "keep the API, and no facade or additional split is introduced.",
        "keep load_report and the finding-merging helpers together.",
        "the dispatch does not move.",
        "keep the tests here without moving them.",
        "create no extra facade and move no skipped definitions.",
    ] {
        let edit = instruction(
            "lock.rs",
            &format!("Rename ledger/lock.rs to ledger/mutation_lock.rs; {clause}"),
        );
        let moved = single_file::file_rename(&edit.kind, LOCK, &edit.after);
        assert!(
            matches!(moved,Ok(file) if file.old==LOCK && file.new==MUTATION),
            "{clause}"
        );
        assert!(
            matches!(FileRenamePlan::read(LOCK, &edit), FileMoveParse::Invalid),
            "{clause}"
        );
    }
}

#[test]
fn instruction_patterns_compile() {
    for (name, pattern) in PATTERNS {
        assert!(pattern.regex().is_ok(), "{name}");
    }
}
