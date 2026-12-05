//! Patterns that select files for footprint reads.

// module syntax
pub(super) const MODULE_SYNTAX_BYTES: usize = 32 * 1024 * 1024;

// unread path
pub(super) const UNREAD_PATH_STRING: &str = concat!(
    r#"(?s)(?:\A|[^{word}])path(?:[{space}]|/\*.*?\*/|//[^\n]*)*="#,
    r##"(?:[{space}]|/\*.*?\*/|//[^\n]*)*(?:r#*"|"[^"\\]*\\)"##
);
