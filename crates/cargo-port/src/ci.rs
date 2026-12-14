use std::fmt::Display;
use std::fmt::Formatter;

use serde::Deserialize;
use serde::Serialize;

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
    pub(crate) const fn is_success(self) -> bool { matches!(self, Self::Passed) }

    pub(crate) const fn is_failure(self) -> bool { matches!(self, Self::Failed) }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct CiRun {
    pub run_id:          u64,
    pub created_at:      String,
    pub branch:          String,
    pub url:             String,
    pub ci_status:       CiStatus,
    #[serde(with = "cache")]
    pub jobs:            Vec<CiJob>,
    pub wall_clock_secs: Option<u64>,
    #[serde(default)]
    pub commit_title:    Option<String>,
    #[serde(default)]
    pub updated_at:      Option<String>,
    #[serde(default)]
    pub fetched:         FetchStatus,
}

pub(crate) fn run_conclusion(jobs: &[CiJob]) -> CiStatus {
    if jobs.iter().any(|j| j.ci_status.is_failure()) {
        return CiStatus::Failed;
    }
    if jobs.iter().any(|j| j.ci_status == CiStatus::Cancelled) {
        return CiStatus::Cancelled;
    }
    if jobs.iter().any(|j| j.ci_status.is_success()) {
        return CiStatus::Passed;
    }
    CiStatus::Skipped
}

#[derive(Clone, PartialEq, Eq)]
pub enum CiJobTiming {
    Measured(u64),
    Unavailable,
    CachedText(String),
}

impl CiJobTiming {
    pub(crate) const fn seconds(&self) -> Option<u64> {
        match self {
            Self::Measured(seconds) => Some(*seconds),
            Self::Unavailable | Self::CachedText(_) => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CiJob {
    pub name:      String,
    pub ci_status: CiStatus,
    pub timing:    CiJobTiming,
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

mod cache {
    use std::borrow::Cow;

    use serde::Deserialize;
    use serde::Deserializer;
    use serde::Serialize;
    use serde::Serializer;

    use super::CiJob;
    use super::CiJobTiming;
    use super::CiStatus;
    use super::format_secs;
    use crate::constants::CI_DURATION_UNAVAILABLE;

    #[derive(Serialize, Deserialize)]
    struct CachedCiJob<'a> {
        name:          Cow<'a, str>,
        ci_status:     CiStatus,
        duration:      Cow<'a, str>,
        duration_secs: Option<u64>,
    }

    impl<'a> From<&'a CiJob> for CachedCiJob<'a> {
        fn from(job: &'a CiJob) -> Self {
            let duration = match &job.timing {
                CiJobTiming::Measured(seconds) => Cow::Owned(format_secs(*seconds)),
                CiJobTiming::Unavailable => Cow::Borrowed(CI_DURATION_UNAVAILABLE),
                CiJobTiming::CachedText(text) => Cow::Borrowed(text.as_str()),
            };
            Self {
                name: Cow::Borrowed(&job.name),
                ci_status: job.ci_status,
                duration,
                duration_secs: job.timing.seconds(),
            }
        }
    }

    impl From<CachedCiJob<'_>> for CiJob {
        fn from(job: CachedCiJob<'_>) -> Self {
            let timing = match job.duration_secs {
                Some(seconds) => CiJobTiming::Measured(seconds),
                None if job.duration == CI_DURATION_UNAVAILABLE => CiJobTiming::Unavailable,
                None => CiJobTiming::CachedText(job.duration.into_owned()),
            };
            Self {
                name: job.name.into_owned(),
                ci_status: job.ci_status,
                timing,
            }
        }
    }

    pub(super) fn serialize<S: Serializer>(
        jobs: &[CiJob],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(jobs.iter().map(CachedCiJob::from))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<CiJob>, D::Error> {
        Vec::<CachedCiJob<'_>>::deserialize(deserializer)
            .map(|jobs| jobs.into_iter().map(CiJob::from).collect())
    }
}
