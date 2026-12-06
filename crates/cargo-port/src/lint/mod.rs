//! Reads per-project lint state from cache-rooted JSON artifacts.

mod constants;

mod artifacts;
mod cache_size_index;
mod cached_status;
mod history;
mod paths;
mod pause;
mod reclaim;
mod run;
mod runs;
mod runtime;
mod status;
mod trigger;

use std::path::Path;

pub use cached_status::CachedLintStatus;
pub use cached_status::StartupLintDecision;
pub use cached_status::StartupSourceFreshness;
pub(crate) use cached_status::read_status_from_disk;
pub use history::CacheUsage;
pub use history::read_history;
pub use history::retained_cache_usage;
#[cfg(test)]
pub use paths::latest_path_under;
#[cfg(test)]
pub(crate) use paths::lint_runs_root_for;
pub use paths::project_dir;
pub(crate) use pause::PersistedLintPause;
pub(crate) use pause::persisted_pause;
pub(crate) use pause::persisted_project_pause_under;
pub(crate) use pause::record_paused;
pub(crate) use pause::record_project_paused;
pub(crate) use pause::record_project_resumed;
pub(crate) use pause::record_resumed;
#[cfg(test)]
pub use run::LintCommand;
pub use run::LintCommandDuration;
pub use run::LintCommandExitCode;
#[cfg(test)]
pub use run::LintCommandStatus;
pub use run::LintRun;
pub use run::LintRunDuration;
pub use run::LintRunFinishTime;
pub use run::LintRunOrigin;
pub use run::LintRunStatus;
pub use runs::ArchiveSizeLookup;
pub use runs::CachedLintAvailability;
pub use runs::LintRuns;
pub use runtime::RegisterProjectRequest;
pub use runtime::RuntimeHandle;
pub use runtime::StartupLintRequestTime;
pub use runtime::project_is_eligible;
pub use runtime::spawn;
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
