//! Prefixes for prompts from Claude Code.

/// Claude Code writes these prefixes. The tools repository has a longer list for `catch_up.py`.
/// Change shared prefixes in both lists.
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
