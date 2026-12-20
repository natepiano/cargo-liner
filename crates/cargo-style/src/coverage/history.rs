//! Select the first current judgment or the first pending judgment in ledger order.

use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Verdict {
    Clean,
    Exception,
    Fixed,
    Held,
    Removed,
    Waived,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Coverage {
    Open,
    Stale,
    Pending(Verdict),
    Current(Verdict),
}

impl Coverage {
    pub(super) const fn needs_removal(self) -> bool { matches!(self, Self::Open | Self::Stale) }

    pub(super) const fn observe(self, verdict: Verdict, evidence: Evidence) -> Self {
        match evidence {
            Evidence::AtTip => Self::Current(verdict),
            Evidence::OnBranch if self.needs_removal() => Self::Pending(verdict),
            _ if matches!(self, Self::Open) && !matches!(verdict, Verdict::Removed) => Self::Stale,
            _ => self,
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Evidence {
    AtTip,
    OnBranch,
    NoMatch,
    DifferentRule,
}

pub(super) fn survives<E>(
    verdict: Verdict,
    commit: &str,
    removals: &[String],
    mut descends_from: impl FnMut(&str) -> Result<bool, E>,
) -> Result<bool, E> {
    if verdict == Verdict::Removed && removals.iter().any(|removed| removed == commit) {
        return Ok(false);
    }
    for removal in removals {
        if !descends_from(removal)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn same_identity(previous: &str, current: &str) -> bool {
    !previous.is_empty() && previous == current
}
