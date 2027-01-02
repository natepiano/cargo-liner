#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PullRequestGoneReason {
    Merged { base: String },
    Closed,
    Missing,
    Unknown,
}

impl PullRequestGoneReason {
    pub(crate) fn from_github_status(merged: bool, closed: bool, base: String) -> Self {
        if merged {
            Self::Merged { base }
        } else if closed {
            Self::Closed
        } else {
            Self::Unknown
        }
    }
}
