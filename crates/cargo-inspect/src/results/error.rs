use std::io::Error;
#[derive(Debug, thiserror::Error)]
pub(super) enum ReadError {
    #[error(transparent)]
    Io(#[from] Error),
    #[error("git: {0}")]
    Git(String),
}
