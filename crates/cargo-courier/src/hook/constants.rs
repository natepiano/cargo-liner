//! Prefixes that identify prompts from other programs.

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
