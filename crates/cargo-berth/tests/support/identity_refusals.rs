//! Expected text for first-touch ambiguity.

use std::path::Path;

pub(super) fn ambiguous_first_touch_message(root: &Path, candidates: &str) -> String {
    let root = root.canonicalize().expect("canonical worktree folder");
    let folder = root.to_str().expect("text worktree folder");
    let folder = if folder
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || "-_/.:=@%+".contains(character))
    {
        folder.to_owned()
    } else {
        format!("'{}'", folder.replace('\'', "'\\''"))
    };
    format!(
        "No session names one phase's reservation among {candidates}. Start work with `~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit run directory> --phase <work id> --repo {folder}`. To select a candidate for this edit, run `cargo-berth check --reservation <reservation-id> --path <path>`. No reservation was appended or widened, and no session was mapped to one."
    )
}
