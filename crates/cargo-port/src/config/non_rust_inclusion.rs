use serde::Deserialize;
use serde::Serialize;

/// Controls whether scans include Git repositories without `Cargo.toml`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "bool", into = "bool")]
pub enum NonRustInclusion {
    Include,
    #[default]
    Exclude,
}

impl From<bool> for NonRustInclusion {
    fn from(b: bool) -> Self { if b { Self::Include } else { Self::Exclude } }
}

impl From<NonRustInclusion> for bool {
    fn from(non_rust_inclusion: NonRustInclusion) -> Self {
        matches!(non_rust_inclusion, NonRustInclusion::Include)
    }
}
