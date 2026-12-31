use serde::Serialize;

/// A commit date keeps an empty history distinct from a failed read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum CommitDate {
    At(String),
    #[default]
    NoCommits,
    Unreadable,
}
