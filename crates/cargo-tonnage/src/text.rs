//! Formats messages for line-based output.

/// Replace carriage returns and line feeds with spaces.
pub(crate) fn one_line(text: &impl std::fmt::Display) -> String {
    text.to_string().replace(['\r', '\n'], " ")
}
