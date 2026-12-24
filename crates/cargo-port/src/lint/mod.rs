//! Reads per-project lint state from cache-rooted JSON artifacts.

mod constants;

mod archive_sizes;
mod cache_hydration;
mod cache_size_index;
mod cached_status;
mod command;
mod history;
mod history_file;
mod latest_lint_record;
mod latest_status;
mod paths;
mod persisted_pause;
mod reclaim;
mod run;
mod run_lock;
mod runs;
mod runtime;
mod startup_lint;
mod status;
#[cfg(test)]
mod support;
mod trigger;

use std::path::Path;

pub use archive_sizes::ArchiveSizeLookup;
pub(crate) use cache_hydration::read_status_from_disk;
pub use cached_status::CachedLintStatus;
#[cfg(test)]
pub use command::LintCommand;
pub use command::LintCommandDuration;
pub use command::LintCommandExitCode;
#[cfg(test)]
pub use command::LintCommandStatus;
pub(crate) use history::CacheRetentionLimit;
pub use history::CacheUsage;
pub use history::read_history;
pub use history::retained_cache_usage;
#[cfg(test)]
pub use paths::latest_path_under;
#[cfg(test)]
pub(crate) use paths::lint_runs_root_for;
pub use paths::project_dir;
pub(crate) use persisted_pause::PersistedLintPause;
pub(crate) use persisted_pause::persisted_pause;
pub(crate) use persisted_pause::persisted_project_pause_under;
pub(crate) use persisted_pause::record_paused;
pub(crate) use persisted_pause::record_project_paused;
pub(crate) use persisted_pause::record_project_resumed;
pub(crate) use persisted_pause::record_resumed;
pub use run::LintRun;
pub use run::LintRunDuration;
pub use run::LintRunFinishTime;
pub use run::LintRunStatus;
pub use runs::CachedLintAvailability;
pub use runs::LintRuns;
pub(crate) use runtime::LintPause;
pub use runtime::LintRunOrigin;
pub(crate) use runtime::ProjectPause;
pub use runtime::RegisterProjectRequest;
pub use runtime::RuntimeHandle;
pub use runtime::SpawnResult;
pub use runtime::StartupLintRequestTime;
pub use runtime::project_is_eligible;
pub use runtime::spawn;
pub use startup_lint::StartupLintDecision;
pub use startup_lint::StartupSourceFreshness;
pub use status::LintRunPhase;
pub use status::LintStatus;
pub use status::LintStatusKind;
pub(crate) use trigger::CargoMetadataRefreshDecision;
pub(crate) use trigger::CargoMetadataTriggerKind;
pub(crate) use trigger::LintEventKind;
pub(crate) use trigger::LintTriggerDecision;
pub(crate) use trigger::classify_cargo_metadata_basename;
pub(crate) use trigger::classify_cargo_metadata_event_path;
pub(crate) use trigger::classify_event_path;

pub(crate) fn reclaim_project_cache(project_root: &Path) {
    reclaim::reclaim_project_cache(project_root);
}
