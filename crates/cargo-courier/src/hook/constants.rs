//! Prefixes for prompts from Claude Code.

/// Claude Code writes these prefixes. In the tools repository, `catch_up.py` reads a longer list
/// from `scripts/production/nate_turns.py`. Change shared prefixes in both lists.
pub(super) const GENERATED_PREFIXES: &[&str] = &[
    "<cross-session-message",
    "<task-notification",
    "<system-reminder",
    "<agent-message",
    "<teammate-message",
    "Another Claude session sent a message",
    "[Cross-session ",
    "[SYSTEM NOTIFICATION",
];
