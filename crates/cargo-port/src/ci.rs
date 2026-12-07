use std::fmt::Display;
use std::fmt::Formatter;

use serde::Deserialize;
use serde::Serialize;

use super::constants::CI_CANCELLED;
use super::constants::CI_FAILED;
use super::constants::CI_PASSED;
use super::constants::CI_SKIPPED;
use super::constants::SECONDS_PER_HOUR;
use super::constants::SECONDS_PER_MINUTE;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OwnerRepo {
    owner: String,
    repo:  String,
}

impl OwnerRepo {
    pub(crate) fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            repo:  repo.into(),
        }
    }

    pub(crate) fn owner(&self) -> &str { &self.owner }

    pub(crate) fn repo(&self) -> &str { &self.repo }
}

impl Display for OwnerRepo {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.repo)
    }
}

/// Whether a CI run has been fully fetched from the API.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FetchStatus {
    #[default]
    Fetched,
    Pending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CiStatus {
    Passed,
    Failed,
    Cancelled,
    Skipped,
}

impl CiStatus {
    pub(crate) const fn icon(self) -> &'static str {
        match self {
            Self::Passed => CI_PASSED,
            Self::Failed => CI_FAILED,
            Self::Cancelled => CI_CANCELLED,
            Self::Skipped => CI_SKIPPED,
        }
    }

    pub(crate) const fn is_success(self) -> bool { matches!(self, Self::Passed) }

    pub(crate) const fn is_failure(self) -> bool { matches!(self, Self::Failed) }
}

impl Display for CiStatus {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result { f.write_str(self.icon()) }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct CiRun {
    pub run_id:          u64,
    pub created_at:      String,
    pub branch:          String,
    pub url:             String,
    pub ci_status:       CiStatus,
    pub jobs:            Vec<CiJob>,
    pub wall_clock_secs: Option<u64>,
    #[serde(default)]
    pub commit_title:    Option<String>,
    #[serde(default)]
    pub updated_at:      Option<String>,
    #[serde(default)]
    pub fetched:         FetchStatus,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct CiJob {
    pub name:          String,
    pub ci_status:     CiStatus,
    pub duration:      String,
    pub duration_secs: Option<u64>,
}

/// Extract `owner/repo` from a GitHub URL like `https://github.com/owner/repo`.
pub(crate) fn parse_owner_repo(url: &str) -> Option<OwnerRepo> {
    let stripped = url.strip_prefix("https://github.com/")?;
    let mut parts = stripped.split('/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(OwnerRepo::new(owner, repo))
}

pub(crate) fn format_secs(secs: u64) -> String {
    if secs >= SECONDS_PER_HOUR {
        let h = secs / SECONDS_PER_HOUR;
        let m = (secs % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE;
        format!("{h}h {m:>2}m")
    } else if secs >= SECONDS_PER_MINUTE {
        format!(
            "{:>2}m {:>2}s",
            secs / SECONDS_PER_MINUTE,
            secs % SECONDS_PER_MINUTE
        )
    } else {
        format!("{secs:>2}s")
    }
}
