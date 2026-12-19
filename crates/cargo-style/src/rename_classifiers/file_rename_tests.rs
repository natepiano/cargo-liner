//! Read the reference words that follow a file rename.

use super::FileMoveParse;
use super::FileRenamePlan;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingKind;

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
