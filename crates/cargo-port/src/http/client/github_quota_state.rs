use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use crate::config::GitHubRateLimitMode;
use crate::http::constants::GITHUB_CORE_RATE_LIMIT_CAP;
use crate::http::constants::SYNTHETIC_RATE_LIMIT_SECS;
use crate::http::rate_limit::GitHubRateLimit;
use crate::http::rate_limit::RateLimitBucket;
use crate::http::rate_limit::RateLimitQuota;

/// The quota mode for GitHub REST and GraphQL requests.
#[derive(Clone, Copy, Default)]
pub(super) enum GithubQuotaMode {
    #[default]
    Real,
    Synthetic {
        reset_at: u64,
    },
}

#[derive(Default)]
pub(super) struct GithubQuotaState {
    observed: Mutex<GitHubRateLimit>,
    mode:     Mutex<GithubQuotaMode>,
}

impl GithubQuotaState {
    /// Set `GithubQuotaMode::Synthetic` to exercise the rate-limit UI and toast.
    /// `GithubQuotaMode::Synthetic::reset_at` starts a new countdown at `00:59:59`.
    pub(super) fn set_force_rate_limit(&self, policy: GitHubRateLimitMode) {
        let mode = match policy {
            GitHubRateLimitMode::Forced => {
                let reset_at = now_epoch_secs().saturating_add(SYNTHETIC_RATE_LIMIT_SECS);
                GithubQuotaMode::Synthetic { reset_at }
            },
            GitHubRateLimitMode::Normal => GithubQuotaMode::Real,
        };
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner) = mode;
    }

    pub(super) fn mode(&self) -> GithubQuotaMode {
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `GithubQuotaMode::Synthetic` reports zero core requests with a fixed reset time.
    /// `GitHubRateLimit::graphql` shows live values from `/rate_limit` in both modes.
    pub(super) fn rate_limit(&self) -> GitHubRateLimit {
        let real = self.observed.lock().map_or_default(|state| *state);
        match self.mode() {
            GithubQuotaMode::Real => real,
            GithubQuotaMode::Synthetic { reset_at } => {
                let mut quota_snapshot = real;
                quota_snapshot.update_bucket(RateLimitBucket::Core, synthetic_core_quota(reset_at));
                quota_snapshot
            },
        }
    }

    pub(super) fn update_bucket(&self, bucket: RateLimitBucket, quota: RateLimitQuota) {
        let Ok(mut state) = self.observed.lock() else {
            return;
        };
        state.update_bucket(bucket, quota);
    }

    pub(super) fn merge_observed(&self, github_rate_limit: GitHubRateLimit) {
        if let Ok(mut state) = self.observed.lock() {
            state.merge_observed(github_rate_limit);
        }
    }
}

const fn synthetic_core_quota(reset_at: u64) -> RateLimitQuota {
    RateLimitQuota {
        limit:     GITHUB_CORE_RATE_LIMIT_CAP,
        used:      GITHUB_CORE_RATE_LIMIT_CAP,
        remaining: 0,
        reset_at:  Some(reset_at),
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn force_rate_limit_synthesizes_zero_core_with_future_reset() {
        let quota_state = GithubQuotaState::default();
        let real_graphql = RateLimitQuota {
            limit:     5000,
            used:      12,
            remaining: 4988,
            reset_at:  Some(1_800_000_000),
        };
        quota_state.update_bucket(RateLimitBucket::GraphQl, real_graphql);

        let before = now_epoch_secs();
        quota_state.set_force_rate_limit(GitHubRateLimitMode::Forced);
        let after = now_epoch_secs();

        let github_rate_limit = quota_state.rate_limit();
        let core = github_rate_limit.core.expect("synthetic core bucket");
        assert_eq!(core.limit, 5000);
        assert_eq!(core.remaining, 0);
        assert_eq!(core.used, 5000);
        let reset_at = core.reset_at.expect("synthetic reset_at");
        assert!(reset_at >= before + SYNTHETIC_RATE_LIMIT_SECS);
        assert!(reset_at <= after + SYNTHETIC_RATE_LIMIT_SECS);
        assert!(matches!(
            quota_state.mode(),
            GithubQuotaMode::Synthetic { reset_at: mode_reset } if mode_reset == reset_at
        ));

        // `github_rate_limit.graphql` retains `real_graphql` so quota
        // refresh remains observable while forced rate limiting is on.
        assert_eq!(github_rate_limit.graphql, Some(real_graphql));

        quota_state.set_force_rate_limit(GitHubRateLimitMode::Normal);
        let github_rate_limit = quota_state.rate_limit();
        // `update_bucket` stored only the GraphQL bucket.
        // `GitHubRateLimitMode::Normal` exposes the empty core bucket again.
        assert!(github_rate_limit.core.is_none());
        assert_eq!(github_rate_limit.graphql, Some(real_graphql));
    }

    #[test]
    fn quota_mode_rebases_on_each_off_on_cycle_and_is_shared_by_clones() {
        let quota_state = Arc::new(GithubQuotaState::default());
        let clone = Arc::clone(&quota_state);

        for elapsed_reset in [1_700_000_000, 1_700_000_001] {
            // Put `elapsed_reset` in `quota_state.mode` to test an elapsed countdown.
            *quota_state
                .mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = GithubQuotaMode::Synthetic {
                reset_at: elapsed_reset,
            };
            assert!(matches!(clone.mode(), GithubQuotaMode::Synthetic { .. }));

            // `refreshed_core` must survive the `GithubQuotaMode::Synthetic` overlay.
            let refreshed_core = RateLimitQuota {
                limit:     5000,
                used:      23,
                remaining: 4977,
                reset_at:  Some(elapsed_reset + 7200),
            };
            clone.update_bucket(RateLimitBucket::Core, refreshed_core);
            assert_eq!(
                clone.rate_limit().core.and_then(|quota| quota.reset_at),
                Some(elapsed_reset)
            );

            clone.set_force_rate_limit(GitHubRateLimitMode::Normal);
            assert!(matches!(quota_state.mode(), GithubQuotaMode::Real));
            assert!(matches!(clone.mode(), GithubQuotaMode::Real));
            assert_eq!(quota_state.rate_limit().core, Some(refreshed_core));

            let before = now_epoch_secs();
            quota_state.set_force_rate_limit(GitHubRateLimitMode::Forced);
            let after = now_epoch_secs();
            assert!(matches!(
                clone.mode(),
                GithubQuotaMode::Synthetic { reset_at }
                    if reset_at >= before + SYNTHETIC_RATE_LIMIT_SECS
                        && reset_at <= after + SYNTHETIC_RATE_LIMIT_SECS
                        && reset_at > elapsed_reset
            ));
            assert_eq!(quota_state.rate_limit(), clone.rate_limit());
        }
    }

    #[test]
    fn synthetic_core_quota_preserves_every_mode_reset_including_epoch_zero() {
        let quota_state = GithubQuotaState::default();

        for reset_at in [0, 1_700_000_000, u64::MAX] {
            *quota_state
                .mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = GithubQuotaMode::Synthetic { reset_at };

            // `displayed_core` keeps expired reset times.
            // `GithubQuotaMode::Synthetic::reset_at` can hold epoch zero as a valid time.
            let displayed_core = quota_state.rate_limit().core;
            assert!(displayed_core.is_some());
            assert_eq!(
                displayed_core.and_then(|quota| quota.reset_at),
                Some(reset_at)
            );
            assert_eq!(quota_state.rate_limit().core, displayed_core);
        }
    }

    #[test]
    fn rate_limit_reflects_bucket_updates() {
        let quota_state = GithubQuotaState::default();

        assert_eq!(quota_state.rate_limit(), GitHubRateLimit::default());

        let core_quota = RateLimitQuota {
            limit:     5000,
            used:      42,
            remaining: 4958,
            reset_at:  Some(1_717_000_000),
        };
        quota_state.update_bucket(RateLimitBucket::Core, core_quota);
        let github_rate_limit = quota_state.rate_limit();
        assert_eq!(github_rate_limit.core, Some(core_quota));
        assert!(github_rate_limit.graphql.is_none());

        let gql_quota = RateLimitQuota {
            limit:     5000,
            used:      1,
            remaining: 4999,
            reset_at:  None,
        };
        quota_state.update_bucket(RateLimitBucket::GraphQl, gql_quota);
        let github_rate_limit = quota_state.rate_limit();
        assert_eq!(github_rate_limit.core, Some(core_quota));
        assert_eq!(github_rate_limit.graphql, Some(gql_quota));
    }
}
