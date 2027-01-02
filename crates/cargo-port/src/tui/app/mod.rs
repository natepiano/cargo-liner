//! # Recurring patterns
//!
//! `App` and the subsystems it owns follow a few patterns that recur
//! across the codebase. New code that fits one of these patterns MUST
//! follow the named pattern, not invent a variant.
//! This index helps maintainers find each pattern in the code.
//!
//! ## Mutation guard (RAII)
//! Gate mutating methods through a temporary handle whose `Drop` runs
//! the recompute that derived caches need. The only way to call the
//! mutating methods is via the handle; the only way to drop the handle
//! is to let the recompute fire. Type-enforced; no convention to
//! remember.
//!
//! - **Fan-out flavor** — see [`TreeMutation`] (this module). The guard borrows `&mut ProjectList +
//!   &mut Panes` directly so its `Drop` can fan out across both subsystems with the dependency
//!   declared at the type level. On drop it clears [`super::panes::Panes::clear_for_tree_change`]
//!   and rebuilds [`crate::tui::project_list_state::ProjectList::recompute_visibility`].
//!   `App::mutate_tree` constructs the guard via destructuring so the two subsystem borrows are
//!   disjoint.
//!
//! ## Cross-subsystem orchestrator on App
//! Operations that touch multiple subsystems and have no single
//! subsystem where they naturally live stay as named methods on `App`.
//! Their doc comments name every subsystem they touch and instruct
//! future maintainers that new side-effects of the same event MUST be
//! added here, not scattered.
//!
//! - See [`App::apply_lint_config_change`]. Touches Inflight (respawn lint runtime, clear in-flight
//!   paths, sync toast), Scan (clear lint state, refresh from disk, bump `data_generation`), and
//!   `ProjectList` (recompute fit widths). New side-effects of a lint-config change MUST be added
//!   there.
//!
//! ## Generic primitive plus bespoke state
//! When two subsystems need the same lifecycle but carry different
//! bespoke state, write the lifecycle as a generic struct and have
//! each subsystem compose it.
//!
//! - See [`tui_pane::WatchedFile<T>`], composed by [`super::state::Config`] and
//!   [`super::state::Keymap`] (with the diagnostics-toast id). The primitive captures the
//!   load-on-disk-change contract once; the two subsystems add their bespoke state on top.

mod async_tasks;
mod ci;
mod confirm_action;
mod constants;
mod construct;
mod discovery;
mod discovery_shimmer;
mod dismiss;
mod finder_state;
mod hovered_pane_row;
mod lint_registration;
mod manifest_metadata;
mod pending_clean;
mod phase_state;
mod poll_background_stats;
mod render_registry;
mod scan_state;
mod selection_paths;
mod startup;
mod target_index;
mod toast_action;
mod tree_mutation;

#[cfg(test)]
mod loading_layout_tests;
#[cfg(test)]
mod metadata_retention_tests;
#[cfg(test)]
mod quota_transition_tests;

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use anyhow::Error;
pub(super) use async_tasks::GithubQuotaRefresh;
pub(super) use async_tasks::QuotaFetchAdmission;
pub(super) use async_tasks::QuotaFetchCompletion;
pub(super) use async_tasks::QuotaFetchPermit;
pub(super) use async_tasks::QuotaFetchReason;
#[cfg(test)]
pub(super) use async_tasks::QuotaScreenUpdate;
use async_tasks::Startup;
pub(super) use ci::CiRunDisplayMode;
pub(crate) use confirm_action::ConfirmAction;
pub(crate) use confirm_action::ConfirmationAcceptance;
pub(crate) use confirm_action::ConfirmationModalState;
pub(crate) use confirm_action::ConfirmationReadiness;
pub(super) use discovery::DiscoveryRowKind;
pub(super) use discovery::DiscoveryShimmer;
pub(super) use discovery_shimmer::discovery_name_segments_for_path_with_refs;
pub(super) use dismiss::FocusedDismissal;
pub(super) use finder_state::FinderState;
pub(super) use hovered_pane_row::HoveredPaneRow;
pub(super) use manifest_metadata::ManifestMetadataStates;
pub(super) use manifest_metadata::ProjectMetadataState;
pub(crate) use pending_clean::PendingClean;
pub(super) use phase_state::CountedPhase;
pub(super) use phase_state::KeyedPhase;
pub(super) use phase_state::LanguagePhase;
pub(super) use poll_background_stats::PollBackgroundStats;
use ratatui::layout::Position;
use ratatui::layout::Rect;
use ratatui::style::Color;
pub(super) use render_registry::OverlayRenderInputs;
#[cfg(test)]
pub(super) use scan_state::RetrySpawnMode;
pub(super) use scan_state::ScanState;
pub(super) use selection_paths::SelectionPaths;
pub(super) use selection_paths::SelectionSync;
pub(crate) use target_index::CleanSelection;
pub(crate) use target_index::TargetDirIndex;
pub(super) use toast_action::CargoPortToastAction;
pub(super) use tree_mutation::TreeMutation;
use tui_pane::AppContext;
use tui_pane::ClipboardBackend;
use tui_pane::ColorMode;
use tui_pane::CopyOutcome;
use tui_pane::CopySelectionResult;
use tui_pane::ExpansionChange;
use tui_pane::FocusedPane;
use tui_pane::Framework;
use tui_pane::FrameworkFocusId;
use tui_pane::FrameworkOverlayId;
use tui_pane::GlobalAction;
use tui_pane::Keymap as FrameworkKeymap;
use tui_pane::NavigationChord;
use tui_pane::PERF_LOG_TARGET;
use tui_pane::PaneFocusState;
use tui_pane::SystemClipboard;
use tui_pane::ThemeRuntime;
use tui_pane::ToastId;
use tui_pane::ToastStyle::Success;
use tui_pane::ToastStyle::Warning;
use tui_pane::ToastTaskId;
use tui_pane::ToastVisualDeadline;
use tui_pane::TrackedItem;

use self::async_tasks::CratesIoFetchPlan;
use self::async_tasks::PriorityCratesIoQuery;
use self::async_tasks::PriorityFetchSelection;
use self::async_tasks::StartupFetchDetail;
use self::async_tasks::StartupPlan;
use self::async_tasks::StartupReadiness;
use self::async_tasks::StartupToast;
use self::async_tasks::StartupToastLayout;
use self::async_tasks::startup_panel_body;
use self::constants::ANIMATION_TICK;
use self::constants::CRATES_IO_NEW_RELEASE_TITLE;
use self::constants::LINT_CANCELLED_TOAST_TITLE;
use self::constants::LINT_PAUSED_TOAST_BODY;
use self::constants::LINT_PAUSED_TOAST_TITLE;
use self::constants::LINT_PROJECT_PAUSED_TOAST_TITLE;
use self::constants::LINT_PROJECT_RESUMED_TOAST_TITLE;
use self::constants::LINT_RESUMED_TOAST_BODY;
use self::constants::LINT_RESUMED_TOAST_TITLE;
use self::constants::PROJECT_STORAGE_REFRESH_SECS;
use self::phase_state::FailureReason;
use self::phase_state::PhaseCompletion;
use self::scan_state::ScanPhase;
use self::startup::StartupPlanEffects;
use super::app_render_state::FinderSplit;
use super::app_render_state::RenderBorrows;
use super::app_render_state::RenderRegistry;
use super::background::Background;
use super::columns;
use super::columns::COL_DISK;
#[cfg(test)]
use super::columns::LintCell;
use super::columns::LintColumnStatus;
#[cfg(test)]
use super::columns::StyledSegment;
use super::constants::STARTUP_PHASE_CRATES_IO;
use super::constants::STARTUP_PHASE_DISK;
use super::constants::STARTUP_PHASE_GIT;
use super::constants::STARTUP_PHASE_GITHUB;
use super::constants::STARTUP_PHASE_LANGUAGES;
use super::constants::STARTUP_PHASE_LINT;
use super::constants::STARTUP_PHASE_METADATA;
use super::constants::STARTUP_PHASE_TESTS;
use super::constants::STARTUP_ROW_TIMEOUT;
use super::integration;
use super::integration::AppPaneId;
use super::interaction;
use super::keymap;
use super::overlays::Overlays;
use super::panes;
use super::panes::BottomRow;
use super::panes::DescriptionState;
use super::panes::DetailCacheKey;
use super::panes::DetailCacheState;
use super::panes::DetailPaneData;
use super::panes::EmptyDescriptionBehavior;
use super::panes::OutputCopyAvailability;
use super::panes::OutputPane;
use super::panes::OutputPaneVisibility;
use super::panes::OutputPresentation;
use super::panes::PaneBehavior;
use super::panes::PaneId;
use super::panes::Panes;
use super::panes::ProjectRowPresentation;
use super::panes::ProjectRowWidthInput;
use super::panes::SyncedDescriptionHeight;
use super::project_list::ExpandTarget;
use super::project_list::ProjectListRowDisplayPathResolution;
use super::project_list::ProjectPathLookup::Found;
use super::project_list::ProjectPathLookup::StaleRoute;
use super::project_list::ProjectPathLookup::UnknownPath;
#[cfg(test)]
use super::project_list::ReplacementExpansion;
use super::project_list::VisibleRow;
use super::project_list_state::FitWidthsCacheKey;
use super::project_list_state::ProjectList;
use super::render;
use super::render_context::PaneRenderCtx;
use super::render_context::RenderProjectSelection;
use super::settings;
use super::settings::SettingOption;
use super::settings::SettingsRenderPreparation;
use super::settings::StartupSettings;
use super::startup_services::StartupEffect;
#[cfg(test)]
use super::startup_services::StartupEffectCounts;
use super::startup_services::StartupEnvironment;
use super::startup_services::StartupServices;
#[cfg(test)]
use super::state;
use super::state::Ci;
use super::state::CiStatusLookup;
use super::state::Config;
use super::state::GitStatusTracker;
use super::state::Inflight;
use super::state::Keymap;
use super::state::KeymapFilePath;
use super::state::Lint;
use super::state::Net;
use super::state::OwnedRunId;
use super::state::OwnedRunTerminationOutcome;
use super::state::PriorityFetchHistory;
use super::state::Scan;
use super::state::SyncTracker;
use super::state::TargetDirectoryResolution;
use super::terminal;
#[cfg(test)]
use super::test_support::FixtureDirs;
use crate::channel::Receiver;
use crate::channel::Sender;
use crate::config;
use crate::constants::TARGET_DIR;
use crate::http::RepoMetadataAvailability;
use crate::http::ServiceKind;
use crate::lint;
use crate::lint::CacheUsage;
use crate::lint::CachedLintStatus;
use crate::lint::LintPause;
use crate::lint::LintRunOrigin;
use crate::lint::LintRuns;
use crate::lint::LintStatus;
use crate::lint::LintStatusKind;
use crate::lint::PersistedLintPause;
use crate::lint::ProjectPause;
use crate::project;
use crate::project::AbsolutePath;
use crate::project::CheckoutDetection;
#[cfg(test)]
use crate::project::GitStatus;
use crate::project::LanguageStats;
use crate::project::OwnerRepo;
use crate::project::ProjectFields;
use crate::project::ProjectLanguageScan;
use crate::project::RootItem;
use crate::project::RootMemberSelection;
use crate::project::RootVendoredSelection;
use crate::project::RustProject;
use crate::project::TestCounts;
use crate::project::Visibility;
use crate::project::Visibility::Deleted;
use crate::project::Visibility::Dismissed;
use crate::project::Visibility::Visible;
use crate::project::WorktreeEntryLookup;
use crate::project::WorktreeMemberLookup;
use crate::project::WorktreeMemberVendoredLookup;
use crate::project::WorktreeVendoredLookup;
use crate::scan;
use crate::scan::BackgroundMsg;
use crate::scan::DirSizes;
use crate::scan::MetadataDispatchContext;
use crate::scan::ProjectStorage;
use crate::scan::StreamingScanStartup;
use crate::tui;

/// Ordered events for one Cargo Port-owned run.
///
/// The process actor sends both termination outcomes and child completion on
/// this channel, so completion cannot overtake an accepted request's outcome.
pub(crate) enum OwnedRunEvent {
    Started {
        owned_run_id: OwnedRunId,
    },
    Output {
        owned_run_id: OwnedRunId,
        line:         String,
    },
    /// Carriage-return line; replaces the last output line.
    Progress {
        owned_run_id: OwnedRunId,
        line:         String,
    },
    TerminationOutcome(OwnedRunTerminationOutcome),
    Finished {
        owned_run_id: OwnedRunId,
    },
}

/// The root project of the selected row, or none when the selection is not
/// a root row or its entry is gone.
pub(super) enum SelectedRootItem<'a> {
    Unavailable,
    Root(&'a RootItem),
}

/// The detail-pane data for the selected row, or none when the row's
/// project or index lookups no longer resolve.
enum SelectedPaneData {
    Unavailable,
    Available(Box<DetailPaneData>),
}

pub(super) struct App {
    /// Net subsystem. Owns the shared `HttpClient`, the GitHub
    /// sub-state (availability, repo-fetch cache, in-flight set,
    /// running tracker), and the crates.io sub-state
    /// (availability). App orchestration that touches Net plus
    /// other subsystems (toast push/dismiss, retry spawn) stays
    /// as named methods on `App`.
    pub(super) net:                  Net,
    /// Panes subsystem. Owns `pane_manager`, `pane_data`,
    /// `hovered_pane_row`, and the pane-specific view state. App's
    /// impl-files reach pane state through this handle.
    pub(super) panes:                Panes,
    /// Background subsystem. Owns the four mpsc channel pairs plus
    /// the watcher handle. The `background_*` pair is replaced wholesale on every
    /// rescan via [`Background::swap_background_channel`]; the others outlive
    /// any single rescan.
    pub(super) background:           Background,
    /// Inflight subsystem. Owns the running-paths maps, toast
    /// slots, pending queues, and example-runner state.
    pub(super) inflight:             Inflight,
    /// Lint subsystem. Owns the lint runtime, in-flight lint
    /// state, the disk cache stat counter, and the startup-pass
    /// trackers.
    pub(super) lint:                 Lint,
    /// Ci subsystem. Owns `fetch_tracker`, `fetch_toast`, and
    /// per-project `display_modes`, plus `Ci::package_display`
    /// which returns the typed [`CiDisplay`](crate::tui::state::CiDisplay) for the package
    /// detail row.
    pub(super) ci:                   Ci,
    /// Config subsystem. Owns `current_config`, `config_path`,
    /// and `config_last_seen`. Composes `WatchedFile<CargoPortConfig>`.
    pub(super) config:               Config,
    /// Keymap subsystem. Owns `current_keymap`, `keymap_path`,
    /// `keymap_last_seen`, `keymap_diagnostics_id`. Composes
    /// `WatchedFile<ResolvedKeymap>`.
    pub(super) keymap:               Keymap,
    /// Themes subsystem. Owns the user-themes directory watch and the
    /// parse-error toast slot used to dismiss prior diagnostics when
    /// the registry reloads cleanly. The active theme + registry
    /// themselves live in `tui_pane`'s `THEME_STATE`.
    pub(super) themes:               ThemeRuntime,
    /// Per-project ahead/behind tracker. Holds the eligibility flag,
    /// last-seen value, and the in-flight "Sync changes" task-toast
    /// id used to accumulate transitions within the linger window.
    pub(super) sync_tracker:         SyncTracker,
    /// Per-project `GitStatus` tracker. Holds the last-seen value and
    /// the in-flight "Git status changes" task-toast id used to
    /// accumulate transitions within the linger window.
    pub(super) git_status_tracker:   GitStatusTracker,
    /// The central per-project data store. Lint runs, CI info, git
    /// info, language stats, package/workspace fields, and disk usage
    /// all live inside the tree. Every subsystem that produces
    /// per-project data writes into it.
    pub(super) project_list:         ProjectList,
    /// Scan subsystem. Owns `scan` (`ScanState`),
    /// `dirty`, `data_generation`, `discovery_shimmers`,
    /// `pending_git_first_commit`, `metadata_store`,
    /// `target_dir_index`, `priority_fetch_path`, `lint_cache_usage`, and
    /// (test-only) `retry_spawn_mode`.
    pub(super) scan:                 Scan,
    /// Startup-phase orchestrator. Owns the per-phase trackers
    /// (`disk`, `git`, `repo`, `metadata`, `lint_phase`,
    /// `lint_count`) plus the phase state that decides when the
    /// umbrella "Startup" toast may enter its close countdown.
    pub(super) startup:              Startup,
    pub(super) startup_services:     StartupServices,
    pub(super) visited_panes:        HashSet<AppPaneId>,
    /// Overlays subsystem. Owns the overlay-mode enums
    /// (`FinderMode`, `KeymapMode`),
    /// the transient `inline_error` UI feedback, and the
    /// `status_flash` slot.
    pub(super) overlays:             Overlays,
    /// The only owner of a [`ConfirmAction`] and its [`ConfirmationReadiness`].
    confirmation_modal_state:        ConfirmationModalState,
    pub(super) animation_started:    Instant,
    /// Time the project-volume capacity was last requested. This refreshes on
    /// disk-watch updates and at a low fixed cadence for external disk use.
    pub(super) storage_refresh_at:   Instant,
    /// Time the last background crates.io refresh request was issued —
    /// the gap that keeps `App::refresh_crates_io_if_due` to one query
    /// per `CRATES_IO_REFRESH_INTERVAL_SECS`.
    pub(super) crates_io_refresh_at: Instant,
    /// Time each publishable crate name was last queried on crates.io,
    /// stamped by every fetch path (startup, watcher, priority, the
    /// background refresh). `refresh_crates_io_if_due` re-queries the
    /// oldest entry; a name absent from the map has never been queried
    /// and goes first.
    pub(super) crates_io_checked_at: HashMap<String, Instant>,
    pub(super) mouse_pos:            Option<Position>,
    /// Framework aggregator from `tui_pane`. Owns the focused-pane id,
    /// quit/restart flags, the per-pane mode-query registry, and the
    /// framework-side `Toasts`/`KeymapPane`/`SettingsPane` overlays.
    /// Stored alongside the legacy keymap path; dispatch routes
    /// through it for targeted structural lookups.
    pub(super) framework:            Framework<Self>,
    /// Framework keymap built at startup from
    /// [`tui_pane::Keymap::builder`]. Held in parallel with the legacy
    /// `keymap` field; the legacy path remains authoritative for broad
    /// key dispatch.
    pub(super) framework_keymap:     Rc<FrameworkKeymap<Self>>,
    pub(super) pending_nav_chord:    NavigationChord,
    /// The stored row presentation. A frame batch compares its rows with it,
    /// and the fit check closes the batch with its own build.
    row_presentation:                RowPresentationState,
    /// Temp directories backing the config, keymap, themes, and cache paths
    /// this `App` was built against, handed over by
    /// [`test_support::TestApp::into_quiet_app`] when a fixture returns a bare
    /// `App`. Declared last so the directories are removed only after every
    /// field that reads from them has dropped.
    #[cfg(test)]
    pub(super) fixture_dirs:         Option<FixtureDirs>,
}

/// Unpadded presentation includes hidden descendants that still affect fitting.
#[derive(PartialEq)]
struct ProjectListPresentation {
    rows:          Vec<VisibleRow>,
    presentations: Vec<ProjectRowPresentation>,
}

/// The stored row presentation, between frames and in a frame batch.
#[derive(Default)]
enum RowPresentationState {
    /// No build is stored. Input came after the last build.
    #[default]
    Unknown,
    /// The last build, while no input came after it.
    Built(ProjectListPresentation),
    /// Row messages arrived after `before`. The next build compares with it.
    BatchOpen {
        before:         ProjectListPresentation,
        row_generation: u64,
    },
}

#[cfg(test)]
thread_local! {
    /// Counts project row presentation builds for cost tests.
    pub(in crate::tui) static ROW_PRESENTATION_BUILDS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

impl ProjectListPresentation {
    fn width_inputs(&self) -> Vec<ProjectRowWidthInput> {
        self.presentations
            .iter()
            .map(panes::ProjectRowPresentation::width_input)
            .collect()
    }

    /// The name width of the widest row on screen. Each shown row is also a
    /// fit row, with the same name and a prefix of the same width.
    fn shown_name_width(&self, shown: &[VisibleRow]) -> usize {
        let shown: HashSet<VisibleRow> = shown.iter().copied().collect();
        self.rows
            .iter()
            .zip(&self.presentations)
            .filter(|(row, _)| shown.contains(row))
            .map(|(_, presentation)| presentation.width_input().name_width())
            .max()
            .unwrap_or(0)
    }
}

impl App {
    pub(in crate::tui) fn ensure_visible_rows_cached(&mut self) {
        let include_non_rust = bool::from(self.config.include_non_rust());
        self.project_list.recompute_visibility(include_non_rust);
    }

    /// Return the cached visible rows. Must call `ensure_visible_rows_cached()` first.
    pub(in crate::tui) fn visible_rows(&self) -> &[VisibleRow] { self.project_list.visible_rows() }

    /// Build the row presentation once for the frame. It closes the frame
    /// batch, keys the fit widths, and stays stored for the next batch.
    pub(in crate::tui) fn ensure_fit_widths_cached(&mut self) {
        let presentation = self.project_row_presentation();
        self.close_row_batch(&presentation);
        self.refresh_fit_widths(&presentation);
        self.row_presentation = RowPresentationState::Built(presentation);
    }

    fn refresh_fit_widths(&mut self, presentation: &ProjectListPresentation) {
        let desired = FitWidthsCacheKey {
            presentation:     presentation.width_inputs(),
            summary_bytes:    self.project_list.visible_disk_total(),
            visible_rows:     self.visible_rows().to_vec(),
            include_non_rust: bool::from(self.config.include_non_rust()),
            lint_enabled:     self.config.lint_enabled().into(),
            storage:          self.project_list.project_storage(),
        };
        if self.project_list.fit_widths_state.is_current(&desired) {
            return;
        }
        let root_labels = self
            .project_list
            .resolved_root_labels(bool::from(self.config.include_non_rust()));
        let widths = panes::compute_project_list_widths(
            &self.project_list,
            &self.scan.manifest_metadata,
            &root_labels,
            LintColumnStatus::from(self.config.current().lint.enabled),
            0,
        );
        let mut widths = widths;
        widths.set_shown_name_width(presentation.shown_name_width(self.visible_rows()));
        let total = self
            .project_list
            .visible_disk_total()
            .total()
            .map_or_else(|| "…".to_string(), render::format_bytes);
        widths.observe(COL_DISK, columns::display_width(&total));
        if let ProjectStorage::Available(bytes) = self.project_list.project_storage() {
            widths.observe(
                COL_DISK,
                columns::display_width(&render::format_bytes(bytes)),
            );
        }
        self.project_list.set_fit_widths(desired, widths);
    }

    pub(in crate::tui) fn ensure_disk_cache(&mut self) {
        let desired = self.project_list.disk_cache_key();
        if self.project_list.disk_cache_state.is_current(&desired) {
            return;
        }
        let sorted = panes::compute_disk_cache(&desired);
        self.project_list.set_disk_cache(desired, sorted);
    }

    /// Ensure per-pane data on `PaneManager` is up to date for the selected
    /// project. Short-circuits when neither the selected row nor the app's
    /// data generation has changed since the last build — both are the only
    /// inputs to `build_selected_pane_data`, so a matching stamp means the
    /// stored detail is still correct.
    pub(in crate::tui) fn ensure_detail_cached(&mut self) {
        let desired = match self.project_list.selected_row() {
            Some(row) => DetailCacheState::Current(DetailCacheKey {
                visible_row: row,
                generation:  self.scan.generation(),
            }),
            None => DetailCacheState::Cleared,
        };
        if self.panes.pane_data.detail_is_current(desired) {
            return;
        }
        let started = std::time::Instant::now();
        let pane_started = std::time::Instant::now();
        let pane = match desired {
            DetailCacheState::Current(key) => self.build_selected_pane_data(key.visible_row),
            DetailCacheState::Cleared => SelectedPaneData::Unavailable,
        };
        let pane_ms = tui_pane::perf_log_ms(pane_started.elapsed().as_millis());
        if let (DetailCacheState::Current(key), SelectedPaneData::Available(data)) = (desired, pane)
        {
            let ci_started = std::time::Instant::now();
            let ci = tui::panes::build_ci_data(self);
            let ci_ms = tui_pane::perf_log_ms(ci_started.elapsed().as_millis());
            let lints_started = std::time::Instant::now();
            let lints = tui::panes::build_lints_data(self);
            let lints_ms = tui_pane::perf_log_ms(lints_started.elapsed().as_millis());
            self.ci.set_content(ci);
            self.lint.set_content(lints);
            self.panes
                .set_detail_data(key, data.package, data.git, data.targets);
            tracing::trace!(
                target: PERF_LOG_TARGET,
                total_ms = tui_pane::perf_log_ms(started.elapsed().as_millis()),
                pane_ms,
                ci_ms,
                lints_ms,
                "detail_build_breakdown"
            );
        } else {
            self.ci.clear_content();
            self.lint.clear_content();
            self.panes.clear_detail_data(desired);
        }
    }

    /// Reuse the row renderer for change detection so diagnostic markers, Git
    /// state and width inputs have one presentation owner. Freeze animation time.
    fn project_row_presentation(&self) -> ProjectListPresentation {
        let lookup = self.ci.status_lookup();
        let rows = self.project_list.width_input_rows();
        let presentations =
            panes::project_width_presentations(&self.presentation_ctx(&lookup), &rows);
        ProjectListPresentation {
            rows,
            presentations,
        }
    }

    /// Forget a stored build, because input can change the rows. An open
    /// frame batch keeps the rows it compares with.
    pub(in crate::tui) fn forget_row_presentation(&mut self) {
        if matches!(self.row_presentation, RowPresentationState::Built(_)) {
            self.row_presentation = RowPresentationState::Unknown;
        }
    }

    /// Whether row messages changed rows that no build compared yet.
    pub(in crate::tui) const fn row_batch_is_open(&self) -> bool {
        matches!(
            self.row_presentation,
            RowPresentationState::BatchOpen { .. }
        )
    }

    /// The render context for row presentations, with animation time frozen.
    fn presentation_ctx<'a>(&'a self, lookup: &'a CiStatusLookup) -> PaneRenderCtx<'a> {
        PaneRenderCtx {
            color_mode:                self.framework.color_mode,
            animation_elapsed:         Duration::ZERO,
            config:                    &self.config,
            project_list:              &self.project_list,
            selected_project_path:     RenderProjectSelection::from(
                self.selected_project_path_for_render(),
            ),
            scan:                      &self.scan,
            ci_status_lookup:          lookup,
            settings_render_inputs:    SettingsRenderPreparation::NotPrepared,
            synced_description_height: SyncedDescriptionHeight::default(),
            empty_package_description: EmptyDescriptionBehavior::ShowPlaceholder,
            output_presentation:       OutputPresentation::derive(
                self.inflight.owned_run().output_state(),
                self.inflight.owned_run().running_label(),
            ),
        }
    }

    /// Constructor entry — declared here in `mod.rs` so `pub(super)`
    /// reaches `tui` (its parent module), satisfying callers in
    /// sibling modules `tui::terminal` and `tui::interaction`. The
    /// real construction logic is the `AppBuilder<S>` typestate
    /// pipeline in `construct.rs`; this shim drives the chain
    /// end-to-end and is visibility-anchored to `tui::app::mod`.
    pub(super) fn new(
        projects: &[RootItem],
        background_tx: Sender<BackgroundMsg>,
        background_rx: Receiver<BackgroundMsg>,
        startup_settings: StartupSettings,
        startup_environment: StartupEnvironment,
        color_mode: ColorMode,
    ) -> Result<Self, Error> {
        construct::AppBuilder::new(
            projects,
            background_tx,
            background_rx,
            startup_settings,
            startup_environment,
            color_mode,
        )
        .open_channels()
        .run_startup()
        .build()
    }

    #[cfg(test)]
    pub(super) fn startup_effect_counts(&self) -> StartupEffectCounts {
        self.startup_services.counts()
    }

    /// Whether the currently selected row is a lint-owning node.
    /// Only roots and worktree entries own lint state. Members,
    /// vendored packages, and group headers do not — the match is
    /// exhaustive so new variants must be classified.
    ///
    /// Declared in `mod.rs` (not `lint.rs`) so `pub(super)` reaches
    /// `tui` and satisfies the caller in `tui/panes/actions.rs`.
    pub(super) fn selected_row_owns_lint(&self) -> bool {
        match self.project_list.selected_row() {
            Some(
                VisibleRow::Root { .. }
                | VisibleRow::WorktreeEntry { .. }
                | VisibleRow::WorktreeGroupHeader { .. },
            ) => true,
            Some(
                VisibleRow::GroupHeader { .. }
                | VisibleRow::Member { .. }
                | VisibleRow::MemberVendored { .. }
                | VisibleRow::Vendored { .. }
                | VisibleRow::Submodule { .. }
                | VisibleRow::WorktreeMember { .. }
                | VisibleRow::WorktreeMemberVendored { .. }
                | VisibleRow::WorktreeVendored { .. },
            )
            | None => false,
        }
    }

    /// Resolve a [`LintStatus`] to the [`LintCell`] (icon + style
    /// pair) rendered in the Lint column. Single source of truth:
    /// the icon and style cannot drift because both derive from
    /// the same status here. Returns the `NoLog` cell when lint
    /// is disabled.
    ///
    /// Test-only thin delegator to
    /// [`crate::tui::state::lint_cell_for`]. Production callers
    /// in `tui/panes/project_list/` use the free fn directly
    /// because `Pane::render` has no `&App` to call methods on.
    #[cfg(test)]
    pub(super) fn lint_cell(&self, status: &LintStatus) -> LintCell {
        state::lint_cell_for(status, &self.config, self.animation_started.elapsed())
    }

    pub(super) fn prune_toasts(&mut self) {
        let now = Instant::now();
        self.framework.toasts.prune_tracked_items(now);
        self.framework.toasts.prune(now);
        if self.base_focus() == PaneId::Toasts && self.framework.toasts.active_now().is_empty() {
            self.set_focus_to_pane(PaneId::ProjectList);
        }
    }

    /// Wake interval for the event loop — always bounded, never
    /// block-forever. Returns the animation cadence (~80 ms) while any
    /// on-screen animation is live, otherwise a ~1 s idle heartbeat
    /// floor. The floor keeps the mtime-polled config/keymap/theme
    /// reload (`maybe_reload_*_from_disk`) alive when idle, since the loop drains them on every
    /// wake (PD1) and no filesystem watcher covers those files.
    ///
    /// [`is_animating`](Self::is_animating) must mirror the render-time
    /// spinner and shimmer checks; toast timing comes from
    /// [`tui_pane::Toasts::next_visual_change_deadline`]. A new animated
    /// element added at render time without a matching deadline or predicate
    /// here will not advance while the screen is otherwise idle.
    pub(super) fn animation_timeout(&self) -> Duration { self.animation_timeout_at(Instant::now()) }

    /// Compute the wake interval from the same clock as the frame inputs.
    pub(super) fn animation_timeout_at(&self, now: Instant) -> Duration {
        const IDLE_HEARTBEAT: Duration = Duration::from_secs(1);
        let animation_timeout = if self.is_animating() {
            ANIMATION_TICK
        } else {
            IDLE_HEARTBEAT
        };
        match self.framework.toasts.next_visual_change_deadline(now) {
            ToastVisualDeadline::NoVisualChangeScheduled => animation_timeout,
            ToastVisualDeadline::At(deadline) => {
                animation_timeout.min(deadline.saturating_duration_since(now))
            },
        }
    }

    /// Whether any on-screen animation is currently live: scan discovery
    /// shimmers or the in-flight lint / clean / example-run spinners. Composed
    /// from per-subsystem predicates so each owns the definition of
    /// "animating" for its own state.
    fn is_animating(&self) -> bool {
        self.scan.needs_animation()
            || self.project_list.has_running_lints()
            || self.inflight.needs_animation()
            || self.net.github.has_pr_check_polls()
    }

    pub(super) fn show_timed_toast(&mut self, title: impl Into<String>, body: impl Into<String>) {
        self.framework.toasts.push_status(title, body);
    }

    pub(super) fn copy_focused_selection(&mut self) {
        let mut backend = SystemClipboard::new();
        self.copy_focused_selection_with_backend(&mut backend);
    }

    pub(super) fn copy_focused_selection_with_backend<B>(&mut self, backend: &mut B)
    where
        B: ClipboardBackend,
    {
        let outcome = self.framework.copy_selection(self, backend);
        // Output copies retain the line count and collapse the selection to the tail.
        // The shared outcome carries only the payload label.
        if matches!(outcome, CopyOutcome::Copied { .. }) && self.focus_is(PaneId::Output) {
            let live = self.inflight.owned_run().output().to_vec();
            let count = self.panes.output.selection_line_count(&live);
            self.panes.output.collapse_to_tail();
            let lines = if count == 1 { "line" } else { "lines" };
            self.show_timed_toast("Copy", format!("Copied {count} {lines}"));
            return;
        }
        tui_pane::show_copy_outcome(&mut self.framework.toasts, outcome);
    }

    pub(super) fn show_timed_warning_toast(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
    ) {
        self.framework
            .toasts
            .push_status_styled(title, body, Warning);
    }

    pub(super) fn finish_task_toast(&mut self, task_id: ToastTaskId) {
        self.framework.toasts.finish_task(task_id);
        self.prune_toasts();
    }

    pub(super) fn set_task_tracked_items(&mut self, task_id: ToastTaskId, items: &[TrackedItem]) {
        self.framework.toasts.set_tracked_items(task_id, items);
    }

    /// Begin a clean for `project_path`. Returns `true` if a cargo clean
    /// should be spawned; `false` when the project is already clean,
    /// in which case a timed "Already clean" toast is shown and no
    /// spinner is started.
    pub(super) fn start_clean(&mut self, project_path: &AbsolutePath) -> bool {
        let target_dir = match self.scan.resolve_target_dir(project_path) {
            TargetDirectoryResolution::Resolved(path) => path,
            TargetDirectoryResolution::MetadataMissing
            | TargetDirectoryResolution::MetadataStorePoisoned => {
                AbsolutePath::from(project_path.as_path().join(TARGET_DIR))
            },
        };
        if !target_dir.as_path().exists() {
            let name = project::home_relative_path(project_path.as_path());
            self.show_timed_toast("Already clean", name);
            return false;
        }
        self.inflight
            .clean_mut()
            .insert(project_path.clone(), Instant::now());
        self.sync_running_clean_toast();
        true
    }

    pub(super) fn clean_spawn_failed(&mut self, project_path: &AbsolutePath) {
        self.inflight.clean_mut().remove(project_path.as_path());
        self.sync_running_clean_toast();
    }

    pub(super) fn dismiss_toast(&mut self, id: ToastId) {
        self.framework.toasts.dismiss(id);
        self.prune_toasts();
    }

    pub(super) fn register_discovery_shimmer(&mut self, path: &Path) {
        if !self.scan.is_complete() || !self.config.discovery_shimmer_enabled() {
            return;
        }
        let shimmer =
            DiscoveryShimmer::new(Instant::now(), self.config.discovery_shimmer_duration());
        self.scan
            .discovery_shimmers_mut()
            .insert(AbsolutePath::from(path), shimmer);
    }

    /// Test-only thin delegator to
    /// [`discovery_name_segments_for_path_with_refs`]. Production
    /// callers use the free fn directly.
    #[cfg(test)]
    pub(super) fn discovery_name_segments_for_path(
        &self,
        row_path: &Path,
        name: &str,
        git_status: Option<GitStatus>,
        row_kind: DiscoveryRowKind,
    ) -> Option<Vec<StyledSegment>> {
        discovery_name_segments_for_path_with_refs(
            &self.scan,
            &self.config,
            &self.project_list,
            row_path,
            name,
            git_status,
            row_kind,
        )
    }

    pub(super) fn prune_inactive_project_state(&mut self, disk_entries: &[(String, AbsolutePath)]) {
        if let Ok(mut store) = self.scan.metadata_store().lock() {
            store.retain_checkouts(|root| self.project_list.is_rust_at_path(root));
        }
        self.scan
            .manifest_metadata
            .retain_rust_projects(&self.project_list);
        let mut all_paths: HashSet<AbsolutePath> = HashSet::new();
        self.project_list.for_each_leaf_path(|path, _| {
            all_paths.insert(AbsolutePath::from(path));
        });
        if let Ok(mut store) = self.scan.metadata_store().lock() {
            let disk_paths = all_paths
                .iter()
                .cloned()
                .chain(disk_entries.iter().map(|(_, path)| path.clone()))
                .collect();
            store.disk_usage.retain_projects(&disk_paths);
        }
        let discovered: HashSet<_> = disk_entries.iter().map(|(_, path)| path).collect();
        self.scan.source_measurements.retain_projects(|root| {
            discovered.contains(root) || matches!(self.project_list.at_path(root), Found(_))
        });
        self.scan
            .pending_git_first_commit_mut()
            .retain(|path, _| all_paths.contains(path));
        self.ci
            .fetch_tracker
            .retain(|path| all_paths.contains(path));
    }

    pub(super) fn lint_at_path(&self, path: &Path) -> Option<&LintRuns> {
        self.project_list.lint_at_path(path)
    }

    pub(super) fn lint_at_path_mut(&mut self, path: &Path) -> Option<&mut LintRuns> {
        self.project_list.lint_at_path_mut(path)
    }

    pub(super) fn clear_all_lint_state(&mut self) {
        let mut paths = Vec::new();
        self.project_list.for_each_leaf_path(|path, is_rust| {
            if is_rust {
                paths.push(path.to_path_buf());
            }
        });
        for path in &paths {
            if let Some(lr) = self.project_list.lint_at_path_mut(path) {
                lr.clear_runs();
            }
            self.lint.clear_running_path(path);
        }
    }

    /// Hide the Package placeholder while Git is pending or shows its own description.
    pub(super) fn empty_package_description(&self) -> EmptyDescriptionBehavior {
        match self.panes.git.content().map(|data| &data.description) {
            Some(DescriptionState::KnownEmpty) => EmptyDescriptionBehavior::ShowPlaceholder,
            Some(DescriptionState::Pending | DescriptionState::Known(_)) | None => {
                EmptyDescriptionBehavior::RenderNothing
            },
        }
    }

    /// Borrow the pane registry and its render context separately.
    /// Compute shared queries before this mutable borrow.
    pub(super) fn split_for_render<'a>(
        &'a mut self,
        selected_project_path: RenderProjectSelection<'a>,
        animation_elapsed: Duration,
        ci_status_lookup: &'a CiStatusLookup,
        overlay_inputs: OverlayRenderInputs<'a>,
        synced_description_height: SyncedDescriptionHeight,
        empty_package_description: EmptyDescriptionBehavior,
    ) -> RenderBorrows<'a> {
        let Self {
            panes,
            lint,
            ci,
            config,
            project_list,
            inflight,
            scan,
            framework,
            ..
        } = self;
        let output_presentation = OutputPresentation::derive(
            inflight.owned_run().output_state(),
            inflight.owned_run().running_label(),
        );
        let registry = RenderRegistry {
            package: &mut panes.package,
            lang: &mut panes.lang,
            cpu: &mut panes.cpu,
            git: &mut panes.git,
            targets: &mut panes.targets,
            project_list: &mut panes.project_list,
            output: &mut panes.output,
            lint,
            ci,
            settings_pane: &mut framework.settings_pane,
        };
        let pane_render_context = PaneRenderCtx {
            color_mode: framework.color_mode,
            animation_elapsed,
            config,
            project_list,
            selected_project_path,
            scan,
            ci_status_lookup,
            settings_render_inputs: overlay_inputs.settings,
            synced_description_height,
            output_presentation,
            empty_package_description,
        };
        RenderBorrows {
            registry,
            pane_render_ctx: pane_render_context,
        }
    }

    /// Split-borrow accessor for the app-modal Finder overlay
    /// render path. The finder pane lives on `overlays`; the
    /// disjoint borrow of `&self.config` and `&self.project_list`
    /// is sound. Finder sits outside the tiled render loop because
    /// the popup sizes itself off the whole frame area.
    pub(super) fn split_finder_for_render(&mut self) -> FinderSplit<'_> {
        let output_presentation = OutputPresentation::derive(
            self.inflight.owned_run().output_state(),
            self.inflight.owned_run().running_label(),
        );
        FinderSplit {
            finder_pane: &mut self.overlays.finder_pane,
            config: &self.config,
            project_list: &self.project_list,
            scan: &self.scan,
            output_presentation,
        }
    }

    /// Compute `selected_project_path` once for the current frame
    /// and hand it to per-pane dispatchers via `DispatchArgs`. It
    /// requires both `&Selection` and `&Scan` (resolves a row to
    /// a path), so panes can't recompute it from disjoint borrows
    /// after the dispatcher has split them.
    pub(super) fn selected_project_path_for_render(&self) -> Option<&Path> {
        self.project_list.selected_project_path()
    }

    pub(super) fn apply_hovered_pane_row(&mut self) { interaction::apply_hovered_pane_row(self); }

    #[cfg(test)]
    pub(super) fn open_ready_confirmation_for_test(&mut self, action: ConfirmAction) {
        self.open_confirmation(action, ConfirmationReadiness::Ready);
    }

    #[cfg(test)]
    pub(super) fn open_verifying_clean_confirmation_for_test(&mut self, primary: AbsolutePath) {
        self.open_verifying_confirmation_for_test(ConfirmAction::Clean(primary.clone()), primary);
    }

    #[cfg(test)]
    pub(super) fn open_verifying_confirmation_for_test(
        &mut self,
        action: ConfirmAction,
        primary: AbsolutePath,
    ) {
        self.open_confirmation(
            action,
            ConfirmationReadiness::VerifyingCleanMetadata(primary),
        );
    }

    /// Open a Clean confirm popup for `project_path`, first checking
    /// whether the project's workspace manifest has drifted since the
    /// last `cargo metadata` run. On drift: dispatch a `cargo metadata` refresh,
    /// mark the confirm as verifying (popup blocks `y` until the
    /// refresh lands). On match: open the confirm Ready immediately.
    pub fn request_clean_confirm(&mut self, project_path: AbsolutePath) {
        let confirmation_readiness = if self.scan.should_verify_before_clean(&project_path) {
            let dispatch = self.clean_metadata_dispatch();
            scan::spawn_cargo_metadata_refresh(dispatch, project_path.clone());
            ConfirmationReadiness::VerifyingCleanMetadata(project_path.clone())
        } else {
            ConfirmationReadiness::Ready
        };
        self.open_confirmation(ConfirmAction::Clean(project_path), confirmation_readiness);
    }

    /// Open the confirm dialog for a group-level clean — fans out to
    /// primary + every linked worktree. The Verifying gate re-uses the
    /// primary's workspace fingerprint; linked worktrees typically share
    /// the same workspace manifest chain (same project, different
    /// branches), so a single-primary re-fetch covers the drift window
    /// for the group. If a linked worktree has diverged independently
    /// (different `.cargo/config.toml`, etc.), its own re-dispatch will
    /// still land before `start_clean` resolves its target dir.
    pub fn request_clean_group_confirm(
        &mut self,
        primary: AbsolutePath,
        linked: Vec<AbsolutePath>,
    ) {
        let confirmation_readiness = if self.scan.should_verify_before_clean(&primary) {
            let dispatch = self.clean_metadata_dispatch();
            scan::spawn_cargo_metadata_refresh(dispatch, primary.clone());
            ConfirmationReadiness::VerifyingCleanMetadata(primary.clone())
        } else {
            ConfirmationReadiness::Ready
        };
        self.open_confirmation(
            ConfirmAction::CleanGroup { primary, linked },
            confirmation_readiness,
        );
    }

    /// Toggle lints for the selected project's lint-owning root (bound to
    /// Space). A workspace member resolves to its workspace root, so all of
    /// that workspace's lint commands pause together.
    pub fn toggle_selected_lint_pause(&mut self) {
        let Some(runtime) = self.lint.runtime().cloned() else {
            return;
        };
        let Some(project_root) = self.selected_lint_owner_path() else {
            return;
        };
        if runtime.global_pause() == LintPause::Paused {
            return;
        }
        if runtime.project_pause(&project_root) == ProjectPause::Paused {
            self.resume_project_lints(&project_root);
        } else {
            self.open_confirmation(
                ConfirmAction::PauseLintProject(project_root),
                ConfirmationReadiness::Ready,
            );
        }
    }

    /// Toggle all lint operations (bound to Shift+Space). Pausing opens a
    /// confirm dialog; resuming is immediate. Individual project pauses remain
    /// in effect when the global pause is released.
    pub fn toggle_all_lint_pause(&mut self) {
        let Some(runtime) = self.lint.runtime().cloned() else {
            return;
        };
        if runtime.global_pause() == LintPause::Paused {
            self.resume_all_lints();
        } else {
            self.open_confirmation(ConfirmAction::PauseAllLints, ConfirmationReadiness::Ready);
        }
    }

    /// Resolve the selected row to the root that owns its lint runs. The
    /// project list maps workspace-member rows to their workspace here.
    fn selected_lint_owner_path(&self) -> Option<AbsolutePath> {
        let selected_path = self.project_list.selected_project_path()?;
        self.project_list.lint_owner_path(selected_path)
    }

    /// Pause all lint operations: kill in-flight runs and hold new runs in the
    /// runtime. Surfaces a sticky warning toast that stays until resume.
    /// Invoked from the `PauseAllLints` confirm on `y`.
    pub(super) fn pause_all_lints(&mut self) {
        let Some(runtime) = self.lint.runtime() else {
            return;
        };
        runtime.pause();
        lint::record_paused(self.config.current());
        // Count the runs being killed before their terminal statuses drain the
        // running-lint toast, so the cancellation notice can name how many.
        let cancelled = self.lint.running_toast_path_count();
        let id = self.framework.toasts.push_styled(
            LINT_PAUSED_TOAST_TITLE,
            LINT_PAUSED_TOAST_BODY,
            Warning,
        );
        self.lint.set_pause_toast(id);
        if cancelled > 0 {
            let plural = if cancelled == 1 { "lint" } else { "lints" };
            self.framework.toasts.push_status(
                LINT_CANCELLED_TOAST_TITLE,
                format!("Stopped {cancelled} running {plural}."),
            );
        }
    }

    /// Pause lint operations for one workspace or standalone package. Its
    /// in-flight run is cancelled without affecting the other lint workers.
    pub(super) fn pause_project_lints(&mut self, project_root: &AbsolutePath) {
        let Some(runtime) = self.lint.runtime() else {
            return;
        };
        if runtime.global_pause() == LintPause::Paused
            || runtime.project_pause(project_root) == ProjectPause::Paused
        {
            return;
        }
        runtime.pause_project(project_root.to_owned());
        lint::record_project_paused(self.config.current(), project_root.as_path());
        self.framework.toasts.push_status_styled(
            LINT_PROJECT_PAUSED_TOAST_TITLE,
            format!(
                "Lint runs for {} are paused.",
                project::home_relative_path(project_root.as_path())
            ),
            Warning,
        );
    }

    /// Resume all lint operations: dismiss the sticky warning toast, tell the
    /// runtime to re-dispatch the catch-up runs accumulated while paused, and
    /// flash a green confirmation toast.
    pub(super) fn resume_all_lints(&mut self) {
        if let Some(runtime) = self.lint.runtime() {
            runtime.resume();
        }
        lint::record_resumed(self.config.current());
        if let Some(id) = self.lint.take_pause_toast() {
            self.framework.toasts.dismiss(id);
        }
        self.framework.toasts.push_status_styled(
            LINT_RESUMED_TOAST_TITLE,
            LINT_RESUMED_TOAST_BODY,
            Success,
        );
    }

    /// Resume one workspace or standalone package. Its delayed source changes
    /// re-enter the normal catch-up path unless all lints remain paused.
    pub(super) fn resume_project_lints(&mut self, project_root: &AbsolutePath) {
        let Some(runtime) = self.lint.runtime() else {
            return;
        };
        if runtime.global_pause() == LintPause::Paused
            || runtime.project_pause(project_root) == ProjectPause::Active
        {
            return;
        }
        runtime.resume_project(project_root.to_owned());
        lint::record_project_resumed(self.config.current(), project_root.as_path());
        self.framework.toasts.push_status_styled(
            LINT_PROJECT_RESUMED_TOAST_TITLE,
            format!(
                "Catching up lint runs for {}.",
                project::home_relative_path(project_root.as_path())
            ),
            Success,
        );
    }

    /// Re-apply the pause state to a freshly spawned runtime after a lint
    /// config change. The new runtime starts unpaused, so a paused session
    /// re-pauses it; if lint became disabled, the sticky toast is cleared
    /// because a missing runtime can't be paused.
    pub(super) fn reapply_lint_pause_after_runtime_swap(&mut self) {
        if !self.lint.is_paused() {
            return;
        }
        if let Some(runtime) = self.lint.runtime() {
            runtime.pause();
        } else if let Some(id) = self.lint.take_pause_toast() {
            self.framework.toasts.dismiss(id);
        }
    }

    /// Resume a paused session paused after a restart. When the persisted pause
    /// marker is set, pause the freshly spawned runtime and re-raise the sticky
    /// warning toast — without the confirm dialog a live pause shows. Runs
    /// before project registration and the startup staleness sweep, so the
    /// triggers those produce are held and shown as `Stale` rather than briefly
    /// starting and then being killed.
    pub(super) fn restore_persisted_lint_pause(&mut self) {
        if self.lint.is_paused()
            || lint::persisted_pause(self.config.current()) == PersistedLintPause::Resumed
        {
            return;
        }
        let Some(runtime) = self.lint.runtime() else {
            return;
        };
        runtime.pause();
        let id = self.framework.toasts.push_styled(
            LINT_PAUSED_TOAST_TITLE,
            LINT_PAUSED_TOAST_BODY,
            Warning,
        );
        self.lint.set_pause_toast(id);
    }

    /// A `MetadataDispatchContext` built from the current App state.
    /// Any path that admits a Rust project into the list (discovery,
    /// refresh) builds one and hands it to the insertion method, which
    /// dispatches the `cargo metadata` refresh — so a project can't
    /// enter the list without its metadata scheduled.
    pub(super) fn metadata_dispatch(&self) -> MetadataDispatchContext {
        MetadataDispatchContext {
            handle:             self.net.http_client.handle.clone(),
            sender:             self.background.background_sender(),
            metadata_store:     Arc::clone(self.scan.metadata_store()),
            metadata_refreshes: self.scan.metadata_refreshes.clone(),
            // Bound by the scan-concurrency cap so these refreshes can't
            // monopolize the metadata blocking pool.
            metadata_limit:     Arc::new(tokio::sync::Semaphore::new(
                config::active_config().scan.metadata_concurrency.get(),
            )),
        }
    }

    /// The dispatch context `request_clean_confirm` uses to re-run
    /// `cargo metadata` on fingerprint drift.
    fn clean_metadata_dispatch(&self) -> MetadataDispatchContext { self.metadata_dispatch() }

    pub(super) const fn confirmation_modal_state(&self) -> &ConfirmationModalState {
        &self.confirmation_modal_state
    }

    pub(super) const fn confirmation_is_open(&self) -> bool {
        self.confirmation_modal_state.is_open()
    }

    /// Replace any existing confirmation action and readiness state together.
    fn open_confirmation(&mut self, action: ConfirmAction, readiness: ConfirmationReadiness) {
        self.confirmation_modal_state = ConfirmationModalState::Open { action, readiness };
    }

    /// Mark only the open clean confirmation for `workspace_root` ready.
    ///
    /// Both the action primary path and its verification path must match. A
    /// canceled, replaced, unrelated, or wrong-workspace metadata arrival
    /// therefore cannot affect the currently visible modal.
    pub(super) fn finish_clean_metadata_confirmation(&mut self, workspace_root: &AbsolutePath) {
        let ConfirmationModalState::Open { action, readiness } = &mut self.confirmation_modal_state
        else {
            return;
        };
        let ConfirmationReadiness::VerifyingCleanMetadata(verifying_primary) = readiness else {
            return;
        };
        let action_primary_matches = match action {
            ConfirmAction::Clean(primary) | ConfirmAction::CleanGroup { primary, .. } => {
                primary == workspace_root
            },
            ConfirmAction::PauseLintProject(_) | ConfirmAction::PauseAllLints => false,
        };
        if action_primary_matches && verifying_primary == workspace_root {
            *readiness = ConfirmationReadiness::Ready;
        }
    }

    pub(super) fn dismiss_confirmation(&mut self) {
        self.confirmation_modal_state = ConfirmationModalState::Closed;
    }

    pub(super) fn accept_confirmation(&mut self) -> ConfirmationAcceptance {
        match std::mem::replace(
            &mut self.confirmation_modal_state,
            ConfirmationModalState::Closed,
        ) {
            ConfirmationModalState::Closed => ConfirmationAcceptance::Closed,
            ConfirmationModalState::Open {
                action,
                readiness: ConfirmationReadiness::Ready,
            } => ConfirmationAcceptance::Ready(action),
            confirmation_modal_state @ ConfirmationModalState::Open {
                readiness: ConfirmationReadiness::VerifyingCleanMetadata(_),
                ..
            } => {
                self.confirmation_modal_state = confirmation_modal_state;
                ConfirmationAcceptance::Verifying
            },
        }
    }

    /// Apply the Output-pane focus behavior after `OwnedRun` replaces its
    /// retained output buffer.
    pub(super) fn owned_run_output_replaced(&mut self, output_was_empty: bool) {
        if output_was_empty && !self.inflight.owned_run().output_is_empty() {
            self.panes.output.reset_for_open();
            self.set_focus_to_pane(PaneId::Output);
        }
    }

    #[cfg(test)]
    pub(super) fn set_example_output(&mut self, output: Vec<String>) {
        let output_was_empty = self.inflight.owned_run().output_is_empty();
        self.inflight.set_example_output(output);
        self.owned_run_output_replaced(output_was_empty);
    }

    /// Borrow `App` for a structural mutation of the project tree.
    /// The returned guard borrows `&mut ProjectList + &mut Panes +
    /// &mut Selection` directly so its `Drop` can fan out across the
    /// three subsystems with the dependency declared at the type
    /// level. `mutate_tree` stays on `App` so callers can split-borrow
    /// the three disjoint fields.
    ///
    /// Mutation guard (RAII) — fan-out flavor. See "Recurring
    /// patterns" in this module.
    pub(super) const fn mutate_tree(&mut self) -> TreeMutation<'_> {
        let non_rust = self.config.current().tui.include_non_rust;
        let Self {
            project_list: projects,
            panes,
            ..
        } = self;
        TreeMutation {
            projects,
            panes,
            non_rust,
        }
    }

    pub(super) fn owner_repo_for_path(&self, path: &Path) -> Option<OwnerRepo> {
        self.project_list.owner_repo_for_path_inner(path)
    }

    pub(super) fn ci_toggle_available_for(&self, path: &Path) -> bool {
        self.project_list.ci_toggle_available_for_inner(path)
    }

    pub(super) fn set_ci_display_mode_for(&mut self, path: &Path, mode: CiRunDisplayMode) {
        self.set_ci_display_mode_for_inner(path, mode);
    }

    pub(super) fn reset_cpu_monitor(&mut self) { self.panes.reset_cpu(&self.config.current().cpu); }

    // ── Group 3 cross-subsystem orchestrators (post-Phase-9) ────────
    //
    // These read or mutate two or more subsystems and have no single
    // subsystem they belong to. They live in `mod.rs` so `pub(super)`
    // reaches `crate::tui` and external callers (`tui/input.rs`,
    // `tui/render.rs`, `tui/finder.rs`, etc.) can reach them.

    /// Open the settings overlay and position the cursor on `IncludeDirs`
    /// when no include directories are configured. Touches Config +
    /// Focus + Overlays + Panes + `inline_error`.
    pub(super) fn force_settings_if_unconfigured(&mut self) {
        if !self.config.current().tui.include_dirs.is_empty() {
            return;
        }
        if self.framework.overlay() != Some(FrameworkOverlayId::Settings) {
            self.dispatch_framework_global_action(GlobalAction::OpenSettings);
        }
        if let Some(idx) = settings::selection_index_for_setting(self, SettingOption::IncludeDirs) {
            self.framework.settings_pane.select_row(idx);
        }
        self.overlays
            .set_inline_error("Configure at least one include directory before continuing");
    }

    fn dispatch_framework_global_action(&mut self, action: GlobalAction) {
        let keymap = Rc::clone(&self.framework_keymap);
        keymap.dispatch_framework_global(action, self);
    }

    pub(super) fn rebuild_framework_keymap_from_disk(&mut self) -> Result<(), String> {
        let framework_builder =
            FrameworkKeymap::<Self>::builder().vim_mode(self.config.current().tui.navigation_keys);
        let framework_builder = if let KeymapFilePath::Resolved(path) = self.keymap.path() {
            let path = path.to_path_buf();
            let display_path = path.display().to_string();
            keymap::migrate_removed_action_keys_on_disk(&path).map_err(|err| {
                format!("migrating removed keymap actions in {display_path}: {err}")
            })?;
            framework_builder
                .load_toml(path)
                .map_err(|err| format!("loading keymap from {display_path}: {err}"))?
        } else {
            framework_builder
        };
        let framework_keymap =
            integration::build_framework_keymap(framework_builder, &mut self.framework)
                .map_err(|err| format!("building framework keymap: {err}"))?;
        self.framework_keymap = Rc::new(framework_keymap);
        Ok(())
    }

    pub(super) fn close_framework_overlay_if_open(&mut self) {
        if self.framework.overlay().is_some() {
            self.dispatch_framework_global_action(GlobalAction::Dismiss);
        }
    }

    pub(super) const fn focused_pane_id(&self) -> PaneId {
        Self::pane_id_for_focus(*self.framework.focused())
    }

    pub(super) fn focus_is(&self, pane: PaneId) -> bool { self.focused_pane_id() == pane }

    /// Keep focus off whichever bottom-row pane the layout currently
    /// hides. The bottom row shows the full-width Output pane while
    /// example output is present and the Lints/CiRuns diagnostics panes
    /// otherwise — the two layouts are never on screen together. Focus
    /// is tracked separately from that choice, so a stale focus can
    /// point at the hidden pane (e.g. starting a second run while the
    /// previous run's buffer is still shown leaves focus on `CiRuns`).
    /// Redirect focus to the visible counterpart so the status bar and
    /// key dispatch match what the user sees.
    pub(super) fn reconcile_bottom_row_focus(&mut self) {
        match (self.output_pane_visibility(), self.focused_pane_id()) {
            (OutputPaneVisibility::Visible, PaneId::Lints | PaneId::CiRuns) => {
                self.set_focus_to_pane(PaneId::Output);
            },
            (OutputPaneVisibility::Hidden, PaneId::Output) => {
                self.set_focus_to_pane(PaneId::Targets);
            },
            _ => {},
        }
    }

    /// Whether the Output pane occupies the bottom row this frame.
    ///
    /// Derived from the same [`OutputPresentation`] the renderer draws, so
    /// visibility, tabbability, focus, and what is on screen cannot disagree.
    pub(super) fn output_pane_visibility(&self) -> OutputPaneVisibility {
        self.output_presentation().pane_visibility()
    }

    /// Whether a copy gesture has captured output to read.
    pub(super) fn output_copy_availability(&self) -> OutputCopyAvailability {
        self.output_presentation().copy_availability()
    }

    /// The clipboard payload for whatever the Output cursor is on.
    pub(super) fn copy_output_selection(&self) -> CopySelectionResult {
        self.panes
            .output
            .copy_payload(self.output_presentation().captured_lines())
    }

    /// Split-borrow accessor for the Output navigation path.
    ///
    /// [`Self::output_presentation`] borrows `&self.inflight`, so a
    /// motion cannot take `&mut self.panes.output` while holding it. Same
    /// division of the struct [`Self::split_for_render`] makes, for the same
    /// reason.
    pub(super) fn split_output_for_navigation(&mut self) -> OutputNavigationBorrows<'_> {
        let Self {
            panes, inflight, ..
        } = self;
        let output_presentation = OutputPresentation::derive(
            inflight.owned_run().output_state(),
            inflight.owned_run().running_label(),
        );
        OutputNavigationBorrows {
            output: &mut panes.output,
            output_presentation,
        }
    }

    /// What the Output pane shows, from the two inputs the renderer takes.
    fn output_presentation(&self) -> OutputPresentation<'_> {
        OutputPresentation::derive(
            self.inflight.owned_run().output_state(),
            self.inflight.owned_run().running_label(),
        )
    }

    pub(super) fn base_focus(&self) -> PaneId {
        if self.overlays.is_finder_open() && self.focus_is(PaneId::Finder) {
            return self
                .overlays
                .finder_return()
                .map_or(PaneId::ProjectList, Self::pane_id_for_focus);
        }
        self.focused_pane_id()
    }

    pub(super) fn pane_focus_state(&self, pane: PaneId) -> PaneFocusState {
        if self.focus_is(pane) {
            return PaneFocusState::Active;
        }
        AppPaneId::from_legacy(pane).map_or(PaneFocusState::Inactive, |id| {
            if self.visited_panes.contains(&id) {
                PaneFocusState::Remembered
            } else {
                PaneFocusState::Inactive
            }
        })
    }

    pub(super) fn set_focus_to_pane(&mut self, pane: PaneId) {
        match AppPaneId::from_legacy(pane) {
            Some(id) => self.set_focus(FocusedPane::App(id)),
            None if pane == PaneId::Toasts => {
                self.set_focus(FocusedPane::Framework(FrameworkFocusId::Toasts));
            },
            None => {},
        }
    }

    const fn pane_id_for_focus(focus: FocusedPane<AppPaneId>) -> PaneId {
        match focus {
            FocusedPane::App(id) => id.to_legacy(),
            FocusedPane::Framework(FrameworkFocusId::Toasts) => PaneId::Toasts,
        }
    }

    /// Whether `pane` is reachable via Tab/Shift-Tab in the current
    /// app state. Reads Selection (cursor → project), Scan (project
    /// data), Panes (pane content), Inflight (example output).
    pub(super) fn is_pane_tabbable(&self, pane: PaneId) -> bool {
        if pane != PaneId::Toasts
            && matches!(
                panes::PaneVisibility::in_layout(&self.panes.tiled_layout, pane),
                panes::PaneVisibility::Hidden
            )
        {
            return false;
        }
        match panes::behavior(pane) {
            PaneBehavior::ProjectList | PaneBehavior::Cpu => true,
            PaneBehavior::DetailFields => match pane {
                PaneId::Package => self.project_list.selected_project_path().is_some(),
                PaneId::Lang => self
                    .project_list
                    .selected_project_path()
                    .is_some_and(|path| {
                        (match self.project_list.at_path(path) {
                            Found(p) if p.visibility == Visibility::Visible => {
                                match &p.language_stats {
                                    ProjectLanguageScan::AwaitingResult => None,
                                    ProjectLanguageScan::Collected(stats) => Some(stats),
                                }
                            },
                            Found(_) | UnknownPath | StaleRoute => None,
                        })
                        .is_some_and(|ls| !ls.entries.is_empty())
                    }),
                PaneId::Git => self.panes.git.content().is_some_and(|g| {
                    !matches!(
                        g.checkout,
                        panes::GitCheckout::AwaitingProbe | panes::GitCheckout::NotRepository
                    ) || !g.remotes.listed().is_empty()
                        || !g.worktrees.is_empty()
                }),
                _ => false,
            },
            PaneBehavior::DetailTargets => {
                self.panes.targets.has_available_targets(&self.project_list)
            },
            PaneBehavior::Lints => {
                matches!(self.output_pane_visibility(), OutputPaneVisibility::Hidden)
                    && self.lint.content().is_some_and(panes::LintsData::has_runs)
            },
            PaneBehavior::CiRuns => {
                matches!(self.output_pane_visibility(), OutputPaneVisibility::Hidden)
                    && self.ci.content().is_some_and(panes::CiData::has_runs)
            },
            PaneBehavior::Output => {
                matches!(self.output_pane_visibility(), OutputPaneVisibility::Visible)
            },
            PaneBehavior::Toasts => !self.framework.toasts.active_now().is_empty(),
            PaneBehavior::Overlay => false,
        }
    }

    /// All currently-tabbable panes, in tab order.
    pub(super) fn tabbable_panes(&self) -> Vec<PaneId> {
        panes::tab_order(match self.output_pane_visibility() {
            OutputPaneVisibility::Hidden => BottomRow::Diagnostics,
            OutputPaneVisibility::Visible => BottomRow::Output,
        })
        .into_iter()
        .filter(|pane| self.is_pane_tabbable(*pane))
        .chain(
            self.is_pane_tabbable(PaneId::Toasts)
                .then_some(PaneId::Toasts),
        )
        .collect()
    }

    pub(super) fn reset_project_panes(&mut self) {
        self.panes.package.viewport.home();
        self.panes.git.viewport.home();
        self.panes.targets.viewport.home();
        self.ci.viewport.home();
        self.lint.viewport.home();
        self.framework.toasts.viewport.home();
        self.visited_panes.remove(&AppPaneId::Package);
        self.visited_panes.remove(&AppPaneId::Git);
        self.visited_panes.remove(&AppPaneId::Targets);
        self.visited_panes.remove(&AppPaneId::CiRuns);
    }

    pub fn sync_selected_project(&mut self) {
        self.ensure_visible_rows_cached();
        let current = self
            .project_list
            .selected_project_path()
            .map(AbsolutePath::from);
        if self
            .project_list
            .paths
            .collapsed_anchor
            .as_ref()
            .is_some_and(|anchor| current.as_ref() != Some(anchor))
        {
            self.project_list.paths.collapsed_selected = None;
            self.project_list.paths.collapsed_anchor = None;
        }
        if self.project_list.paths.selected_project == current {
            return;
        }

        match current.clone() {
            Some(selected_project_path) => {
                self.project_list.select_project_path(selected_project_path);
            },
            None => {
                self.project_list.clear_selected_project();
            },
        }
        self.reset_project_panes();

        let panes = self.tabbable_panes();
        if !panes.contains(&self.base_focus()) {
            self.set_focus_to_pane(PaneId::ProjectList);
        }

        if let Some(return_target) = self.overlays.finder_return()
            && !panes.contains(&Self::pane_id_for_focus(return_target))
        {
            self.overlays
                .set_finder_return(FocusedPane::App(AppPaneId::ProjectList));
        }

        if current.is_some() {
            self.scan.bump_generation();
            self.maybe_priority_fetch();
        }
    }

    /// Insert `name` into the live crates.io fetch tracker. Drives the
    /// "Fetching crates.io info" running toast — single toast that grows
    /// as fetches enqueue and finishes when the tracker drains. Mirrors
    /// the GitHub repo-fetch lifecycle.
    fn handle_crates_io_fetch_queued(&mut self, name: String) {
        let now = Instant::now();
        // While startup.is_collecting, startup.crates_io.expected gains name and seen loses it,
        // including submodule/priority/recovery requests outside the initial plan. This prevents
        // done while a refetch is active; after panel closure sync_running_crates_io_toast owns the
        // standalone toast. This matches handle_repo_fetch_queued.
        if self.startup.is_collecting() {
            self.startup.crates_io.expected.insert(name.clone());
            self.startup.crates_io.seen.remove(&name);
            // Reopening `startup.crates_io.lifecycle` invalidates any earlier completion because
            // `name` is now expected but unseen.
            self.startup.crates_io.lifecycle.reopen();
        } else if let Some(scan_complete_at) = self.startup.scan_complete_at {
            // sync_running_crates_io_toast owns the standalone toast after startup;
            // since_scan_complete_ms distinguishes a recovery refetch leak just after handoff from
            // later user/file-change fetches.
            tracing::trace!(
                target: PERF_LOG_TARGET,
                crate_name = %name,
                since_scan_complete_ms =
                    tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
                "crates_io_steady_state_fetch_queued"
            );
        }
        self.net.crates_io_running_mut().insert(name, now);
        self.sync_running_crates_io_toast();
    }

    /// Remove `name` from the live tracker; the toast finishes when
    /// the tracker drains. Also advances the startup panel's crates.io row
    /// (`seen` marked here, denominator seeded upfront at startup).
    fn handle_crates_io_fetch_complete(&mut self, name: &str) {
        self.net.crates_io_running_mut().remove(name);
        self.startup.crates_io.seen.insert(name.to_string());
        // `handle_crates_io_fetch_complete` stamps `crates_io_checked_at` for startup, watcher
        // discovery and priority fetches. Otherwise `refresh_crates_io_if_due` would query a minute
        // after startup rather than an hour after the name's last query.
        self.crates_io_checked_at
            .insert(name.to_string(), Instant::now());
        self.maybe_log_startup_phase_completions();
        self.sync_running_crates_io_toast();
    }

    /// A background refresh found a crate published at a version other than
    /// the one on display. The new version is already applied by the
    /// accompanying `BackgroundMsg::CratesIoVersion` messages; this raises
    /// the persistent toast using either the crate name or its configured
    /// release-group label.
    fn handle_crates_io_new_release(
        &mut self,
        display_name: &str,
        previous_version: &str,
        version: &str,
    ) {
        self.framework.toasts.push(
            CRATES_IO_NEW_RELEASE_TITLE,
            format!("{display_name} {previous_version} → {version}"),
        );
    }

    /// Dispatch the per-service "refetch rows that didn't land during
    /// the outage" pass. Called from [`App::apply_recovery_outcome`]
    /// on every reachable transition (silent grace window or
    /// user-visible recovery), so background fetches that failed
    /// during the outage are retried without waiting for an
    /// unrelated trigger.
    fn refetch_missing_after_recovery(&mut self, service_kind: ServiceKind) {
        match service_kind {
            ServiceKind::CratesIo => self.refetch_missing_crates_io_targets(),
            ServiceKind::GitHub => self.refetch_missing_github_repos(),
        }
    }
    /// Remove cached GitHub entries with unavailable repository metadata.
    /// Call [`App::spawn_repo_fetch_for_git_info`] for each leaf with a parseable URL.
    /// Requests in progress and cache hits prevent duplicate network requests.
    fn refetch_missing_github_repos(&mut self) {
        self.invalidate_failed_github_cache_entries();
        let leaves = self.collect_leaves_with_repo_urls();
        for (path, url) in leaves {
            self.spawn_repo_fetch_for_git_info(&path, &url);
        }
    }
    /// Remove entries that have no repository metadata snapshot.
    /// Entries with metadata remain available for the next fetch.
    fn invalidate_failed_github_cache_entries(&self) {
        let to_invalidate: Vec<OwnerRepo> = match self.net.github.fetch_cache.lock() {
            Ok(cache) => cache
                .iter()
                .filter(|(_, cached_repo_data)| {
                    matches!(cached_repo_data.meta, RepoMetadataAvailability::Unavailable)
                })
                .map(|(owner_repo, _)| owner_repo.clone())
                .collect(),
            Err(_) => return,
        };
        for owner_repo in &to_invalidate {
            scan::invalidate_cached_repo_data(&self.net.github.fetch_cache, owner_repo);
        }
    }
    /// Collect `(path, url)` pairs for every leaf in the tree that
    /// resolves to a parseable GitHub repo. Deduped by `OwnerRepo` so
    /// linked worktrees on the same repo don't enqueue redundant
    /// fetches — the per-spawn dedup would catch them, but skipping
    /// the work earlier saves a few clones.
    fn collect_leaves_with_repo_urls(&self) -> Vec<(PathBuf, String)> {
        let mut seen: HashSet<OwnerRepo> = HashSet::new();
        let mut out: Vec<(PathBuf, String)> = Vec::new();
        self.project_list.for_each_leaf_path(|path, _| {
            let Some(url) = self.project_list.fetch_url_for(path) else {
                return;
            };
            let Some(owner_repo) = project::parse_owner_repo(&url) else {
                return;
            };
            if seen.insert(owner_repo) {
                out.push((path.to_path_buf(), url));
            }
        });
        out
    }

    #[cfg(test)]
    pub fn apply_tree_build(&mut self, projects: ProjectList) {
        let selected_path = self
            .project_list
            .selected_project_path()
            .map(AbsolutePath::from)
            .or_else(|| self.project_list.paths.last_selected.clone());
        let expanded = self.project_list.export_expanded();
        self.mutate_tree()
            .projects
            .replace_roots_from(projects, ReplacementExpansion::RestoreSavedTargets);
        self.restore_expanded(&expanded);
        self.prune_inactive_project_state(&[]);
        self.register_lint_for_root_items();
        self.refresh_lint_runs_from_disk();
        self.scan.bump_generation();

        self.restore_selection(selected_path.as_deref());
        self.sync_selected_project();
    }

    fn restore_expanded(&mut self, expanded: &[ExpandTarget]) {
        self.project_list.expanded.reset();
        self.project_list.apply_expanded(expanded);
        self.rebuild_visible_rows_now();
    }

    fn restore_selection(&mut self, path: Option<&Path>) {
        self.project_list.set_cursor(0);
        if let Some(path) = path {
            self.project_list
                .select_project_in_tree(path, bool::from(self.config.include_non_rust()));
        }
    }

    fn rebuild_visible_rows_now(&mut self) {
        let include_non_rust = bool::from(self.config.include_non_rust());
        self.project_list.recompute_visibility(include_non_rust);
    }

    fn prepare_rescan(&mut self) {
        // Keep selection and expansion identities across root reordering.
        let preserved_expanded = self.project_list.export_expanded();
        let selected_path = self.project_list.paths.last_selected.clone();
        // `scan.manifest_metadata` survives row replacement. Rediscovered manifests
        // retain their last diagnostic until an accepted metadata reply replaces it.
        self.mutate_tree().projects.clear();
        self.ci.fetch_tracker.clear();
        self.ci.clear_display_modes();
        self.clear_all_lint_state();
        self.lint.set_cache_usage(CacheUsage::default());
        self.net.clear_for_tree_change();
        // `enter_startup_owned_network_stage` finishes live standalone GitHub and crates.io task
        // toasts and restores startup ownership before `startup.reset()` reopens the consolidated
        // panel, so fetches during rescan cannot create standalone network toasts.
        self.enter_startup_owned_network_stage();
        self.scan.discovery_shimmers_mut().clear();
        self.scan.state.phase = ScanPhase::Running;
        self.scan.state.started_at = Instant::now();
        self.scan.state.run_count += 1;
        self.retire_startup_toast();
        self.startup.reset();
        tracing::trace!(
            target: PERF_LOG_TARGET,
            kind = "rescan",
            run = self.scan.state.run_count,
            "scan_start"
        );
        self.scan.reset_priority_fetch_history();
        self.set_focus_to_pane(PaneId::ProjectList);
        let _ = self.overlays.take_finder_return();
        self.overlays.close_settings();
        self.overlays.close_finder();
        self.reset_project_panes();
        self.project_list.clear_selected_project();
        self.inflight.clear_pending_ci_fetch();
        self.restore_expanded(&preserved_expanded);
        self.project_list.paths.pending_expanded = preserved_expanded;
        self.restore_selection(selected_path.as_deref());
        self.panes.project_list.viewport.set_scroll_offset(0);
        self.scan.bump_generation();
    }

    pub(in crate::tui) fn rescan(&mut self) {
        self.prepare_rescan();
        let scan_dirs = scan::resolve_include_dirs(&self.config.current().tui.include_dirs);
        let scan_start = self
            .startup_services
            .spawn_streaming_scan(StreamingScanStartup {
                source_measurements: std::sync::Arc::clone(&self.scan.source_measurements),
                scan_dirs,
                inline_dirs: &self.config.current().tui.inline_dirs,
                exclude_dirs: self.config.exclude_dirs(),
                non_rust: self.config.include_non_rust(),
                client: self.net.http_client(),
                metadata_store: self.scan.metadata_store_handle(),
                metadata_refreshes: self.scan.metadata_refreshes.clone(),
            });
        let scan_effect = scan_start.effect;
        self.background
            .swap_background_channel(scan_start.sender, scan_start.receiver);
        self.respawn_watcher();
        let current_config = self.config.current().clone();
        self.refresh_lint_runtime_from_config(&current_config);
        if scan_effect == StartupEffect::Suppressed {
            self.handle_scan_result(Vec::new(), &[]);
        }
    }

    fn handle_lint_startup_status_msg(&mut self, path: &AbsolutePath, status: CachedLintStatus) {
        if let Some(lr) = self.project_list.lint_at_path_mut(path)
            && !matches!(lr.status(), LintStatus::Running(..))
        {
            lr.set_cached_status(status);
        }
        self.startup.lint_count.seen += 1;
        self.maybe_complete_startup_lint_cache();
    }
    fn maybe_complete_startup_lint_cache(&mut self) {
        let now = Instant::now();
        if !self.startup.lint_count.complete_once(now) {
            return;
        }
        // `App::maybe_complete_startup_lint_cache` calls `App::refresh_lint_cache_usage_from_disk`
        // exactly once after all startup lint statuses are collected. `self.startup.lint_count` is
        // internal cardinality (the cached-status load), not a panel row; the lint row tracks
        // `self.startup.lint_phase`. `App::maybe_complete_startup_ready` closes the panel, not
        // here.
        self.refresh_lint_cache_usage_from_disk();
        if let Some(scan_complete_at) = self.startup.scan_complete_at {
            tracing::trace!(
                target: PERF_LOG_TARGET,
                phase = "lint_startup_applied",
                since_scan_complete_ms =
                    tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
                seen = self.startup.lint_count.seen,
                expected = self.startup.lint_count.expected.unwrap_or(0),
                "startup_phase_complete"
            );
        }
        self.maybe_log_startup_phase_completions();
    }
    fn handle_lint_status_msg(&mut self, path: &Path, status: LintStatus, origin: LintRunOrigin) {
        let status_kind = status.kind();
        let Some(owner_absolute_path) = self.project_list.lint_owner_path(path) else {
            tracing::warn!(
                path = %path.display(),
                status = ?status_kind,
                origin = ?origin,
                "lint_status_dropped_no_owner"
            );
            if !matches!(status_kind, LintStatusKind::Running(_)) {
                self.lint.clear_running_path(path);
            }
            self.sync_running_lint_toast();
            return;
        };
        let owner_abs = owner_absolute_path;
        // Include `LintStatus::Waiting` in `status_is_terminal`, so
        // `App::reload_lint_history` replaces the deferred run's `lint::LintRunStatus::Running`
        // history entry with its restored prior result.
        let status_is_terminal = matches!(
            status,
            LintStatus::Passed(_)
                | LintStatus::Failed(_)
                | LintStatus::EnvUnavailable(_)
                | LintStatus::Stale
                | LintStatus::Waiting
                | LintStatus::NoLog
        );
        let eligible = lint::project_is_eligible(
            &self.config.current().lint,
            &owner_abs.as_path().to_string_lossy(),
            owner_abs.as_path(),
            true,
        );
        let applied_to_model = self
            .project_list
            .lint_at_path_mut(owner_abs.as_path())
            .is_some_and(|lr| {
                lr.set_status(status);
                true
            });
        if status_is_terminal {
            self.reload_lint_history(owner_abs.as_path());
        }
        if applied_to_model {
            self.scan.bump_generation();
            self.lint
                .apply_lint_status(owner_abs.clone(), status_kind, origin);
        } else {
            if !matches!(status_kind, LintStatusKind::Running(_)) {
                self.lint.clear_running_path(owner_abs.as_path());
            }
            tracing::warn!(
                path = %path.display(),
                owner = %owner_abs,
                status = ?status_kind,
                origin = ?origin,
                eligible,
                "lint_status_owner_missing_model_slot"
            );
        }
        self.sync_running_lint_toast();
        tracing::trace!(
            target: PERF_LOG_TARGET,
            path = %path.display(),
            owner = %owner_abs,
            status = ?status_kind,
            origin = ?origin,
            eligible,
            applied_to_model,
            running_lints = self.lint.running_toast_path_count(),
            generation = self.scan.generation(),
            "lint_status_applied"
        );
    }
    fn handle_lint_cache_pruned(&mut self, runs_evicted: usize, bytes_reclaimed: u64) {
        let noun = if runs_evicted == 1 { "run" } else { "runs" };
        self.show_timed_toast(
            "Lint cache",
            format!(
                "Evicted {runs_evicted} {noun}, reclaimed {}",
                crate::tui::render::format_bytes(bytes_reclaimed),
            ),
        );
        self.refresh_lint_cache_usage_from_disk();
    }

    /// Refresh the mounted-volume capacity for the roots represented in the
    /// project-pane summary without doing filesystem work on the render path.
    fn refresh_project_storage(&mut self) {
        self.storage_refresh_at = Instant::now();
        #[cfg(test)]
        if matches!(
            self.startup_services.background_query_source(),
            crate::tui::startup_services::BackgroundQuerySource::QueuedReplies
        ) {
            return;
        }
        let paths = self.project_list.visible_project_storage_paths();
        let sender = self.background.background_sender();
        let handle = self.net.http_client().handle;
        handle.spawn(async move {
            let paths_for_probe = paths.clone();
            let storage =
                tokio::task::spawn_blocking(move || scan::project_storage(&paths_for_probe))
                    .await
                    .unwrap_or_default();
            let _ = sender.send(BackgroundMsg::ProjectStorage { paths, storage });
        });
    }

    /// Refresh free capacity periodically so non-project disk activity is
    /// reflected even when no watched path changes.
    fn refresh_project_storage_if_due(&mut self, now: Instant) {
        if Self::project_storage_refresh_due(self.storage_refresh_at, now) {
            self.refresh_project_storage();
        }
    }

    fn project_storage_refresh_due(last_refresh: Instant, now: Instant) -> bool {
        now.saturating_duration_since(last_refresh)
            >= Duration::from_secs(PROJECT_STORAGE_REFRESH_SECS)
    }

    fn set_project_storage(&mut self, paths: &[AbsolutePath], storage: ProjectStorage) {
        self.project_list.set_project_storage(paths, storage);
    }

    fn handle_disk_usage(&mut self, path: &Path, bytes: u64) { self.apply_disk_usage(path, bytes); }
    fn handle_disk_usage_batch(&mut self, entries: Vec<(AbsolutePath, DirSizes)>) {
        for (path, sizes) in entries {
            self.apply_disk_usage_breakdown(path.as_path(), sizes);
        }
    }
    /// Store the total and its parts from the same measurement.
    fn apply_disk_usage_breakdown(&mut self, path: &Path, sizes: DirSizes) {
        self.apply_disk_usage(path, sizes.total);
        if let Found(project) = self.project_list.at_path_mut(path) {
            project.disk.update_breakdown(
                sizes.total,
                sizes.in_project_target,
                sizes.in_project_non_target,
            );
        }
    }
    fn apply_disk_usage(&mut self, path: &Path, bytes: u64) {
        // Update the measurement and visibility for this path.
        // Refresh lint registration when visibility changes.
        let mut lint_runtime_changed = false;
        match self.project_list.at_path_mut(path) {
            Found(project) => {
                project.disk.update_total(path, bytes);
                // Periodic probes also include dismissed roots. Their result must
                // not undo the user's explicit dismissal of a deleted project.
                if project.visibility == Dismissed {
                    return;
                }
                if bytes == 0 && !path.exists() && project.visibility != Deleted {
                    project.visibility = Deleted;
                    lint_runtime_changed = true;
                } else if bytes > 0 && project.visibility != Visible {
                    project.visibility = Visible;
                    lint_runtime_changed = true;
                }
            },
            UnknownPath | StaleRoute => {},
        }
        if lint_runtime_changed {
            if let Some(runtime) = self.lint.runtime()
                && bytes == 0
            {
                runtime.unregister_project(AbsolutePath::from(path));
            }
            if bytes > 0 {
                self.register_lint_for_path(path);
            }
        }
    }
    fn handle_disk_usage_msg(&mut self, path: &Path, bytes: u64) {
        self.startup.disk.seen.insert(AbsolutePath::from(path));
        self.handle_disk_usage(path, bytes);
        self.refresh_project_storage();
        self.maybe_log_startup_phase_completions();
    }
    fn handle_disk_usage_batch_msg(
        &mut self,
        root_path: &AbsolutePath,
        entries: Vec<(AbsolutePath, DirSizes)>,
    ) {
        // Dispatch compares the applied bytes, breakdown and visibility for
        // each path. An unchanged poll must retain both row and detail caches.
        // Insert root_path and each entries path into startup.disk.seen: group_disk_usage_trees
        // groups flat disk_entries under shallow ancestors while ProjectList::iter follows
        // build_tree workspaces/worktree groups, so root-only marking could leave expected paths
        // permanently pending; untracked keys are harmless.
        self.startup.disk.seen.insert(root_path.clone());
        for (path, sizes) in &entries {
            if path != root_path {
                self.startup.disk.seen.insert(path.clone());
            }
            if let Some(mtime) = sizes.max_source_mtime {
                self.startup.source_mtimes.insert(path.clone(), mtime);
            }
        }
        self.handle_disk_usage_batch(entries);
        self.refresh_project_storage();
        self.maybe_log_startup_phase_completions();
    }

    fn selected_is_expandable(&self) -> bool {
        let selected = self.project_list.cursor();
        self.visible_rows()
            .get(selected)
            .copied()
            .and_then(|row| self.project_list.expand_key_for_row(row))
            .is_some()
    }

    pub(in crate::tui) fn expand(&mut self) -> bool {
        if !self.selected_is_expandable() {
            return false;
        }
        let selected = self.project_list.cursor();
        let Some(row) = self.visible_rows().get(selected).copied() else {
            return false;
        };
        let Some(key) = self.project_list.expand_key_for_row(row) else {
            return false;
        };
        self.project_list.expanded.expand(key, 0) == ExpansionChange::Changed
    }

    pub(in crate::tui) fn record_selection_choice(&mut self) {
        self.ensure_visible_rows_cached();
        if let Some(path) = self.project_list.selected_project_path()
            && self.project_list.paths.last_selected.as_deref() != Some(path)
        {
            self.project_list.paths.last_selected = Some(path.into());
            self.project_list.mark_sync_changed();
        }
    }

    /// Returns the `RootItem` when a root row is selected.
    pub(in crate::tui) fn selected_item(&self) -> SelectedRootItem<'_> {
        match self.project_list.selected_row() {
            Some(VisibleRow::Root { node_index }) => self
                .project_list
                .get(node_index)
                .map_or(SelectedRootItem::Unavailable, |entry| {
                    SelectedRootItem::Root(&entry.root_item)
                }),
            Some(_) | None => SelectedRootItem::Unavailable,
        }
    }

    /// Resolve the display path of the currently selected row using `project_list_items`.
    fn selected_display_path(&self) -> ProjectListRowDisplayPathResolution {
        let rows = self.visible_rows();
        let selected = self.project_list.cursor();
        rows.get(selected)
            .map_or(ProjectListRowDisplayPathResolution::Unavailable, |row| {
                self.project_list.display_path_for_row(*row)
            })
    }

    /// Build per-pane data for the currently selected row, resolving through
    /// the `project_list_items` hierarchy.
    fn build_selected_pane_data(&self, row: VisibleRow) -> SelectedPaneData {
        match row {
            // Group headers show the parent project's detail.
            VisibleRow::Root { node_index } | VisibleRow::GroupHeader { node_index, .. } => {
                let Some(item) = self.project_list.get(node_index) else {
                    return SelectedPaneData::Unavailable;
                };
                SelectedPaneData::Available(Box::new(panes::build_pane_data(self, item)))
            },
            VisibleRow::Member {
                node_index,
                group_index,
                member_index,
            } => {
                let Some(item) = self.project_list.get(node_index) else {
                    return SelectedPaneData::Unavailable;
                };
                let RootMemberSelection::Selected(pkg) =
                    item.resolve_member(group_index, member_index)
                else {
                    return SelectedPaneData::Unavailable;
                };
                SelectedPaneData::Available(Box::new(panes::build_pane_data_for_member(self, pkg)))
            },
            VisibleRow::MemberVendored {
                node_index,
                group_index,
                member_index,
                vendored_index,
            } => self.build_member_vendored_detail(
                node_index,
                group_index,
                member_index,
                vendored_index,
            ),
            VisibleRow::Vendored {
                node_index,
                vendored_index,
            } => {
                let Some(item) = self.project_list.get(node_index) else {
                    return SelectedPaneData::Unavailable;
                };
                let RootVendoredSelection::Selected(vendored) =
                    item.resolve_vendored(vendored_index)
                else {
                    return SelectedPaneData::Unavailable;
                };
                SelectedPaneData::Available(Box::new(panes::build_pane_data_for_vendored(
                    self, vendored,
                )))
            },
            VisibleRow::WorktreeEntry {
                node_index,
                worktree_index,
            }
            | VisibleRow::WorktreeGroupHeader {
                node_index,
                worktree_index,
                ..
            } => {
                let Some(item) = self.project_list.get(node_index) else {
                    return SelectedPaneData::Unavailable;
                };
                self.build_worktree_detail(item, worktree_index)
            },
            VisibleRow::WorktreeMember {
                node_index,
                worktree_index,
                group_index,
                member_index,
            } => self.build_worktree_member_detail(
                node_index,
                worktree_index,
                group_index,
                member_index,
            ),
            VisibleRow::WorktreeMemberVendored {
                node_index,
                worktree_index,
                group_index,
                member_index,
                vendored_index,
            } => self.build_worktree_member_vendored_detail(
                node_index,
                worktree_index,
                group_index,
                member_index,
                vendored_index,
            ),
            VisibleRow::WorktreeVendored {
                node_index,
                worktree_index,
                vendored_index,
            } => self.build_worktree_vendored_detail(node_index, worktree_index, vendored_index),
            VisibleRow::Submodule {
                node_index,
                submodule_index,
            } => self.build_submodule_detail(node_index, submodule_index),
        }
    }

    fn build_submodule_detail(
        &self,
        node_index: usize,
        submodule_index: usize,
    ) -> SelectedPaneData {
        let Some(item) = self.project_list.get(node_index) else {
            return SelectedPaneData::Unavailable;
        };
        let Some(submodule) = item.submodules().get(submodule_index) else {
            return SelectedPaneData::Unavailable;
        };
        SelectedPaneData::Available(Box::new(panes::build_pane_data_for_submodule(
            self, submodule,
        )))
    }

    fn build_member_vendored_detail(
        &self,
        node_index: usize,
        group_index: usize,
        member_index: usize,
        vendored_index: usize,
    ) -> SelectedPaneData {
        let Some(item) = self.project_list.get(node_index) else {
            return SelectedPaneData::Unavailable;
        };
        let RootVendoredSelection::Selected(vendored) =
            item.resolve_member_vendored(group_index, member_index, vendored_index)
        else {
            return SelectedPaneData::Unavailable;
        };
        SelectedPaneData::Available(Box::new(panes::build_pane_data_for_vendored(
            self, vendored,
        )))
    }

    /// Build pane data for a worktree entry (a linked workspace or package).
    fn build_worktree_detail(&self, item: &RootItem, worktree_index: usize) -> SelectedPaneData {
        match item {
            RootItem::Worktrees(group) => match group.entry(worktree_index) {
                WorktreeEntryLookup::Found(RustProject::Workspace(ws)) => {
                    let display_path = ws.display_path();
                    SelectedPaneData::Available(Box::new(panes::build_pane_data_for_workspace_ref(
                        self,
                        ws,
                        display_path.as_str(),
                    )))
                },
                WorktreeEntryLookup::Found(RustProject::Package(pkg)) => {
                    SelectedPaneData::Available(Box::new(panes::build_pane_data_for_member(
                        self, pkg,
                    )))
                },
                WorktreeEntryLookup::IndexOutOfRange => SelectedPaneData::Unavailable,
            },
            _ => SelectedPaneData::Unavailable,
        }
    }

    fn build_worktree_member_detail(
        &self,
        node_index: usize,
        worktree_index: usize,
        group_index: usize,
        member_index: usize,
    ) -> SelectedPaneData {
        let Some(item) = self.project_list.get(node_index) else {
            return SelectedPaneData::Unavailable;
        };
        let RootItem::Worktrees(worktree_group) = &**item else {
            return SelectedPaneData::Unavailable;
        };
        let WorktreeMemberLookup::Found(pkg) =
            worktree_group.member_ref(worktree_index, group_index, member_index)
        else {
            return SelectedPaneData::Unavailable;
        };
        SelectedPaneData::Available(Box::new(panes::build_pane_data_for_member(self, pkg)))
    }

    fn build_worktree_member_vendored_detail(
        &self,
        node_index: usize,
        worktree_index: usize,
        group_index: usize,
        member_index: usize,
        vendored_index: usize,
    ) -> SelectedPaneData {
        let Some(item) = self.project_list.get(node_index) else {
            return SelectedPaneData::Unavailable;
        };
        let RootItem::Worktrees(worktree_group) = &**item else {
            return SelectedPaneData::Unavailable;
        };
        let WorktreeMemberVendoredLookup::Found(vendored) = worktree_group.member_vendored_ref(
            worktree_index,
            group_index,
            member_index,
            vendored_index,
        ) else {
            return SelectedPaneData::Unavailable;
        };
        SelectedPaneData::Available(Box::new(panes::build_pane_data_for_vendored(
            self, vendored,
        )))
    }

    fn build_worktree_vendored_detail(
        &self,
        node_index: usize,
        worktree_index: usize,
        vendored_index: usize,
    ) -> SelectedPaneData {
        let Some(item) = self.project_list.get(node_index) else {
            return SelectedPaneData::Unavailable;
        };
        let RootItem::Worktrees(worktree_group) = &**item else {
            return SelectedPaneData::Unavailable;
        };
        let WorktreeVendoredLookup::Found(vendored) =
            worktree_group.vendored_ref(worktree_index, vendored_index)
        else {
            return SelectedPaneData::Unavailable;
        };
        SelectedPaneData::Available(Box::new(panes::build_pane_data_for_vendored(
            self, vendored,
        )))
    }

    fn detail_path_is_affected(&self, path: &Path) -> bool {
        let Some(selected_path) = self.project_list.selected_project_path() else {
            return false;
        };
        if selected_path == path {
            return true;
        }
        if self.selected_worktree_group_contains(path) {
            return true;
        }
        // `project_list.lint_at_path` resolves `selected_path` and `path` to `LintRuns`;
        // `std::ptr::eq` includes shared workspace-owner rows without widening unrelated watcher
        // invalidations.
        self.project_list
            .lint_at_path(selected_path)
            .zip(self.project_list.lint_at_path(path))
            .is_some_and(|(a, b)| std::ptr::eq(a, b))
    }

    fn selected_worktree_group_contains(&self, path: &Path) -> bool {
        let Some(VisibleRow::Root { node_index }) = self.project_list.selected_row() else {
            return false;
        };
        let Some(entry) = self.project_list.get(node_index) else {
            return false;
        };
        let RootItem::Worktrees(group) = &entry.root_item else {
            return false;
        };
        group
            .iter_paths()
            .any(|group_path| group_path.as_path() == path)
    }

    /// The selected project paired with the crates.io name to query for it.
    /// Both come from the project list at one path. The detail pane is not
    /// a source here: it keeps rendering the previously selected row until
    /// the next draw, and this runs from the background poll on a tree
    /// rebuild, so a pane-sourced name queries one crate and stores its
    /// version on another crate's row.
    fn priority_fetch_target(&self) -> PriorityFetchSelection {
        self.project_list.selected_project_path().map_or(
            PriorityFetchSelection::NoProject,
            |path| {
                PriorityFetchSelection::Selected(
                    self.collect_crates_io_fetch_plan()
                        .priority_target(path.into()),
                )
            },
        )
    }

    /// Spawn a priority fetch for the selected project if it hasn't been loaded yet.
    pub(in crate::tui) fn maybe_priority_fetch(&mut self) {
        let target = match self.priority_fetch_target() {
            PriorityFetchSelection::NoProject => return,
            PriorityFetchSelection::Selected(target) => target,
        };
        let abs_key = target.path;
        let display_path = match self.selected_display_path() {
            ProjectListRowDisplayPathResolution::Resolved(display_path) => display_path,
            ProjectListRowDisplayPathResolution::Unavailable => abs_key.display_path(),
        };
        if match self.project_list.at_path(abs_key.as_path()) {
            Found(p) => p.disk.total().is_none(),
            UnknownPath | StaleRoute => true,
        } && self.scan.priority_fetch_path() != PriorityFetchHistory::LastRequested(&abs_key)
        {
            let effect = self.startup_services.priority_detail_fetch_effect();
            self.startup_services.record_priority_detail_fetch(effect);
            if effect == StartupEffect::Suppressed {
                return;
            }
            let abs_str = abs_key.as_path().display().to_string();
            self.scan.record_priority_fetch(abs_key);
            let crates_io_name = match &target.crates_io_query {
                PriorityCratesIoQuery::Skip => None,
                PriorityCratesIoQuery::Fetch(name) => Some(name),
            };
            terminal::spawn_priority_fetch(self, display_path.as_str(), &abs_str, crates_io_name);
        }
    }

    fn begin_startup_phase_tracker(&mut self, lint_registered: usize) {
        let plan_effects = StartupPlanEffects::from_startup_services(&self.startup_services);
        let crates_io_plan = match plan_effects.project_details {
            StartupEffect::Real => self.collect_crates_io_fetch_plan(),
            StartupEffect::Suppressed => CratesIoFetchPlan::default(),
        };
        let startup_plan =
            self.build_startup_plan(lint_registered, crates_io_plan.names(), plan_effects);
        self.initialize_startup_phase_tracker_with_plan(&startup_plan);
        // When `lint_registered == 0` (runtime disabled or no eligible projects), no later message
        // increments `startup.lint_count.seen`; call `maybe_complete_startup_lint_cache`
        // after `initialize_startup_phase_tracker_with_plan`, so readiness follows
        // declaration of all startup obligations.
        if lint_registered == 0 {
            self.maybe_complete_startup_lint_cache();
        }
        self.schedule_startup_project_details(crates_io_plan);
        self.schedule_git_first_commit_refreshes();
    }

    fn build_startup_plan(
        &self,
        lint_registered: usize,
        crates_io_expected: HashSet<String>,
        plan_effects: StartupPlanEffects,
    ) -> StartupPlan {
        let disk_expected = match plan_effects.streaming_scan {
            StartupEffect::Real => startup::initial_disk_roots(&self.project_list),
            StartupEffect::Suppressed => HashSet::new(),
        };
        let git_expected = match plan_effects.project_details {
            StartupEffect::Real => self
                .project_list
                .git_directories()
                .into_iter()
                .collect::<HashSet<_>>(),
            StartupEffect::Suppressed => HashSet::new(),
        };
        let git_seen = match plan_effects.project_details {
            StartupEffect::Real => self
                .project_list
                .iter()
                .filter(|entry| {
                    matches!(entry.root_item.git_info(), CheckoutDetection::Detected(_))
                })
                .filter_map(|entry| entry.root_item.git_directory().into_option())
                .collect::<HashSet<_>>(),
            StartupEffect::Suppressed => HashSet::new(),
        };
        let metadata_expected = match plan_effects.streaming_scan {
            StartupEffect::Real => startup::initial_metadata_roots(&self.project_list),
            StartupEffect::Suppressed => HashSet::new(),
        };
        let lint_history = match plan_effects.lint_history {
            StartupEffect::Real => self.lint_history_project_paths(),
            StartupEffect::Suppressed => HashSet::new(),
        };
        let mut detail_expected = HashSet::new();
        if plan_effects.project_details == StartupEffect::Real {
            self.project_list.for_each_leaf_path(|path, _| {
                detail_expected.insert(AbsolutePath::from(path));
            });
        }
        StartupPlan {
            disk_expected,
            git_expected,
            git_seen,
            metadata_expected,
            lint_history,
            lint_count_expected: lint_registered,
            crates_io_expected,
            detail_expected,
            github_running: match plan_effects.project_details {
                StartupEffect::Real => self.net.startup_github_running_repos(),
                StartupEffect::Suppressed => Vec::new(),
            },
            crates_io_running: match plan_effects.project_details {
                StartupEffect::Real => self.net.startup_crates_io_running_names(),
                StartupEffect::Suppressed => Vec::new(),
            },
        }
    }

    fn initialize_startup_phase_tracker_with_plan(&mut self, startup_plan: &StartupPlan) {
        self.reset_startup_phase_state(startup_plan);
        self.start_startup_toast();
        self.startup.log_phase_plan();
        self.maybe_log_startup_phase_completions();
    }

    #[cfg(test)]
    pub fn initialize_startup_phase_tracker(&mut self) {
        let crates_io_plan = self.collect_crates_io_fetch_plan();
        let mut startup_plan =
            self.build_startup_plan(0, crates_io_plan.names(), StartupPlanEffects::production());
        startup_plan.detail_expected.clear();
        self.initialize_startup_phase_tracker_with_plan(&startup_plan);
    }
    fn reset_startup_phase_state(&mut self, startup_plan: &StartupPlan) {
        self.retire_startup_toast();
        self.startup.reset();
        self.startup.scan_complete_at = Some(Instant::now());
        self.startup.toast = None;
        if let Some(planning) = self.startup.take_planning() {
            planning.install(&mut self.startup, startup_plan);
        }
    }
    fn retire_startup_toast(&mut self) {
        if let Some(toast) = self.startup.toast.take() {
            self.framework
                .toasts
                .start_colored_countdown(toast.id(), std::time::Duration::ZERO);
            self.prune_toasts();
        }
    }
    fn start_startup_toast(&mut self) {
        let now = Instant::now();
        // Call `stamp_first_seen(now)` for each startup row at panel creation to establish its
        // minimum-visible floor; `startup.repo` initially renders `ProgressState::Waiting`.
        self.startup.disk.stamp_first_seen(now);
        self.startup.git.stamp_first_seen(now);
        self.startup.repo.stamp_first_seen(now);
        self.startup.crates_io.stamp_first_seen(now);
        self.startup.metadata.stamp_first_seen(now);
        self.startup.lint_phase.stamp_first_seen(now);
        self.startup.languages.stamp_first_seen(now);
        self.startup.tests.stamp_first_seen(now);
        let toast_id =
            self.framework
                .toasts
                .push_colored_persistent("Startup", Vec::new(), Vec::new());
        self.startup.toast = Some(StartupToast::new(toast_id));
    }
    /// Build the panel's per-line text and matching per-line colors from the
    /// current phase states and the live in-flight network fetches.
    fn startup_panel_lines(&self, now: Instant, width: usize) -> (Vec<String>, Vec<Color>) {
        let github_detail = self.in_flight_github_label();
        let crates_io_detail = self.in_flight_crates_io_label();
        let rows = self
            .startup
            .startup_panel_rows(now, &github_detail, &crates_io_detail);
        startup_panel_body(&rows, width)
    }
    /// The GitHub repo fetch that has been in flight longest — the row's
    /// "currently working on" detail.
    fn in_flight_github_label(&self) -> StartupFetchDetail {
        self.net
            .github_running()
            .running
            .iter()
            .min_by_key(|(_, entry)| entry.started_at)
            .map_or(StartupFetchDetail::Idle, |(repo, _)| {
                StartupFetchDetail::InFlight(repo.to_string())
            })
    }
    /// The crates.io fetch in flight (one at a time) — the row's detail.
    fn in_flight_crates_io_label(&self) -> StartupFetchDetail {
        self.net
            .crates_io_running()
            .running
            .iter()
            .min_by_key(|(_, entry)| entry.started_at)
            .map_or(StartupFetchDetail::Idle, |(name, _)| {
                StartupFetchDetail::InFlight(name.clone())
            })
    }
    fn maybe_log_startup_phase_completions(&mut self) {
        let Some(scan_complete_at) = self.startup.scan_complete_at else {
            return;
        };
        let now = Instant::now();
        self.maybe_complete_startup_disk(now, scan_complete_at);
        self.maybe_complete_startup_git(now, scan_complete_at);
        self.maybe_complete_startup_repo(now, scan_complete_at);
        self.maybe_complete_startup_metadata(now, scan_complete_at);
        self.maybe_complete_startup_lint_history(now, scan_complete_at);
        // `startup.crates_io`, `startup.languages` and `startup.tests` need no special logging;
        // `complete_once(now)` records completion after every expected entry is seen, establishing
        // the minimum-visible floor.
        self.startup.crates_io.complete_once(now);
        self.startup.languages.complete_once(now);
        self.startup.tests.complete_once(now);
        self.startup.details_declared.complete_once(now);
        // Late work can complete timed-out phases during the countdown.
        // Only collecting startup can begin the readiness handoff.
        if !self.startup.is_collecting() {
            return;
        }
        self.maybe_complete_startup_ready(now, scan_complete_at);
    }

    /// Fit startup rows once after the current frame resolves its pane layout.
    pub(in crate::tui) fn refresh_startup_panel_for_layout(&mut self, bounds: Rect) {
        if self.startup.toast.is_none() {
            return;
        }
        let area = self.toast_area(bounds);
        let width = self.framework.toasts.body_width_for_area(area);
        self.refresh_startup_panel_at_width(width, Instant::now());
    }

    fn refresh_startup_panel_at_width(&mut self, width: usize, now: Instant) {
        let Some(mut toast) = self.startup.toast else {
            return;
        };
        let (lines, colors) = self.startup_panel_lines(now, width);
        self.startup.toast = if self
            .framework
            .toasts
            .update_colored(toast.id(), lines, colors)
        {
            toast.layout = StartupToastLayout::Drawn { width, at: now };
            Some(toast)
        } else {
            None
        };
    }

    fn refresh_startup_details_if_due(&mut self, now: Instant) {
        let Some(StartupToast {
            layout: StartupToastLayout::Drawn { width, at },
            ..
        }) = self.startup.toast
        else {
            return;
        };
        if self.startup.detail_visibility_changed(at, now) {
            self.refresh_startup_panel_at_width(width, now);
        }
    }
    /// Re-evaluate the panel each frame so the minimum-visible floor and
    /// the per-row timeout can close it even when no new `BackgroundMsg`
    /// arrives.
    pub(in crate::tui) fn tick_startup_panel(&mut self) {
        self.tick_startup_panel_at(Instant::now());
    }

    fn tick_startup_panel_at(&mut self, now: Instant) {
        if !self.startup.is_collecting() {
            return;
        }
        let Some(scan_complete_at) = self.startup.scan_complete_at else {
            return;
        };
        self.sweep_startup_timeouts(now);
        self.refresh_startup_details_if_due(now);
        self.maybe_complete_startup_ready(now, scan_complete_at);
    }
    /// Fail any phase that has been visible past `STARTUP_ROW_TIMEOUT`
    /// without completing — the backstop that guarantees startup always
    /// finishes. A newly-timed-out phase pops one warning toast.
    fn sweep_startup_timeouts(&mut self, now: Instant) {
        let timeout = STARTUP_ROW_TIMEOUT;
        let timed_out: [(bool, &'static str); 8] = [
            (
                self.startup.disk.time_out(now, timeout).is_some(),
                STARTUP_PHASE_DISK,
            ),
            (
                self.startup.git.time_out(now, timeout).is_some(),
                STARTUP_PHASE_GIT,
            ),
            (
                self.startup.repo.time_out(now, timeout).is_some(),
                STARTUP_PHASE_GITHUB,
            ),
            (
                self.startup.crates_io.time_out(now, timeout).is_some(),
                STARTUP_PHASE_CRATES_IO,
            ),
            (
                self.startup.metadata.time_out(now, timeout).is_some(),
                STARTUP_PHASE_METADATA,
            ),
            (
                self.startup.lint_phase.time_out(now, timeout).is_some(),
                STARTUP_PHASE_LINT,
            ),
            (
                self.startup.languages.time_out(now, timeout).is_some(),
                STARTUP_PHASE_LANGUAGES,
            ),
            (
                self.startup.tests.time_out(now, timeout).is_some(),
                STARTUP_PHASE_TESTS,
            ),
        ];
        for (newly_failed, label) in timed_out {
            if newly_failed {
                self.show_timed_warning_toast(
                    "Startup timed out",
                    format!("{label} did not finish in time"),
                );
            }
        }
    }
    /// Mark the repo row failed (rate-limited or unreachable GitHub) so the
    /// panel finishes without waiting out the timeout. No-op once startup
    /// has completed or the repo row is already terminal; the accompanying
    /// service-unavailable toast already names the reason.
    fn fail_startup_repo_phase(&mut self, reason: FailureReason) {
        if !self.startup.is_collecting() {
            return;
        }
        let repo = &mut self.startup.repo;
        if repo.is_terminal() || repo.expected.is_unknown() {
            return;
        }
        repo.lifecycle.fail(reason);
        self.maybe_log_startup_phase_completions();
    }
    /// Add counted language scan work to the startup row. The final stats still
    /// arrive as project-root batches; these counted tokens only make progress
    /// reflect long scans without flooding the main queue with one path per file.
    const fn mark_startup_languages_expected(&mut self, units: usize) {
        self.startup.languages.add_work_expected(units);
    }
    /// Mark the project-root language tokens from a `LanguageStatsBatch`.
    /// Runs alongside the `ProjectList` handler, which owns the actual stats.
    /// Each batch also completes the counted scan work that produced it.
    fn mark_startup_languages_seen(&mut self, entries: &[(AbsolutePath, LanguageStats)]) {
        self.startup.languages.add_work_seen(entries.len());
        for (path, _) in entries {
            self.startup.languages.seen.insert(path.clone());
        }
        if self.startup.languages.is_complete() {
            self.maybe_log_startup_phase_completions();
        }
    }
    /// Mark the tests row's `seen` from a `TestCountsBatch`. Runs alongside
    /// the `ProjectList` handler, which owns the actual counts.
    fn mark_startup_tests_seen(&mut self, entries: &[(AbsolutePath, TestCounts)]) {
        for (path, _) in entries {
            self.startup.tests.seen.insert(path.clone());
        }
        self.maybe_log_startup_phase_completions();
    }
    fn mark_startup_project_details_declared(&mut self, path: AbsolutePath) {
        self.startup.details_declared.seen.insert(path);
        self.maybe_log_startup_phase_completions();
    }
    fn maybe_complete_startup_disk(&mut self, now: Instant, scan_complete_at: Instant) {
        if !self.startup.disk.complete_once(now) {
            return;
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            phase = "disk_applied",
            since_scan_complete_ms =
                tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
            seen = self.startup.disk.seen.len(),
            expected = self.startup.disk.expected_len(),
            "startup_phase_complete"
        );
    }
    fn maybe_complete_startup_git(&mut self, now: Instant, scan_complete_at: Instant) {
        if !self.startup.git.complete_once(now) {
            return;
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            phase = "git_local_applied",
            since_scan_complete_ms =
                tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
            seen = self.startup.git.seen.len(),
            expected = self.startup.git.expected_len(),
            "startup_phase_complete"
        );
    }
    fn maybe_complete_startup_repo(&mut self, now: Instant, scan_complete_at: Instant) {
        // `startup.git.is_terminal()` gates completion of `startup.repo` on complete or failed Git.
        // Otherwise, a scan finishing before `crate::scan::BackgroundMsg::RepoFetchQueued` could
        // satisfy `repo.seen (0) >= repo.expected (0)` prematurely, stranding repository fetches
        // from staggered Git arrivals outside the startup panel. Timed-out Git is terminal too,
        // releasing the repository phase so the panel finishes.
        if !self.startup.git.is_terminal() {
            return;
        }
        // Once `startup.git` is terminal, local Git has resolved the discovered GitHub remotes or
        // given up. `startup.repo.expected.stabilize()` freezes the denominator so
        // `ProgressState::Waiting` becomes a determinate bar. Stabilization is idempotent; a later
        // `crate::scan::BackgroundMsg::RepoFetchQueued` still joins the stable denominator and
        // reopens the row while startup is open.
        self.startup.repo.expected.stabilize();
        // `net.github.has_repo_fetch_in_flight()` holds `startup.repo` open between worker spawn
        // and `RepoFetchQueued` joining its denominator, preventing early steady-state
        // handoff and a stranded standalone fetch toast outside its owning panel. FIFO
        // delivery on the same channel puts `RepoInfo` before the `CheckoutInfo` that makes
        // git terminal, so every repo's first fetch is already tracked here.
        if self.net.github.has_repo_fetch_in_flight() {
            return;
        }
        if !self.startup.repo.complete_once(now) {
            return;
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            phase = "repo_fetch_applied",
            since_scan_complete_ms =
                tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
            seen = self.startup.repo.seen.len(),
            expected = self.startup.repo.expected_len(),
            "startup_phase_complete"
        );
    }
    fn maybe_complete_startup_metadata(&mut self, now: Instant, scan_complete_at: Instant) {
        if !self.startup.metadata.complete_once(now) {
            return;
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            phase = "metadata_applied",
            since_scan_complete_ms =
                tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
            seen = self.startup.metadata.seen.len(),
            expected = self.startup.metadata.expected_len(),
            "startup_phase_complete"
        );
    }
    /// Mark the "Lint history" row complete once every Rust project's history
    /// has been read from disk (the single `BackgroundMsg::LintHistoryLoaded`
    /// batch). The row is seeded with the same project set the load reports,
    /// so `seen` always catches up — the panel can't strand on it.
    fn maybe_complete_startup_lint_history(&mut self, now: Instant, scan_complete_at: Instant) {
        if !self.startup.lint_phase.complete_once(now) {
            return;
        }
        tracing::trace!(
            target: PERF_LOG_TARGET,
            phase = "lint_history_applied",
            since_scan_complete_ms =
                tui_pane::perf_log_ms(now.duration_since(scan_complete_at).as_millis()),
            seen = self.startup.lint_phase.seen.len(),
            expected = self.startup.lint_phase.expected_len(),
            "startup_phase_complete"
        );
    }
    fn maybe_complete_startup_ready(&mut self, now: Instant, scan_complete_at: Instant) {
        let lint_seen = self.startup.lint_phase.seen.len();
        let lint_expected = self.startup.lint_phase.expected_len();
        if !self.startup.is_collecting() {
            return;
        }
        let network = self.net.startup_network_readiness(
            self.startup.repo.is_failed(),
            self.startup.crates_io.is_failed(),
        );
        let Some(collecting) = self.startup.take_collecting() else {
            return;
        };
        let ready = match collecting.try_ready(&self.startup, now, scan_complete_at, network) {
            StartupReadiness::Ready(ready) => ready,
            StartupReadiness::RowsPending(collecting)
            | StartupReadiness::DeclarationsPending(collecting) => {
                collecting.restore(&mut self.startup);
                return;
            },
            StartupReadiness::NetworkPending {
                pending,
                collecting,
            } => {
                tracing::debug!(
                    github_running = pending.github,
                    crates_io_running = pending.crates_io,
                    "startup_waiting_for_network_work"
                );
                collecting.restore(&mut self.startup);
                return;
            },
        };
        let closing = ready.begin_closing(&mut self.startup);
        self.net.begin_steady_state_network_toasts(&closing.network);
        // Keep the handle in Startup so each closing frame can fit its rows.
        if let Some(toast) = self.startup.toast {
            self.finish_startup_toast_with_countdown(toast);
        }
        // Call `sync_running_crates_io_toast` and `sync_running_repo_fetch_toast` only after
        // `begin_steady_state_network_toasts` drains startup-owned trackers or abandons work for a
        // failed startup row, since the panel no longer owns these rows.
        self.sync_running_crates_io_toast();
        self.sync_running_repo_fetch_toast();
        // Startup is fully closed: every disk walk has reported, so each
        // project's newest source mtime is in `Startup::source_mtimes`. Now
        // lint the projects that changed since their last run without
        // contending with the startup window.
        self.kick_off_startup_lints();
        let since_scan_ms = tui_pane::perf_log_ms(
            closing
                .completed_at
                .duration_since(closing.scan_complete_at)
                .as_millis(),
        );
        tracing::trace!(
            target: PERF_LOG_TARGET,
            since_scan_complete_ms = since_scan_ms,
            disk_seen = self.startup.disk.seen.len(),
            disk_expected = self.startup.disk.expected_len(),
            git_seen = self.startup.git.seen.len(),
            git_expected = self.startup.git.expected_len(),
            repo_seen = self.startup.repo.seen.len(),
            repo_expected = self.startup.repo.expected_len(),
            lint_seen = lint_seen,
            lint_expected = lint_expected,
            metadata_seen = self.startup.metadata.seen.len(),
            metadata_expected = self.startup.metadata.expected_len(),
            "startup_complete"
        );
        tracing::trace!(
            target: PERF_LOG_TARGET,
            since_scan_complete_ms = since_scan_ms,
            "steady_state_begin"
        );
    }

    fn finish_startup_toast_with_countdown(&mut self, toast: StartupToast) {
        let linger = self.framework.toast_settings().finished_task_visible.get();
        self.framework
            .toasts
            .start_colored_countdown(toast.id(), linger);
        self.prune_toasts();
    }
}

/// The Output pane beside the presentation a keyboard motion reads, as
/// disjoint borrows of one `App`.
pub(super) struct OutputNavigationBorrows<'a> {
    pub(super) output:              &'a mut OutputPane,
    pub(super) output_presentation: OutputPresentation<'a>,
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
#[allow(clippy::panic, reason = "tests should panic on unexpected values")]
#[allow(
    clippy::unreachable,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;

    use chrono::DateTime;
    use chrono::FixedOffset;
    use crossterm::event::KeyCode;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;
    use ratatui::style::Modifier;
    use ratatui::style::Style;
    use ratatui::widgets::List;
    use ratatui::widgets::Widget;
    use tui_pane::ColorMode;
    use tui_pane::PaneFocusState;
    use tui_pane::RenderFocus;

    use super::App;
    use super::CiRunDisplayMode;
    use super::DiscoveryRowKind;
    use super::DiscoveryShimmer;
    use super::FocusedDismissal;
    use super::phase_state::PhaseCompletion;
    use super::scan_state::ScanPhase;
    use crate::ci::CiRun;
    use crate::ci::CiStatus;
    use crate::ci::FetchStatus;
    use crate::config::CargoPortConfig;
    use crate::config::NonRustInclusion;
    use crate::config::ScrollDirection;
    use crate::constants::WORKTREE;
    use crate::http::RepoMetadataAvailability;
    use crate::http::ServiceKind;
    use crate::lint::LintRunOrigin;
    use crate::lint::LintStatus;
    use crate::project;
    use crate::project::AbsolutePath;
    use crate::project::CheckoutBisect;
    use crate::project::CheckoutInfo;
    use crate::project::CiPagination;
    use crate::project::CommitDate;
    use crate::project::Comparison;
    use crate::project::FirstCommit;
    use crate::project::GitStatus;
    use crate::project::GithubRunCount;
    use crate::project::HeadState;
    use crate::project::MemberGroup;
    use crate::project::NonRustProject;
    use crate::project::Package;
    use crate::project::PackageDeclaredName;
    use crate::project::ProjectCiData;
    use crate::project::ProjectCiInfo;
    use crate::project::ProjectFields;
    use crate::project::ProjectName;
    use crate::project::RemoteFetchUrl;
    use crate::project::RemoteInfo;
    use crate::project::RemoteKind;
    use crate::project::RemoteList;
    use crate::project::RemoteOwnerName;
    use crate::project::RemoteRepositoryName;
    use crate::project::RepoInfo;
    use crate::project::ResolvedBranch;
    use crate::project::RootItem;
    use crate::project::RustInfo;
    use crate::project::RustProject;
    use crate::project::TrackedRef;
    use crate::project::VendoredEntryName;
    use crate::project::VendoredPackage;
    use crate::project::Visibility::Deleted;
    use crate::project::Visibility::Dismissed;
    use crate::project::WorkflowPresence;
    use crate::project::Workspace;
    use crate::project::WorktreeGroup;
    use crate::project::WorktreeStatus;
    use crate::scan;
    use crate::scan::BackgroundMsg;
    use crate::scan::CiFetchResult;
    use crate::scan::ProjectDiscoveryOutcome;
    use crate::test_support;
    use crate::tui::columns::COL_NAME;
    use crate::tui::columns::ProjectListWidths;
    use crate::tui::dismiss_target::DismissTarget;
    use crate::tui::panes::CiFetchKind;
    use crate::tui::panes::EmptyDescriptionBehavior;
    use crate::tui::panes::PREFIX_ROOT_COLLAPSED;
    use crate::tui::panes::PREFIX_ROOT_LEAF;
    use crate::tui::panes::PREFIX_WORKTREE_FLAT;
    use crate::tui::panes::PaneId;
    use crate::tui::project_list::ExpandKey;
    use crate::tui::project_list::ProjectPathLookup::Found;
    use crate::tui::project_list::ProjectPathLookup::StaleRoute;
    use crate::tui::project_list::ProjectPathLookup::UnknownPath;
    use crate::tui::project_list::VisibleRow;
    use crate::tui::project_list_state::ProjectList;
    use crate::tui::render_context::PaneRenderCtx;
    use crate::tui::render_context::RenderProjectSelection;
    use crate::tui::settings::SettingsRenderPreparation;
    use crate::tui::state::CiStatusLookup;
    use crate::tui::test_support as tui_test_support;
    use crate::tui::test_support::TestApp;

    fn discover_project_for_test(path: &Path, expectation: &str) -> RootItem {
        match scan::discover_project_item(path) {
            ProjectDiscoveryOutcome::Discovered(item) => item,
            ProjectDiscoveryOutcome::Unavailable => panic!("{expectation}"),
        }
    }

    mod background {
        use scan::CachedRepoData;
        use scan::RepoCacheLookup;

        use super::*;
        use crate::channel;
        use crate::http::RepositoryDescription;
        use crate::project::AbsolutePath;
        use crate::project::GithubRunCount;
        use crate::project::ProjectPrData;
        use crate::tui::project_list::ExpandTarget;
        use crate::tui::startup_services::WatcherHandle;
        use crate::watcher::WatcherMsg;

        #[test]
        fn scan_result_registers_linked_worktrees_with_watcher() {
            let primary = make_workspace_raw_with_primary(
                Some("bevy_window_manager"),
                "~/rust/bevy_window_manager",
                vec![inline_group(vec![Package {
                    path: test_path("~/rust/bevy_window_manager/crates/bevy_window_manager"),
                    name: PackageDeclaredName::Named("bevy_window_manager".to_string()),
                    ..Package::default()
                }])],
                None,
                None,
            );
            let linked = make_workspace_raw_with_primary(
                Some("bevy_window_manager_style_fix"),
                "~/rust/bevy_window_manager_style_fix",
                vec![inline_group(vec![Package {
                    path: test_path(
                        "~/rust/bevy_window_manager_style_fix/crates/bevy_window_manager",
                    ),
                    name: PackageDeclaredName::Named("bevy_window_manager".to_string()),
                    worktree_status: WorktreeStatus::Linked {
                        primary: test_path("~/rust/bevy_window_manager"),
                    },
                    ..Package::default()
                }])],
                Some("bevy_window_manager_style_fix"),
                Some("~/rust/bevy_window_manager"),
            );
            let mut app = make_app(&[]);
            let (watch_tx, watch_rx) = channel::unbounded();
            app.background
                .replace_watcher(WatcherHandle::active(watch_tx));

            apply_bg_msg(
                &mut app,
                BackgroundMsg::ScanResult {
                    projects:     vec![make_workspace_worktrees_item(
                        primary.clone(),
                        vec![linked.clone()],
                    )],
                    disk_entries: Vec::new(),
                },
            );

            let messages: Vec<_> = watch_rx.try_iter().collect();
            let watched_paths: HashSet<AbsolutePath> = messages
                .iter()
                .filter_map(|msg| match msg {
                    WatcherMsg::Register(req) => Some(req.abs_path.clone()),
                    WatcherMsg::InitialRegistrationComplete => None,
                })
                .collect();
            let completion_count = messages
                .iter()
                .filter(|msg| matches!(msg, WatcherMsg::InitialRegistrationComplete))
                .count();

            assert!(
                watched_paths.contains(primary.path().as_path()),
                "primary worktree root should be registered with watcher"
            );
            assert!(
                watched_paths.contains(linked.path().as_path()),
                "linked worktree root should be registered with watcher"
            );
            assert_eq!(
                completion_count, 1,
                "scan result should finish the watcher registration batch"
            );
        }

        #[test]
        fn empty_scan_result_finishes_watcher_registration_batch() {
            let mut app = make_app(&[]);
            let (watch_tx, watch_rx) = channel::unbounded();
            app.background
                .replace_watcher(WatcherHandle::active(watch_tx));

            apply_bg_msg(
                &mut app,
                BackgroundMsg::ScanResult {
                    projects:     Vec::new(),
                    disk_entries: Vec::new(),
                },
            );

            let messages: Vec<_> = watch_rx.try_iter().collect();
            assert_eq!(messages.len(), 1);
            assert!(matches!(
                messages[0],
                WatcherMsg::InitialRegistrationComplete
            ));
        }

        #[test]
        fn quiet_scan_result_does_not_start_startup_workers_or_wait_for_lint_history() {
            let mut app = make_app(&[]);

            apply_bg_msg(
                &mut app,
                BackgroundMsg::ScanResult {
                    projects:     vec![make_project(Some("demo"), "~/demo")],
                    disk_entries: Vec::new(),
                },
            );

            assert_eq!(
                app.startup_effect_counts().real_total(),
                0,
                "quiet ScanResult handling must not start real startup effects"
            );
            assert_eq!(
                app.startup.disk.expected_len(),
                0,
                "quiet ScanResult has no disk producer"
            );
            assert_eq!(
                app.startup.git.expected_len(),
                0,
                "quiet ScanResult has no project-detail git producer"
            );
            assert_eq!(
                app.startup.metadata.expected_len(),
                0,
                "quiet ScanResult has no metadata producer"
            );
            assert!(
                app.startup.crates_io.expected.is_unknown(),
                "quiet ScanResult must not declare crates.io fetches"
            );
            assert!(
                app.startup.lint_phase.expected.is_unknown(),
                "suppressed lint-history hydration must not leave expected paths"
            );
            assert_eq!(
                app.startup.details_declared.expected_len(),
                0,
                "quiet ScanResult must not wait for project-detail declarations"
            );
            assert!(
                app.startup.details_declared.complete_at().is_some(),
                "empty declaration phase should complete immediately"
            );
        }

        #[test]
        fn quiet_rescan_uses_noop_scan_without_real_startup_effects() {
            let mut app = make_app(&[make_project(Some("demo"), "~/demo")]);

            app.rescan();

            assert_eq!(
                app.startup_effect_counts().real_total(),
                0,
                "quiet rescan must not start scan, watcher, lint, network, or git work"
            );
            assert!(
                app.project_list.is_empty(),
                "quiet rescan applies a deterministic empty scan result"
            );
            assert_eq!(app.scan.state.phase, ScanPhase::Complete);
            assert_eq!(
                app.startup.metadata.expected_len(),
                0,
                "quiet rescan must not wait for suppressed metadata work"
            );
            assert!(
                app.startup.lint_phase.expected.is_unknown(),
                "quiet rescan must not wait for suppressed lint history"
            );
        }

        #[test]
        fn scan_result_reapplies_pending_expansion_targets_then_drains_them() {
            let mut app = make_app(&[]);
            // Seed the pending targets the way startup-load and rescan both do.
            app.project_list.paths.pending_expanded = vec![
                ExpandTarget::Root(test_path("~/ws")),
                ExpandTarget::WorktreeGroup(test_path("~/ws_feat"), "crates".to_string()),
            ];

            let primary = make_workspace_raw(
                None,
                "~/ws",
                vec![inline_group(vec![make_member(Some("a"), "~/ws/a")])],
                None,
            );
            let linked = make_workspace_raw(
                None,
                "~/ws_feat",
                vec![named_group(
                    "crates",
                    vec![make_member(Some("a"), "~/ws_feat/a")],
                )],
                Some("ws_feat"),
            );
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ScanResult {
                    projects:     vec![make_workspace_worktrees_item(primary, vec![linked])],
                    disk_entries: Vec::new(),
                },
            );

            assert!(
                app.project_list.expanded.is_open(&ExpandKey::Node(0), 0),
                "the root re-expands from its pending target"
            );
            assert!(
                app.project_list
                    .expanded
                    .is_open(&ExpandKey::WorktreeGroup(0, 1, 0), 2),
                "the linked worktree's named group re-expands at depth"
            );
            assert!(
                app.project_list.paths.pending_expanded.is_empty(),
                "pending targets are drained once applied, so the next scan starts clean"
            );
        }

        #[test]
        fn external_config_reload_applies_valid_changes() {
            let mut app = make_app(&[]);
            let dir = tempfile::tempdir().expect("create test tempdir");
            let path = dir.path().join("config.toml");

            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.editor = "helix".to_string();
            cargo_port_config.tui.ci_run_count = 9;
            cargo_port_config.cpu.poll_ms = 1500;
            cargo_port_config.mouse.invert_scroll = ScrollDirection::Normal;
            std::fs::write(
                &path,
                toml::to_string_pretty(&cargo_port_config).expect("serialize test config"),
            )
            .expect("write test file");

            app.config.force_reload_from(path);
            app.maybe_reload_config_from_disk();

            assert_eq!(app.config.editor(), "helix");
            assert_eq!(app.config.ci_run_count(), 9);
            assert_eq!(app.config.current().cpu.poll_ms, 1500);
            assert_eq!(app.config.invert_scroll(), ScrollDirection::Normal);
            assert_eq!(app.config.current().tui.editor, "helix");
            assert_eq!(app.config.current().tui.ci_run_count, 9);
            assert_eq!(
                app.framework.settings_store().table()["tui"]["editor"].as_str(),
                Some("helix")
            );
        }

        #[test]
        fn external_config_reload_keeps_last_good_config_on_parse_error() {
            let mut app = make_app(&[]);
            let dir = tempfile::tempdir().expect("create test tempdir");
            let path = dir.path().join("config.toml");

            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.editor = "zed".to_string();
            std::fs::write(
                &path,
                toml::to_string_pretty(&cargo_port_config).expect("serialize test config"),
            )
            .expect("write test file");

            app.config.force_reload_from(path.clone());
            app.maybe_reload_config_from_disk();

            std::fs::write(&path, "[tui\neditor = \"vim\"\n").expect("write test file");
            app.config.force_reload_from(path);
            app.maybe_reload_config_from_disk();

            assert_eq!(app.config.editor(), "zed");
            assert_eq!(app.config.current().tui.editor, "zed");
            assert!(matches!(
                app.overlays.status_flash(),
                Some((msg, _)) if msg.contains("Config reload failed")
            ));
        }

        #[test]
        fn external_config_reload_keeps_last_good_config_on_validation_error() {
            let mut app = make_app(&[]);
            let dir = tempfile::tempdir().expect("create test tempdir");
            let path = dir.path().join("config.toml");

            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.editor = "zed".to_string();
            std::fs::write(
                &path,
                toml::to_string_pretty(&cargo_port_config).expect("serialize test config"),
            )
            .expect("write test file");

            app.config.force_reload_from(path.clone());
            app.maybe_reload_config_from_disk();
            let last_good_table = app.framework.settings_store().table().clone();

            std::fs::write(&path, "[tui]\neditor = \"vim\"\nmain_branch = \"\"\n")
                .expect("write test file");
            app.config.force_reload_from(path);
            app.maybe_reload_config_from_disk();

            assert_eq!(app.config.editor(), "zed");
            assert_eq!(app.config.current().tui.editor, "zed");
            assert_eq!(app.framework.settings_store().table(), &last_good_table);
            assert!(matches!(
                app.overlays.status_flash(),
                Some((msg, _)) if msg.contains("Config reload failed")
            ));
        }

        #[test]
        fn completed_scan_hides_and_restores_cached_non_rust_projects_without_rescan() {
            let rust_project = make_project(Some("rust"), "~/rust");
            let non_rust_project = make_non_rust_project(Some("js"), "~/js");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.include_non_rust = NonRustInclusion::Include;
            cargo_port_config.tui.include_dirs = vec!["/tmp/test".to_string()];
            let mut app =
                make_app_with_config(&[rust_project, non_rust_project], &cargo_port_config);
            app.scan.state.phase = ScanPhase::Complete;

            assert_eq!(app.project_list.len(), 2);

            let mut hide_config = cargo_port_config.clone();
            hide_config.tui.include_non_rust = NonRustInclusion::Exclude;
            app.apply_config(&hide_config);
            wait_for_tree_build(&mut app);

            assert!(app.scan.is_complete());
            assert_eq!(app.project_list.len(), 2);
            app.ensure_visible_rows_cached();
            let visible: Vec<_> = app
                .visible_rows()
                .iter()
                .filter_map(|row| match row {
                    VisibleRow::Root { node_index } => {
                        Some(app.project_list[*node_index].path().clone())
                    },
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(visible.len(), 1);
            assert_eq!(visible[0], test_path("~/rust"));

            app.apply_config(&cargo_port_config);
            wait_for_tree_build(&mut app);

            assert!(app.scan.is_complete());
            assert_eq!(app.project_list.len(), 2);
            assert!(
                app.project_list
                    .iter()
                    .any(|entry| entry.root_item.path() == test_path("~/js").as_path())
            );
        }

        #[test]
        fn quiet_completed_scan_applies_noop_rescan_when_enabling_non_rust_without_cached_projects()
        {
            let rust_project = make_project(Some("rust"), "~/rust");
            let mut app = make_app(&[rust_project]);
            app.scan.state.phase = ScanPhase::Complete;

            let mut cargo_port_config = app.config.current().clone();
            cargo_port_config.tui.include_non_rust = NonRustInclusion::Include;
            app.apply_config(&cargo_port_config);

            assert!(app.project_list.is_empty());
            assert!(app.scan.is_complete());
            assert_eq!(app.startup_effect_counts().real_total(), 0);
        }

        #[test]
        fn service_reachability_tracks_background_messages() {
            let mut app = make_app(&[]);

            assert!(!app.net.github.availability.is_unavailable());
            assert!(!app.net.crates_io.availability.is_unavailable());

            assert!(!app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::GitHub,
            }));
            assert!(app.net.github.availability.is_unavailable());

            assert!(!app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::CratesIo,
            }));
            assert!(app.net.crates_io.availability.is_unavailable());

            assert!(!app.handle_bg_msg(BackgroundMsg::ServiceReachable {
                service: ServiceKind::GitHub,
            }));
            assert!(!app.net.github.availability.is_unavailable());
            assert!(app.net.crates_io.availability.is_unavailable());

            assert!(!app.handle_bg_msg(BackgroundMsg::ServiceReachable {
                service: ServiceKind::CratesIo,
            }));
            assert!(!app.net.github.availability.is_unavailable());
            assert!(!app.net.crates_io.availability.is_unavailable());
        }

        #[test]
        fn successful_request_dismisses_stuck_unreachable_toast() {
            // Regression: `Reachable` signals used to be no-ops when the
            // service was already marked unavailable. That left the
            // persistent toast stuck whenever the retry probe couldn't
            // complete (tight 1s HEAD timeout on a slow link, graphql quota
            // quirks, etc.) even while real data fetches were succeeding.
            // A successful request is authoritative evidence the service
            // works — it must clear the toast.
            //
            // Under the grace-period flow the toast only surfaces once
            // `ServiceUnreachableConfirmed` arrives — `ServiceUnreachable`
            // alone is silent. Drive that explicitly here so the regression
            // assertion still applies to a *surfaced* toast.
            let mut app = make_app(&[]);

            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::GitHub,
            });
            assert!(
                app.net.github.availability.toast_id().is_none(),
                "Unreachable alone must not surface a toast — grace window first"
            );
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachableConfirmed {
                service: ServiceKind::GitHub,
            });
            let toast_id = app
                .net
                .github
                .availability
                .toast_id()
                .expect("confirmed signal pushes the toast");
            assert!(app.framework.toasts.is_alive(toast_id));
            assert!(app.net.github.availability.is_unavailable());

            app.handle_bg_msg(BackgroundMsg::ServiceReachable {
                service: ServiceKind::GitHub,
            });
            assert!(
                !app.net.github.availability.is_unavailable(),
                "reachable signal should flip status back to available"
            );
            assert!(
                !app.framework.toasts.is_alive(toast_id),
                "reachable signal must dismiss the persistent unreachable toast"
            );
        }

        #[test]
        fn unreachable_toast_reappears_after_user_dismissal() {
            // Regression: dismissing the persistent unreachable toast by hand
            // left `ServiceAvailability.unavailable_toast` holding a stale id.
            // Subsequent confirmed unreachable signals saw the stale id and
            // silently did nothing, so the user had no visible indicator
            // that GitHub was still unreachable.
            let mut app = make_app(&[]);

            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::GitHub,
            });
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachableConfirmed {
                service: ServiceKind::GitHub,
            });
            let toast_id = app
                .net
                .github
                .availability
                .toast_id()
                .expect("confirmed signal pushes a toast");

            // User dismisses the toast. Prune at a synthetic future time so
            // the exit animation has completed without sleeping in the test.
            app.dismiss_toast(toast_id);
            let after_exit = std::time::Instant::now() + std::time::Duration::from_secs(1);
            app.framework.toasts.prune(after_exit);
            assert!(
                !app.framework.toasts.is_alive(toast_id),
                "dismissed toast should no longer be alive after exit animation"
            );

            // Another confirmed signal (the retry probe reports still down)
            // must re-push a fresh toast instead of silently doing nothing.
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachableConfirmed {
                service: ServiceKind::GitHub,
            });
            let new_id = app
                .net
                .github
                .availability
                .toast_id()
                .expect("second confirmed signal should retain a toast id");
            assert_ne!(
                new_id, toast_id,
                "a fresh toast should be pushed with a new id"
            );
            assert!(
                app.framework.toasts.is_alive(new_id),
                "the new toast should be visible"
            );
        }

        #[test]
        fn transient_unreachable_then_reachable_surfaces_no_toast() {
            // Single timeout in a stream of fetches: the retry thread starts
            // its grace sleep, but a real fetch lands `Reachable` before
            // confirmation. Neither the "unreachable" nor "back online"
            // toast should ever surface — that's the whole point of the
            // grace window.
            let mut app = make_app(&[]);
            let baseline_toast_count = app.framework.toasts.active().len();

            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::CratesIo,
            });
            assert!(
                app.net.crates_io.availability.toast_id().is_none(),
                "no toast id during the grace window"
            );

            app.handle_bg_msg(BackgroundMsg::ServiceReachable {
                service: ServiceKind::CratesIo,
            });
            assert!(
                !app.net.crates_io.availability.is_unavailable(),
                "state must flip back to reachable"
            );
            assert_eq!(
                app.framework.toasts.active().len(),
                baseline_toast_count,
                "no toasts surfaced — neither unreachable nor back-online"
            );
        }

        #[test]
        fn confirm_after_recovered_during_grace_does_not_resurface_toast() {
            // The retry thread slept the grace window, then probed and
            // failed, then emitted `ServiceUnreachableConfirmed`. But during
            // that gap a successful real fetch already marked the service
            // reachable. The stale confirm must NOT push a toast.
            let mut app = make_app(&[]);
            let baseline_toast_count = app.framework.toasts.active().len();

            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::CratesIo,
            });
            app.handle_bg_msg(BackgroundMsg::ServiceReachable {
                service: ServiceKind::CratesIo,
            });
            // Late confirm arrives after state already recovered.
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachableConfirmed {
                service: ServiceKind::CratesIo,
            });
            assert!(
                app.net.crates_io.availability.toast_id().is_none(),
                "no toast id should be set — state was already reachable"
            );
            assert_eq!(
                app.framework.toasts.active().len(),
                baseline_toast_count,
                "stale confirm must be a no-op"
            );
        }

        #[test]
        fn recovered_without_confirm_suppresses_back_online_toast() {
            // The grace-window happy path: brief blip, retry thread's first
            // probe succeeds, `ServiceRecovered` arrives. Since we never
            // pushed an "unreachable" toast, we must not push the matching
            // "back online" toast either.
            let mut app = make_app(&[]);
            let baseline_toast_count = app.framework.toasts.active().len();

            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::CratesIo,
            });
            app.handle_bg_msg(BackgroundMsg::ServiceRecovered {
                service: ServiceKind::CratesIo,
            });
            assert!(
                !app.net.crates_io.availability.is_unavailable(),
                "state must flip back to reachable"
            );
            assert_eq!(
                app.framework.toasts.active().len(),
                baseline_toast_count,
                "no back-online toast because no unreachable toast ever surfaced"
            );
        }

        #[test]
        fn recovery_invalidates_failed_github_cache_entries() {
            // Recovery removes entries with unavailable metadata so the next fetch uses the
            // network. Keeping entries with loaded metadata avoids requests for data the cache
            // already has.
            let mut app = make_app(&[]);
            let success = crate::project::OwnerRepo::new("acme", "good");
            let failure = crate::project::OwnerRepo::new("acme", "bad");
            scan::store_cached_repo_data(
                &app.net.github.fetch_cache,
                &success,
                CachedRepoData {
                    runs:         Vec::new(),
                    meta:         RepoMetadataAvailability::Loaded {
                        stars:       7,
                        description: RepositoryDescription::Text("ok".to_string()),
                    },
                    github_total: GithubRunCount::Known(0),
                    pr_data:      ProjectPrData::Unfetched,
                },
            );
            scan::store_cached_repo_data(
                &app.net.github.fetch_cache,
                &failure,
                CachedRepoData {
                    runs:         Vec::new(),
                    meta:         RepoMetadataAvailability::Unavailable,
                    github_total: GithubRunCount::Known(0),
                    pr_data:      ProjectPrData::Unfetched,
                },
            );

            // Drive a confirmed-then-recovered cycle so the recovery hook
            // actually fires (NoTransition would short-circuit before the
            // refetch dispatch).
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::GitHub,
            });
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachableConfirmed {
                service: ServiceKind::GitHub,
            });
            app.handle_bg_msg(BackgroundMsg::ServiceRecovered {
                service: ServiceKind::GitHub,
            });

            assert!(
                matches!(
                    scan::load_cached_repo_data(&app.net.github.fetch_cache, &success),
                    RepoCacheLookup::Hit(_)
                ),
                "successful entry must stay cached so the recovery sweep doesn't refetch known-good data"
            );
            assert!(
                matches!(
                    scan::load_cached_repo_data(&app.net.github.fetch_cache, &failure),
                    RepoCacheLookup::Miss
                ),
                "recovery must remove an entry with unavailable repository metadata"
            );
        }

        #[test]
        fn confirmed_then_recovered_shows_back_online_toast() {
            // Full sustained-outage path: confirmed unreachable surfaces a
            // toast, later recovery dismisses it and pushes a "back online"
            // toast. This is the user-visible flow we want for a real outage.
            let mut app = make_app(&[]);

            app.handle_bg_msg(BackgroundMsg::ServiceUnreachable {
                service: ServiceKind::CratesIo,
            });
            app.handle_bg_msg(BackgroundMsg::ServiceUnreachableConfirmed {
                service: ServiceKind::CratesIo,
            });
            let unreachable_id = app
                .net
                .crates_io
                .availability
                .toast_id()
                .expect("confirmed signal pushes the unreachable toast");
            let entries_after_confirm = app.framework.toasts.active().len();

            app.handle_bg_msg(BackgroundMsg::ServiceRecovered {
                service: ServiceKind::CratesIo,
            });
            assert!(
                !app.framework.toasts.is_alive(unreachable_id),
                "unreachable toast must be dismissed on recovery"
            );
            assert!(
                app.framework.toasts.active().len() > entries_after_confirm,
                "a fresh `back online` toast must be pushed"
            );
            assert!(
                app.net.crates_io.availability.toast_id().is_none(),
                "availability state cleared after recovery"
            );
        }
    }
    mod discovery_shimmer {
        use std::time::Duration;
        use std::time::Instant;

        use super::*;

        #[test]
        fn discovery_shimmer_is_not_registered_before_scan_completes() {
            let mut app = make_app(&[]);

            assert!(app.handle_project_discovered(make_project(Some("demo"), "~/rust/demo",)));
            assert!(app.scan.discovery_shimmers_mut().is_empty());
        }

        #[test]
        fn discovery_shimmer_registers_and_allows_multiple_concurrent_roots() {
            let mut app = make_app(&[]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(app.handle_project_discovered(make_project(Some("alpha"), "~/rust/alpha",)));
            assert!(app.handle_project_discovered(make_project(Some("beta"), "~/rust/beta",)));

            assert!(
                app.scan
                    .discovery_shimmers()
                    .contains_key(test_path("~/rust/alpha").as_path())
            );
            assert!(
                app.scan
                    .discovery_shimmers()
                    .contains_key(test_path("~/rust/beta").as_path())
            );
            assert_eq!(app.scan.discovery_shimmers_mut().len(), 2);
        }

        #[test]
        fn expanded_workspace_members_use_the_parent_shimmer_owner() {
            let member = make_member(Some("crate_a"), "~/rust/ws/crates/crate_a");
            let workspace = make_workspace_with_members(
                Some("ws"),
                "~/rust/ws",
                vec![inline_group(vec![member.clone()])],
            );
            let mut app = make_app(&[]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(app.handle_project_discovered(workspace));
            app.project_list.set_cursor(0);
            assert!(app.expand());
            app.ensure_visible_rows_cached();

            assert!(
                app.visible_rows().iter().any(|row| matches!(
                    row,
                    VisibleRow::Member {
                        node_index:   0,
                        group_index:  0,
                        member_index: 0,
                    }
                )),
                "expanded workspace should render its member row during an active shimmer"
            );
            assert!(
                app.scan
                    .discovery_shimmers()
                    .contains_key(test_path("~/rust/ws").as_path()),
                "expanded member shimmer should be owned by the parent workspace session"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    member.path(),
                    "crate_a",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_some(),
                "member should inherit the parent shimmer while expanded and active"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/ws").as_path(),
                    "ws",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::Root,
                )
                .is_some(),
                "parent workspace row should also shimmer while the discovered member is active"
            );

            assert!(app.project_list.collapse(false));
            app.ensure_visible_rows_cached();
            assert!(
                !app.visible_rows()
                    .iter()
                    .any(|row| matches!(row, VisibleRow::Member { .. })),
                "collapsed workspace should stop rendering member rows"
            );
        }

        #[test]
        fn newly_discovered_member_keeps_its_own_shimmer_owner() {
            let workspace =
                make_workspace_with_members(Some("ws"), "~/rust/ws", vec![inline_group(vec![])]);
            let mut app = make_app(&[workspace]);
            app.scan.state.phase = ScanPhase::Complete;

            let member_path = test_path("~/rust/ws/crates/crate_a");
            assert!(app.handle_project_discovered(make_project(
                Some("crate_a"),
                "~/rust/ws/crates/crate_a",
            )));

            assert!(
                app.scan
                    .discovery_shimmers_mut()
                    .contains_key(member_path.as_path()),
                "newly discovered member should keep its own shimmer session"
            );
        }

        #[test]
        fn discovered_workspace_member_shimmers_parent_and_self_but_not_siblings() {
            let workspace = make_workspace_with_members(
                Some("ws"),
                "~/rust/ws",
                vec![inline_group(vec![make_member(
                    Some("crate_existing"),
                    "~/rust/ws/crates/crate_existing",
                )])],
            );
            let mut app = make_app(&[workspace]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(
                app.handle_project_discovered(RootItem::Rust(RustProject::Package(
                    make_package_with_vendored(
                        Some("crate_new"),
                        "~/rust/ws/crates/crate_new",
                        vec![super::make_vendored(
                            Some("helper_new"),
                            "~/rust/ws/crates/crate_new/vendor/helper_new",
                        )],
                    )
                )))
            );

            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/ws").as_path(),
                    "ws",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::Root,
                )
                .is_some()
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/ws/crates/crate_new").as_path(),
                    "crate_new",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_some()
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/ws/crates/crate_new/vendor/helper_new").as_path(),
                    "helper_new",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_some(),
                "children of the discovered member should inherit the shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/ws/crates/crate_existing").as_path(),
                    "crate_existing",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_none(),
                "existing siblings should not inherit the discovered member shimmer"
            );
        }

        #[test]
        fn discovered_linked_worktree_shimmers_parent_and_subtree_but_not_existing_sibling() {
            let primary = make_workspace_raw_with_primary(
                Some("app"),
                "~/rust/app",
                Vec::new(),
                None,
                Some("/canonical/app"),
            );
            let linked = make_workspace_raw_with_primary(
                Some("app_feat"),
                "~/rust/app_feat",
                vec![inline_group(vec![make_member(
                    Some("crate_a"),
                    "~/rust/app_feat/crates/crate_a",
                )])],
                Some("app_feat"),
                Some("/canonical/app"),
            );
            let primary_item = RootItem::Rust(RustProject::Workspace(primary));
            let mut app = make_app(&[primary_item]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(app.handle_project_discovered(RootItem::Rust(RustProject::Workspace(linked))));

            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app").as_path(),
                    "app",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::Root,
                )
                .is_some(),
                "top-level parent row should shimmer for a discovered linked worktree"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app_feat").as_path(),
                    "app_feat",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_some(),
                "discovered linked worktree row should shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app_feat/crates/crate_a").as_path(),
                    "crate_a",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_some(),
                "children of the discovered linked worktree should shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app").as_path(),
                    "app",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_none(),
                "existing sibling worktree entry should not shimmer"
            );
        }

        #[test]
        fn discovered_package_worktree_shimmers_parent_and_self_but_not_existing_sibling() {
            let root = make_package_worktrees_item(
                make_package_raw_with_primary(
                    Some("cargo-port"),
                    "~/rust/cargo-port",
                    None,
                    Some("/canonical/cargo-port"),
                ),
                vec![make_package_raw_with_primary(
                    Some("cargo-port"),
                    "~/rust/cargo-port-feat",
                    Some("cargo-port-feat"),
                    Some("/canonical/cargo-port"),
                )],
            );
            let mut app = make_app(&[root]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(
                app.handle_project_discovered(RootItem::Rust(RustProject::Package(
                    make_package_raw_with_primary(
                        Some("cargo-port"),
                        "~/rust/cargo-port-test",
                        Some("cargo-port-test"),
                        Some("/canonical/cargo-port"),
                    )
                )))
            );

            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/cargo-port").as_path(),
                    "cargo-port",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::Root,
                )
                .is_some(),
                "top-level parent row should shimmer for a discovered package worktree"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/cargo-port-test").as_path(),
                    "cargo-port-test",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_some(),
                "discovered package worktree row should shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/cargo-port-feat").as_path(),
                    "cargo-port-feat",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_none(),
                "existing sibling worktree should not shimmer"
            );
        }

        #[test]
        fn refreshed_stale_package_worktree_keeps_shimmer_after_regroup() {
            let root = make_package_worktrees_item(
                make_package_raw_with_primary(
                    Some("cargo-port"),
                    "~/rust/cargo-port",
                    None,
                    Some("/canonical/cargo-port"),
                ),
                vec![make_package_raw_with_primary(
                    Some("cargo-port"),
                    "~/rust/cargo-port-feat",
                    Some("cargo-port-feat"),
                    Some("/canonical/cargo-port"),
                )],
            );
            let mut app = make_app(&[root]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(app.handle_project_discovered(make_project(
                Some("cargo-port"),
                "~/rust/cargo-port-test",
            )));
            assert!(
                app.handle_project_refreshed(RootItem::Rust(RustProject::Package(
                    make_package_raw_with_primary(
                        Some("cargo-port"),
                        "~/rust/cargo-port-test",
                        Some("cargo-port-test"),
                        Some("/canonical/cargo-port"),
                    )
                )))
            );

            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/cargo-port-test").as_path(),
                    "cargo-port-test",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_some(),
                "refreshed package worktree should keep its discovery shimmer after regroup"
            );
        }

        #[test]
        fn discovered_worktree_member_shimmers_parent_self_and_children_but_not_siblings() {
            let root = make_workspace_worktrees_item(
                make_workspace_raw_with_primary(
                    Some("app"),
                    "~/rust/app",
                    vec![inline_group(vec![make_member(
                        Some("crate_root"),
                        "~/rust/app/crates/crate_root",
                    )])],
                    None,
                    Some("/canonical/app"),
                ),
                vec![make_workspace_raw_with_primary(
                    Some("app_feat"),
                    "~/rust/app_feat",
                    vec![inline_group(vec![make_member(
                        Some("crate_existing"),
                        "~/rust/app_feat/crates/crate_existing",
                    )])],
                    Some("app_feat"),
                    Some("/canonical/app"),
                )],
            );
            let mut app = make_app(&[root]);
            app.scan.state.phase = ScanPhase::Complete;

            assert!(
                app.handle_project_discovered(RootItem::Rust(RustProject::Package(
                    make_package_with_vendored(
                        Some("crate_new"),
                        "~/rust/app_feat/crates/crate_new",
                        vec![super::make_vendored(
                            Some("helper_new"),
                            "~/rust/app_feat/crates/crate_new/vendor/helper_new",
                        )],
                    )
                )))
            );

            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app_feat").as_path(),
                    "app_feat",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_some(),
                "the containing worktree entry should shimmer as the discovered member's parent"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app_feat/crates/crate_new").as_path(),
                    "crate_new",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_some(),
                "the discovered member should shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app_feat/crates/crate_new/vendor/helper_new").as_path(),
                    "helper_new",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_some(),
                "children of the discovered member should shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app_feat/crates/crate_existing").as_path(),
                    "crate_existing",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::PathOnly,
                )
                .is_none(),
                "existing siblings in the same worktree should not shimmer"
            );
            assert!(
                app.discovery_name_segments_for_path(
                    test_path("~/rust/app").as_path(),
                    "app",
                    Some(GitStatus::Clean),
                    DiscoveryRowKind::WorktreeEntry,
                )
                .is_none(),
                "peer worktree entries should not shimmer"
            );
        }

        #[test]
        fn shimmer_match_reads_a_few_root_items_per_row() {
            let projects: Vec<_> = (0..100)
                .map(|index| make_project(None, &format!("~/rust/project_{index}")))
                .collect();
            let mut app = make_app(&projects);
            app.scan.state.phase = ScanPhase::Complete;
            assert!(app.handle_project_discovered(make_project(Some("new"), "~/rust/new")));
            let rows: Vec<_> = (0..100)
                .map(|index| test_path(&format!("~/rust/project_{index}")))
                .chain(std::iter::once(test_path("~/rust/new")))
                .collect();
            crate::tui::app::discovery_shimmer::take_root_item_reads();

            let shimmering: Vec<_> = rows
                .iter()
                .filter(|path| {
                    app.discovery_name_segments_for_path(
                        path.as_path(),
                        "name",
                        Some(GitStatus::Clean),
                        DiscoveryRowKind::Root,
                    )
                    .is_some()
                })
                .collect();

            let reads = crate::tui::app::discovery_shimmer::take_root_item_reads();
            assert_eq!(shimmering, vec![&test_path("~/rust/new")]);
            assert!(
                reads <= 2 * rows.len(),
                "shimmer matching read {reads} root items for {} rows",
                rows.len()
            );
        }

        #[test]
        fn prune_discovery_shimmers_removes_expired_entries() {
            let mut app = make_app(&[]);
            let path = test_path("~/rust/demo");
            app.scan.discovery_shimmers_mut().insert(
                crate::project::AbsolutePath::from(path.as_path()),
                DiscoveryShimmer::new(
                    Instant::now()
                        .checked_sub(Duration::from_secs(5))
                        .unwrap_or_else(Instant::now),
                    Duration::from_secs(1),
                ),
            );

            app.scan.prune_shimmers(Instant::now());

            assert!(
                !app.scan
                    .discovery_shimmers_mut()
                    .contains_key(path.as_path())
            );
        }
    }
    mod framework_keymap {
        //! Tests for the framework-keymap path.
        //!
        //! - Bar snapshots assert that `tui_pane::render_status_bar` produces the expected
        //!   pane-action labels when Package or Git is focused. They read `bar.pane_action` only —
        //!   the global and nav regions are covered separately by the `AppGlobalAction` snapshots
        //!   below.
        //! - The `state` tests pin the `Shortcuts::state` rules that gray out `Activate` when the
        //!   cursor sits on a row whose dispatch has no effect (Package's non-`CratesIo` rows;
        //!   Git's flat fields and any remote without a URL).

        use std::fs;
        use std::ops::Deref;
        use std::ops::DerefMut;
        use std::path::Path;
        use std::rc::Rc;

        use crossterm::event::Event;
        use crossterm::event::KeyCode;
        use crossterm::event::KeyEvent;
        use crossterm::event::KeyModifiers;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::text::Span;
        use tempfile::TempDir;
        use toml::Table;
        use tui_pane::Action;
        use tui_pane::AppContext;
        use tui_pane::BarPalette;
        use tui_pane::FocusedPane;
        use tui_pane::FrameworkFocusId;
        use tui_pane::FrameworkOverlayId;
        use tui_pane::GlobalAction as FrameworkGlobalAction;
        use tui_pane::KeyBind;
        use tui_pane::Mode;
        use tui_pane::Pane;
        use tui_pane::ShortcutState;
        use tui_pane::Shortcuts;
        use tui_pane::VimMode;
        use tui_pane::Visibility;
        use tui_pane::render_status_bar;

        use super::make_app;
        use crate::ci::CiRun;
        use crate::ci::CiStatus;
        use crate::ci::FetchStatus;
        use crate::config::CargoPortConfig;
        use crate::config::LintIndicator;
        use crate::http::RateLimitQuota;
        use crate::lint::LintRun;
        use crate::lint::LintRunDuration;
        use crate::lint::LintRunFinishTime;
        use crate::lint::LintRunStatus;
        use crate::project::Comparison;
        use crate::project::DiskMeasurement;
        use crate::project::PinnedCommit;
        use crate::project::ProjectType;
        use crate::project::RootItem;
        use crate::project::Submodule;
        use crate::project::SubmoduleRepoEnrichment;
        use crate::project::SubmoduleTrackingBranch;
        use crate::project::SubmoduleUrl;
        use crate::project::TrackedRef;
        use crate::test_support;
        use crate::tui::app::App;
        use crate::tui::app::CargoPortToastAction;
        use crate::tui::input;
        use crate::tui::integration::AppGlobalAction;
        use crate::tui::integration::AppPaneId;
        use crate::tui::integration::CiRunsPane;
        use crate::tui::integration::FinderPane;
        use crate::tui::integration::GitPane;
        use crate::tui::integration::NavAction;
        use crate::tui::integration::PackagePane;
        use crate::tui::keymap;
        use crate::tui::keymap::CiRunsAction;
        use crate::tui::keymap::GitAction;
        use crate::tui::keymap::OutputAction;
        use crate::tui::keymap::PackageAction;
        use crate::tui::panes;
        use crate::tui::panes::CiData;
        use crate::tui::panes::CiEmptyState;
        use crate::tui::panes::DescriptionState;
        use crate::tui::panes::GitCheckout;
        use crate::tui::panes::GitData;
        use crate::tui::panes::HeadRelation;
        use crate::tui::panes::LintsData;
        use crate::tui::panes::LintsProjectKind;
        use crate::tui::panes::PackageData;
        use crate::tui::panes::PackageDeletion;
        use crate::tui::panes::PackagePresence;
        use crate::tui::panes::PackageVersion;
        use crate::tui::panes::PaneId;
        use crate::tui::panes::QuotaObservation;
        use crate::tui::panes::RemoteRow;
        use crate::tui::panes::RemoteRows;
        use crate::tui::panes::TargetsData;
        use crate::tui::render;
        use crate::tui::settings::SettingOption;
        use crate::tui::state::KeymapFilePath;

        const TAB_WALK_STEPS: usize = 6;
        const SINGLE_RUN_COUNT: usize = 1;
        const GLOBAL_SHORTCUTS_TEST_WIDTH: u16 = 100;
        const GLOBAL_SHORTCUTS_TEST_HEIGHT: u16 = 40;

        fn focus_app_pane_in_framework(app: &mut App, id: AppPaneId) {
            app.set_focus(FocusedPane::App(id));
        }

        fn flatten(spans: &[Span<'static>]) -> String {
            let mut out = String::new();
            for span in spans {
                out.push_str(&span.content);
            }
            out
        }

        fn assert_contains_in_order(text: &str, labels: &[&str]) {
            let mut start = 0;
            for label in labels {
                let Some(offset) = text[start..].find(label) else {
                    panic!("{label:?} missing or out of order in {text:?}");
                };
                start += offset + label.len();
            }
        }

        struct KeymapFixture<Guard> {
            app:                        Option<App>,
            keymap_path_override_guard: Option<Guard>,
            temp_dir:                   Option<TempDir>,
        }

        impl<Guard> KeymapFixture<Guard> {
            fn app(&self) -> &App {
                self.app
                    .as_ref()
                    .expect("keymap fixture app should be live")
            }

            fn app_mut(&mut self) -> &mut App {
                self.app
                    .as_mut()
                    .expect("keymap fixture app should be live")
            }

            #[allow(clippy::panic, reason = "tests require a resolved keymap path")]
            fn keymap_path(&self) -> &Path {
                match self.app().keymap.path() {
                    KeymapFilePath::Resolved(path) => path,
                    KeymapFilePath::Unavailable => panic!("keymap fixture path is unavailable"),
                }
            }
        }

        impl<Guard> Deref for KeymapFixture<Guard> {
            type Target = App;

            fn deref(&self) -> &Self::Target { self.app() }
        }

        impl<Guard> DerefMut for KeymapFixture<Guard> {
            fn deref_mut(&mut self) -> &mut Self::Target { self.app_mut() }
        }

        impl<Guard> Drop for KeymapFixture<Guard> {
            fn drop(&mut self) {
                drop(self.app.take());
                drop(self.keymap_path_override_guard.take());
                drop(self.temp_dir.take());
            }
        }

        fn keymap_fixture_with_config(
            projects: &[RootItem],
            cargo_port_config: &CargoPortConfig,
            toml: &str,
        ) -> KeymapFixture<impl Sized + use<>> {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            fs::write(&toml_path, toml).expect("write keymap toml");
            let keymap_path_override_guard = keymap::override_keymap_path_for_test(toml_path);
            let app = super::make_app_with_config(projects, cargo_port_config);
            KeymapFixture {
                app:                        Some(app),
                keymap_path_override_guard: Some(keymap_path_override_guard),
                temp_dir:                   Some(temp_dir),
            }
        }

        fn make_app_with_keymap_toml(
            projects: &[RootItem],
            toml: &str,
        ) -> KeymapFixture<impl Sized + use<>> {
            keymap_fixture_with_config(projects, &CargoPortConfig::default(), toml)
        }

        fn make_app_with_config_and_keymap_toml(
            projects: &[RootItem],
            cargo_port_config: &CargoPortConfig,
            toml: &str,
        ) -> KeymapFixture<impl Sized + use<>> {
            keymap_fixture_with_config(projects, cargo_port_config, toml)
        }

        fn app_returned_from_keymap_helper() -> KeymapFixture<impl Sized + use<>> {
            let project = super::make_project(Some("demo"), "~/demo");
            make_app_with_keymap_toml(&[project], "[output]\ncancel = \"Esc\"\n")
        }

        #[test]
        fn helper_returned_keymap_fixture_reloads_from_app_path() {
            let mut app = app_returned_from_keymap_helper();
            let toml_path = app.keymap_path().to_path_buf();

            assert!(
                toml_path.exists(),
                "fixture-owned keymap file should exist after helper return",
            );

            fs::write(&toml_path, "[output]\ncancel = \"q\"\n").expect("rewrite keymap toml");
            app.maybe_reload_keymap_from_disk();

            assert_eq!(
                app.framework_keymap
                    .key_for_toml_key(AppPaneId::Output, OutputAction::Cancel.toml_key()),
                Some(tui_pane::KeySequence::from(KeyBind {
                    code: KeyCode::Char('q'),
                    mods: KeyModifiers::NONE,
                })),
            );
        }

        fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
            let event = Event::Key(KeyEvent::new(code, modifiers));
            input::handle_event(app, &event);
        }

        fn open_framework_overlay(app: &mut App, action: FrameworkGlobalAction) {
            let keymap = Rc::clone(&app.framework_keymap);
            keymap.dispatch_framework_global(action, app);
        }

        fn buffer_text_sized(app: &mut App, width: u16, height: u16) -> String {
            app.ensure_visible_rows_cached();
            app.ensure_detail_cached();
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            terminal
                .draw(|frame| render::ui(frame, app))
                .expect("draw test frame");
            let area = terminal.size().expect("read test terminal size");
            let buffer = terminal.backend().buffer();
            let mut text = String::new();
            for y in 0..area.height {
                for x in 0..area.width {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            text
        }

        fn make_app_with_git_tabbable() -> App {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.panes.git.set_content(GitData {
                checkout: GitCheckout::Branch {
                    name:     "main".to_string(),
                    relation: HeadRelation::Default,
                },
                ..GitData::default()
            });
            app
        }

        fn package_data_no_version() -> PackageData {
            PackageData {
                deletion:                 PackageDeletion::Present,
                title:                    "Package".to_string(),
                name:                     "demo".to_string(),
                worktree_group_summary:   None,
                primary_section:          None,
                path:                     "~/demo".to_string(),
                version:                  PackageVersion::Manifest("0.1.0".to_string()),
                description:              DescriptionState::KnownEmpty,
                crates_io_rows:           Vec::new(),
                types:                    Some(vec![ProjectType::Library]),
                disk:                     DiskMeasurement::TotalOnly(1_048_576),
                stats_rows:               Vec::new(),
                test_rows:                Vec::new(),
                package_presence:         PackagePresence::Present,
                edition:                  None,
                license:                  None,
                homepage:                 None,
                repository:               None,
                out_of_tree_target_bytes: None,
                lint_display:             crate::tui::state::LintDisplay::default(),
                ci_display:               crate::tui::state::CiDisplay::default(),
            }
        }

        #[test]
        fn focused_app_panes_render_expected_pane_action_labels() {
            type Setup = fn(&mut App);
            let cases: &[(AppPaneId, &[&str], Setup)] = &[
                (AppPaneId::Package, &["activate"], |app| {
                    let mut data = package_data_no_version();
                    data.crates_io_rows = vec![("Version", "0.1.0".to_string())];
                    let position = panes::package_rows_from_data(&data)
                        .iter()
                        .position(|row| matches!(row, panes::PackageRow::CratesIo(_)))
                        .expect("the fixture has a crates.io row");
                    app.panes.package.set_content(data);
                    app.panes.package.viewport.set_pos(position);
                }),
                (AppPaneId::Git, &["activate"], |app| {
                    let quota = QuotaObservation::Observed(RateLimitQuota {
                        limit:     5000,
                        used:      42,
                        remaining: 4958,
                        reset_at:  None,
                    });
                    app.panes.git.set_content(GitData {
                        rate_limit_core: quota,
                        rate_limit_graphql: quota,
                        remotes: RemoteRows::Listed(vec![git_remote_with_url(
                            "https://github.com/natepiano/demo",
                        )]),
                        ..GitData::default()
                    });
                    app.panes.git.viewport.set_pos(2);
                }),
                (AppPaneId::Targets, &["run", "release"], |app| {
                    app.panes.targets.set_content(targets_data_with_binary());
                }),
                (AppPaneId::Lints, &["open", "del history"], |_| {}),
                // No git branch on this fixture, so the all/branch toggle is
                // hidden — only the always-on CiRuns actions render.
                (
                    AppPaneId::CiRuns,
                    &["open", "fetch more", "del cache"],
                    |app| {
                        app.ci.set_content(ci_data_with_runs(2));
                        app.ci.viewport.set_pos(0);
                    },
                ),
                (AppPaneId::Finder, &["go to", "close"], |_| {}),
            ];

            for (pane, expected_labels, setup) in cases {
                let project = super::make_project(Some("demo"), "~/demo");
                let mut app = make_app(&[project]);
                setup(&mut app);
                focus_app_pane_in_framework(&mut app, *pane);

                let palette = BarPalette::default();
                let bar = render_status_bar(
                    &FocusedPane::App(*pane),
                    &app,
                    &app.framework_keymap,
                    app.framework(),
                    &palette,
                );
                let pane_action = flatten(&bar.pane_action);

                for label in *expected_labels {
                    assert!(
                        pane_action.contains(label),
                        "{pane:?} bar must show label {label:?} (got {pane_action:?})",
                    );
                }
            }
        }

        #[test]
        fn package_activate_state_disabled_when_no_crates_version() {
            // `package_fields_from_data` omits the CratesIo row when
            // the crates.io release is still awaited, so no cursor position lands on a
            // row whose Activate dispatch does anything — the state must be
            // Disabled regardless of where the cursor sits.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            let data = package_data_no_version();
            app.panes.package.set_content(data);
            app.panes.package.viewport.set_pos(0);

            let pane = PackagePane;
            assert_eq!(
                pane.state(PackageAction::Activate, &app),
                ShortcutState::Disabled,
                "Activate must be Disabled with no crates.io rows — no actionable row exists",
            );
        }

        #[test]
        fn package_activate_state_enabled_on_crates_io_with_version() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            let mut data = package_data_no_version();
            data.crates_io_rows = vec![("version", "0.1.0".to_string())];
            let rows = panes::package_rows_from_data(&data);
            let crates_io_pos = rows
                .iter()
                .position(|row| matches!(row, panes::PackageRow::CratesIo(_)))
                .expect("crates.io row must appear for a Rust package with crates.io data");
            app.panes.package.set_content(data);
            app.panes.package.viewport.set_pos(crates_io_pos);

            let pane = PackagePane;
            assert_eq!(
                pane.state(PackageAction::Activate, &app),
                ShortcutState::Enabled,
                "Activate is Enabled on CratesIo when crates_version is known",
            );
        }

        fn git_remote_with_url(url: &str) -> RemoteRow {
            RemoteRow {
                name:            "origin".to_string(),
                icon:            "",
                display_url:     url.to_string(),
                branch:          "main".to_string(),
                tracked_ref:     TrackedRef::Untracked,
                status:          Comparison::NotCompared,
                full_url:        Some(url.to_string()),
                push_annotation: None,
            }
        }

        #[test]
        fn git_activate_state_disabled_when_cursor_not_on_remote() {
            // Default GitData has only the two rate-limit flat fields and no
            // remotes — the cursor at position 0 lands on a flat field whose
            // Activate dispatch is a no-op, so the state must be Disabled.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.panes.git.set_content(GitData::default());
            app.panes.git.viewport.set_pos(0);

            let pane = GitPane;
            assert_eq!(
                pane.state(GitAction::Activate, &app),
                ShortcutState::Disabled,
                "Activate must be Disabled on a flat field row — only Remote rows dispatch",
            );
        }

        #[test]
        fn git_activate_state_enabled_on_remote_with_url() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            let quota = QuotaObservation::Observed(RateLimitQuota {
                limit:     5000,
                used:      42,
                remaining: 4958,
                reset_at:  None,
            });
            let data = GitData {
                rate_limit_core: quota,
                rate_limit_graphql: quota,
                remotes: RemoteRows::Listed(vec![git_remote_with_url(
                    "https://github.com/natepiano/demo",
                )]),
                ..GitData::default()
            };
            // The observed quota adds two rows before the first remote row.
            let remote_pos = 2;
            app.panes.git.set_content(data);
            app.panes.git.viewport.set_pos(remote_pos);

            let pane = GitPane;
            assert_eq!(
                pane.state(GitAction::Activate, &app),
                ShortcutState::Enabled,
                "Activate is Enabled on a Remote row whose full_url is Some",
            );
        }

        fn ci_data_with_runs(count: usize) -> CiData {
            let runs = (0..count)
                .map(|i| CiRun {
                    run_id:          1 + i as u64,
                    created_at:      "2026-04-01T21:00:00-04:00".to_string(),
                    branch:          "main".to_string(),
                    url:             format!("https://example.com/run/{}", 1 + i),
                    ci_status:       CiStatus::Passed,
                    jobs:            Vec::new(),
                    wall_clock_secs: Some(17),
                    commit_title:    Some("commit".to_string()),
                    updated_at:      None,
                    fetched:         FetchStatus::Fetched,
                })
                .collect();
            CiData {
                runs,
                mode_label: None,
                current_branch: None,
                empty_state: CiEmptyState::NoRuns,
            }
        }

        fn lints_data_with_runs(count: usize) -> LintsData {
            let runs = (0..count)
                .map(|i| LintRun {
                    run_id:        format!("lint-{i}"),
                    started_at:    "2026-04-01T21:00:00-04:00".to_string(),
                    finished_at:   LintRunFinishTime::NotRecorded,
                    duration_ms:   LintRunDuration::NotRecorded,
                    status:        LintRunStatus::Passed,
                    commands:      Vec::new(),
                    archive_bytes: 0,
                })
                .collect();
            LintsData {
                runs,
                sizes: Vec::new(),
                phases: Vec::new(),
                owner_paths: Vec::new(),
                owner_of: Vec::new(),
                project_kind: LintsProjectKind::Rust,
            }
        }

        fn targets_data_with_binary() -> TargetsData {
            TargetsData {
                binaries: vec![crate::tui::panes::TargetEntry {
                    name:              "demo".to_string(),
                    display_name:      "demo".to_string(),
                    run_target_kind:   crate::tui::panes::RunTargetKind::Binary,
                    source:            crate::tui::panes::TargetSource::workspace_root(
                        "demo".into(),
                    ),
                    project_path:      super::test_path("~/demo"),
                    package_path:      super::test_path("~/demo"),
                    package_name:      "demo".to_string(),
                    src_path:          crate::project::AbsolutePath::from("/tmp/demo/src/main.rs"),
                    required_features: Vec::new(),
                }],
                examples: Vec::new(),
                benches:  Vec::new(),
            }
        }

        #[test]
        fn ci_runs_activate_visibility_hidden_at_eol() {
            // CiRuns `pane.visibility(Activate, ctx)` returns
            // `Visibility::Hidden` when the cursor is at or beyond the end of
            // the visible runs.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.ci.set_content(ci_data_with_runs(2));
            // Cursor at index == runs.len() — past the last run.
            app.ci.viewport.set_pos(2);

            let pane = CiRunsPane;
            assert_eq!(
                pane.visibility(CiRunsAction::Activate, &app),
                Visibility::Hidden,
                "Activate must be Hidden when cursor is past the visible runs",
            );
            assert_eq!(
                pane.visibility(CiRunsAction::FetchMore, &app),
                Visibility::Visible,
                "FetchMore stays Visible regardless of cursor position",
            );
        }

        #[test]
        fn ci_runs_activate_visibility_visible_on_run_row() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.ci.set_content(ci_data_with_runs(2));
            app.ci.viewport.set_pos(0);

            let pane = CiRunsPane;
            assert_eq!(
                pane.visibility(CiRunsAction::Activate, &app),
                Visibility::Visible,
                "Activate is Visible when cursor sits on a real run row",
            );
        }

        #[test]
        fn focused_project_list_bar_renders_pane_action_and_nav_slots() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            focus_app_pane_in_framework(&mut app, AppPaneId::ProjectList);

            let palette = BarPalette::default();
            let bar = render_status_bar(
                &FocusedPane::App(AppPaneId::ProjectList),
                &app,
                &app.framework_keymap,
                app.framework(),
                &palette,
            );
            let pane_action = flatten(&bar.pane_action);
            let nav = flatten(&bar.nav);

            // ProjectList keeps row expand/collapse keys active, but does not
            // spend bar space advertising them. Only the all pair lands in
            // the Nav region; no pane-local actions remain after Clean moved
            // to the global scope.
            assert!(
                pane_action.is_empty(),
                "ProjectList has no pane-local actions (got {pane_action:?})",
            );
            assert!(
                !nav.contains(" expand"),
                "ProjectList nav region must not show row expand help (got {nav:?})",
            );
            assert!(
                nav.contains("=/- all"),
                "ProjectList nav region must include the paired all row (got {nav:?})",
            );
            assert_contains_in_order(&nav, &["nav", "all"]);
            assert!(
                !nav.contains(" home") && !nav.contains(" end"),
                "ProjectList nav region must stay compact and omit Home/End rows (got {nav:?})",
            );
        }

        // ── Output (Mode::Navigable) ──────────────────────────────────────

        #[test]
        fn focused_output_bar_renders_select_all_and_close_labels() {
            // OutputPane is Navigable: the Nav region shows (the cursor scrolls
            // the buffer) alongside PaneAction, which carries the
            // OutputAction::SelectAll label "select all" and the Cancel label
            // "close". The vim visual-line toggle (`V`) is a built-in, not a
            // rebindable action, so it has no bar slot.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            focus_app_pane_in_framework(&mut app, AppPaneId::Output);

            let palette = BarPalette::default();
            let bar = render_status_bar(
                &FocusedPane::App(AppPaneId::Output),
                &app,
                &app.framework_keymap,
                app.framework(),
                &palette,
            );
            let pane_action = flatten(&bar.pane_action);
            let nav = flatten(&bar.nav);

            assert!(
                pane_action.contains("close"),
                "Output bar must show the Cancel label \"close\" (got {pane_action:?})",
            );
            assert!(
                pane_action.contains("select all"),
                "Output bar must show the SelectAll label \"select all\" (got {pane_action:?})",
            );
            assert!(
                !nav.is_empty(),
                "Navigable Output must surface the Nav region (got {nav:?})",
            );
        }

        #[test]
        fn output_cancel_label_tracks_state() {
            fn output_pane_action(app: &App) -> String {
                let palette = BarPalette::default();
                let bar = render_status_bar(
                    &FocusedPane::App(AppPaneId::Output),
                    app,
                    &app.framework_keymap,
                    app.framework(),
                    &palette,
                );
                flatten(&bar.pane_action)
            }

            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            // Stream output and render so the output pane is laid out and its
            // action bar populates, then focus it.
            app.inflight
                .set_example_output(vec!["line one".to_string()]);
            let _ = buffer_text_sized(&mut app, 120, 40);
            focus_app_pane_in_framework(&mut app, AppPaneId::Output);

            // Idle (no run): Esc closes the pane.
            let idle = output_pane_action(&app);
            assert!(
                idle.contains("close"),
                "idle cancel label is close (got {idle:?})"
            );

            // A run is streaming: Esc stops it.
            app.inflight.set_example_running(Some("demo".to_string()));
            let running = output_pane_action(&app);
            assert!(
                running.contains("stop") && !running.contains("close"),
                "running cancel label is stop (got {running:?})",
            );

            app.inflight.set_example_running(None);
            let idle_again = output_pane_action(&app);
            assert!(
                idle_again.contains("close"),
                "with no run the cancel label returns to close (got {idle_again:?})",
            );

            // A visual selection is active: Esc collapses it, so the label reads
            // "done" — taking priority over stop/close (it is the first thing Esc
            // does). The bar tracks the title's "(y copy · Esc done)".
            let live = app.inflight.example_output().to_vec();
            app.panes.output.toggle_visual(&live);
            assert!(app.panes.output.selection().is_visual());
            let selecting = output_pane_action(&app);
            assert!(
                selecting.contains("done") && !selecting.contains("close"),
                "with a visual selection the cancel label is done (got {selecting:?})",
            );
        }

        // ── Finder (Mode::TextInput when open) ────────────────────────────

        #[test]
        fn finder_pane_mode_navigable_when_closed() {
            let project = super::make_project(Some("demo"), "~/demo");
            let app = make_app(&[project]);
            let mode_fn = <FinderPane as Pane<App>>::mode();
            assert!(
                matches!(mode_fn(&app), Mode::Navigable),
                "Finder mode must be Navigable when overlay is closed",
            );
        }

        #[test]
        fn finder_text_input_inserts_char_into_query() {
            // When Finder is open, a typed letter goes through the framework's
            // TextInput handler and into the search query — vim mode is bypassed
            // by Mode::TextInput. We exercise the handler directly via the `fn`
            // pointer carried inside `Mode::TextInput(...)`.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.overlays.open_finder();

            let mode = <FinderPane as Pane<App>>::mode()(&app);
            let Mode::TextInput(handler) = mode else {
                panic!("expected Mode::TextInput when finder is open");
            };
            handler(KeyBind::from('k'), &mut app);

            assert_eq!(
                app.project_list.finder.query, "k",
                "TextInput handler must insert the typed character into the query",
            );
        }

        #[test]
        fn focused_finder_open_bar_suppresses_all_regions() {
            // Open Finder → Mode::TextInput suppresses every bar region.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.overlays.open_finder();
            focus_app_pane_in_framework(&mut app, AppPaneId::Finder);

            let palette = BarPalette::default();
            let bar = render_status_bar(
                &FocusedPane::App(AppPaneId::Finder),
                &app,
                &app.framework_keymap,
                app.framework(),
                &palette,
            );

            assert!(
                flatten(&bar.nav).is_empty(),
                "Mode::TextInput must suppress Nav (got {:?})",
                flatten(&bar.nav),
            );
            assert!(
                flatten(&bar.pane_action).is_empty(),
                "Mode::TextInput must suppress PaneAction (got {:?})",
                flatten(&bar.pane_action),
            );
            assert!(
                flatten(&bar.global).is_empty(),
                "Mode::TextInput must suppress Global (got {:?})",
                flatten(&bar.global),
            );
            let cargo_port_right = render::cargo_port_right_text_for_test(&app, &bar.global);
            assert!(
                cargo_port_right.is_empty(),
                "cargo-port global override must preserve TextInput global suppression (got {cargo_port_right:?})",
            );
        }

        // ── AppGlobalAction four-variant bar snapshots ────────────────────

        #[test]
        fn focused_package_bar_renders_every_app_global() {
            // Walks `AppGlobalAction::ALL` so adding a variant automatically
            // extends the assertion. Previously hardcoded `{find, editor,
            // terminal, rescan}` and silently stayed green after `Clean` was
            // added but missed from the status-line strip — that is the bug
            // class this test now guards against, paired with the const checks
            // in `tui::render`.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.panes.package.set_content(package_data_no_version());
            focus_app_pane_in_framework(&mut app, AppPaneId::Package);

            let palette = BarPalette::default();
            let bar = render_status_bar(
                &FocusedPane::App(AppPaneId::Package),
                &app,
                &app.framework_keymap,
                app.framework(),
                &palette,
            );
            let global = flatten(&bar.global);

            for variant in AppGlobalAction::ALL {
                let label = variant.bar_label();
                assert!(
                    global.contains(label),
                    "Global region must include AppGlobalAction::{variant:?} \
                     label {label:?} (got {global:?})",
                );
            }
        }

        #[test]
        fn focused_package_status_line_collapses_globals_to_shortcuts_help() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.panes.package.set_content(package_data_no_version());
            focus_app_pane_in_framework(&mut app, AppPaneId::Package);

            let global = render::cargo_port_global_text_for_test(&app);

            assert_contains_in_order(&global, &["?", "shortcuts"]);
            assert!(
                !global.contains("finder")
                    && !global.contains("editor")
                    && !global.contains("quit"),
                "normal app-pane global strip should advertise only the shortcut viewer (got {global:?})",
            );
        }

        // ── Base-pane navigation routed through framework keymap ──────────

        /// `Ctrl-f` and `Ctrl-b` page the project list through the framework navigation scope.
        /// These motions require `ArrowsAndVim` and cannot be rebound.
        #[test]
        fn ctrl_b_and_ctrl_f_page_the_project_list() {
            let projects: Vec<_> = (0..40)
                .map(|i| super::make_project(Some("p"), &format!("~/p{i}")))
                .collect();
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = make_app_with_config_and_keymap_toml(&projects, &cargo_port_config, "");
            let _ = buffer_text_sized(&mut app, 120, 30);
            assert_eq!(app.project_list.cursor(), 0);

            press(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
            let after_ctrl_f = app.project_list.cursor();
            assert!(after_ctrl_f > 0, "Ctrl-f paged down (got {after_ctrl_f})");

            press(&mut app, KeyCode::Char('b'), KeyModifiers::CONTROL);
            assert!(
                app.project_list.cursor() < after_ctrl_f,
                "Ctrl-b paged up from {after_ctrl_f}",
            );
        }

        #[test]
        fn navigation_action_rebound_to_j_moves_cursor_down() {
            let projects = vec![
                super::make_project(Some("alpha"), "~/alpha"),
                super::make_project(Some("beta"), "~/beta"),
            ];
            let mut app = make_app_with_keymap_toml(&projects, "[navigation]\ndown = \"j\"\n");
            let baseline = app.project_list.cursor();

            let event = Event::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE));
            input::handle_event(&mut app, &event);

            assert_eq!(
                app.project_list.cursor(),
                baseline + 1,
                "cursor must advance after `'j'` resolves to NavAction::Down",
            );
        }

        /// A stale on-disk keymap with `home = ""` must NOT unbind Home — the
        /// framework owns the navigation defaults and an empty value keeps the
        /// compiled default. This is the original live bug: an empty entry left
        /// over from an older keymap silently disabled Home/End at startup.
        #[test]
        fn empty_navigation_entry_keeps_the_compiled_default() {
            let projects = vec![
                super::make_project(Some("alpha"), "~/alpha"),
                super::make_project(Some("beta"), "~/beta"),
                super::make_project(Some("gamma"), "~/gamma"),
            ];
            let mut app = make_app_with_keymap_toml(&projects, "[navigation]\nhome = \"\"\n");

            // Move down so Home has somewhere to return from.
            for _ in 0..2 {
                input::handle_event(
                    &mut app,
                    &Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
                );
            }
            assert!(app.project_list.cursor() > 0, "cursor moved down");

            input::handle_event(
                &mut app,
                &Event::Key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE)),
            );

            assert_eq!(
                app.project_list.cursor(),
                0,
                "Home stays bound to its compiled default despite the empty TOML entry",
            );
        }

        /// Reloading exactly what the TOML writer emits — named page keys and
        /// empty half-page entries — with vim mode on must layer the vim Ctrl
        /// motions back on without tripping the build-time cross-action
        /// collision check. The page keys keep their named default; `Ctrl-b/f`
        /// and `Ctrl-u/d` arrive only as vim extras; empty half-page entries
        /// keep the (empty) compiled default rather than erroring.
        #[test]
        fn generated_navigation_defaults_round_trip_without_collision() {
            let projects = vec![super::make_project(Some("alpha"), "~/alpha")];
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let app = make_app_with_config_and_keymap_toml(
                &projects,
                &cargo_port_config,
                "[navigation]\n\
                 page_up = \"pageup\"\n\
                 page_down = \"pagedown\"\n\
                 half_page_up = \"\"\n\
                 half_page_down = \"\"\n",
            );

            let nav = app
                .framework_keymap
                .navigation()
                .expect("navigation scope is registered");

            assert_eq!(
                nav.action_for(&KeyBind::from(KeyCode::PageUp)),
                Some(NavAction::PageUp),
            );
            assert_eq!(nav.action_for(&KeyBind::ctrl('b')), Some(NavAction::PageUp));
            assert_eq!(
                nav.action_for(&KeyBind::ctrl('f')),
                Some(NavAction::PageDown)
            );
            assert_eq!(
                nav.action_for(&KeyBind::ctrl('u')),
                Some(NavAction::HalfPageUp)
            );
            assert_eq!(
                nav.action_for(&KeyBind::ctrl('d')),
                Some(NavAction::HalfPageDown),
            );
        }

        /// Vim navigation keys drive the output pane through the shared viewport
        /// navigation — `k` scrolls up off the tail (freezing the view), `j` and
        /// `G` return to the tail (resuming follow) — with no output-specific
        /// motion code.
        #[test]
        fn output_pane_navigates_with_vim_keys() {
            let projects = vec![super::make_project(Some("alpha"), "~/alpha")];
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = make_app_with_config_and_keymap_toml(&projects, &cargo_port_config, "");
            app.set_example_output((0..30).map(|i| format!("line {i}")).collect());
            // Render once so the viewport learns its length and visible rows.
            let _ = buffer_text_sized(&mut app, 120, 20);

            assert_eq!(app.focused_pane_id(), PaneId::Output);
            assert!(
                app.panes.output.is_following(),
                "the view opens following the streaming tail",
            );

            press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
            let _ = buffer_text_sized(&mut app, 120, 20);
            assert!(
                !app.panes.output.is_following(),
                "`k` scrolls up off the tail and freezes the view",
            );

            press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
            let _ = buffer_text_sized(&mut app, 120, 20);
            assert!(
                app.panes.output.is_following(),
                "`j` back at the tail resumes following",
            );

            // Scroll up again, then `G` jumps to the tail and follows.
            press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
            press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);
            let _ = buffer_text_sized(&mut app, 120, 20);
            assert!(!app.panes.output.is_following());
            press(&mut app, KeyCode::Char('G'), KeyModifiers::NONE);
            let _ = buffer_text_sized(&mut app, 120, 20);
            assert!(
                app.panes.output.is_following(),
                "`G` jumps to the tail and resumes following",
            );
        }

        #[test]
        fn generated_home_end_entries_do_not_disable_vim_home_end_navigation() {
            let projects = vec![
                super::make_project(Some("alpha"), "~/alpha"),
                super::make_project(Some("beta"), "~/beta"),
                super::make_project(Some("gamma"), "~/gamma"),
            ];
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = make_app_with_config_and_keymap_toml(
                &projects,
                &cargo_port_config,
                "[navigation]\nhome = \"home\"\nend = \"end\"\n",
            );

            app.project_list.set_cursor(2);
            press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
            assert_eq!(app.project_list.cursor(), 2);
            press(&mut app, KeyCode::Char('g'), KeyModifiers::NONE);
            assert_eq!(app.project_list.cursor(), 0);

            press(&mut app, KeyCode::Char('G'), KeyModifiers::NONE);
            assert_eq!(app.project_list.cursor(), 2);
        }

        /// The framework dispatches `ProjectListAction::ExpandRow` through its project list scope.
        /// Binding it to `Tab` expands the current row when `GlobalAction::NextPane` uses another
        /// key.
        #[test]
        fn project_list_action_expand_row_rebound_to_tab_expands() {
            let tmp = tempfile::tempdir().expect("tempdir");
            let root_dir = tmp.path().join("repo");
            let sub_dir = root_dir.join("submod");
            fs::create_dir_all(&sub_dir).expect("create_dir_all");
            let root_path = root_dir.to_string_lossy().to_string();
            let sub_path = sub_dir.to_string_lossy().to_string();

            let project = super::make_project(Some("repo"), &root_path);
            let mut app = make_app_with_keymap_toml(
                &[project],
                "[global]\nnext_pane = \"F12\"\n[project_list]\nexpand_row = \"Tab\"\n",
            );

            let root_info = app
                .project_list
                .at_path_mut(Path::new(&root_path))
                .expect_found("root info");
            root_info.submodules.push(Submodule {
                name:          "submod".to_string(),
                path:          crate::project::AbsolutePath::from(sub_path),
                relative_path: "submod".to_string(),
                url:           SubmoduleUrl::Unspecified,
                branch:        SubmoduleTrackingBranch::Unspecified,
                commit:        PinnedCommit::Absent,
                project_info:  crate::project::ProjectInfo::default(),
                git_repo:      SubmoduleRepoEnrichment::NotAttached,
            });
            app.ensure_visible_rows_cached();
            app.project_list.set_cursor(0);
            let baseline_rows = app.project_list.row_count();

            let event = Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
            input::handle_event(&mut app, &event);
            app.ensure_visible_rows_cached();

            assert!(
                app.project_list.row_count() > baseline_rows,
                "expanding the parent must reveal additional rows (was {baseline_rows}, now {})",
                app.project_list.row_count(),
            );
        }

        // ── Output structural cancel uses framework keymap ────────────────

        fn assert_output_cancel_binding(
            keymap_toml: &str,
            key: KeyCode,
            starting_focus: Option<PaneId>,
            expected_focus: Option<PaneId>,
        ) {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], keymap_toml);
            if let Some(focus) = starting_focus {
                app.set_focus_to_pane(focus);
            }
            let focus_before = app.focused_pane_id();
            app.inflight.example_output_mut().push("line".to_string());

            let event = Event::Key(KeyEvent::new(key, KeyModifiers::NONE));
            input::handle_event(&mut app, &event);

            assert_eq!(app.inflight.example_output(), [] as [String; 0]);
            assert_eq!(
                app.focused_pane_id(),
                expected_focus.unwrap_or(focus_before),
                "unexpected focus after structural output cancel",
            );
        }

        #[test]
        fn output_cancel_bindings_clear_output_and_handle_focus() {
            for (toml, key, starting_focus, expected_focus) in [
                ("[output]\ncancel = \"q\"\n", KeyCode::Char('q'), None, None),
                (
                    "[output]\ncancel = \"q\"\n",
                    KeyCode::Char('q'),
                    Some(PaneId::Output),
                    Some(PaneId::Targets),
                ),
                (
                    "[output]\ncancel = [\"Esc\", \"q\"]\n",
                    KeyCode::Esc,
                    None,
                    None,
                ),
                (
                    "[output]\ncancel = [\"Esc\", \"q\"]\n",
                    KeyCode::Char('q'),
                    None,
                    None,
                ),
            ] {
                assert_output_cancel_binding(toml, key, starting_focus, expected_focus);
            }
        }

        #[test]
        fn output_stop_submission_consumes_esc_even_if_global_quit_is_esc() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], "[global]\nquit = \"Esc\"\n");
            app.inflight
                .set_example_output(vec!["line one".to_string()]);
            app.inflight.set_example_running(Some("demo".to_string()));

            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

            assert!(
                !app.framework.quit_requested(),
                "stopping output must not also request cargo-port quit",
            );
            assert!(matches!(
                app.inflight.owned_run_termination(),
                crate::tui::state::OwnedRunTermination::RequestPending { .. }
            ));
            assert!(
                !app.inflight
                    .example_output()
                    .iter()
                    .any(|line| line == "── killed ──"),
                "submission alone must not claim the actor sent a signal",
            );
        }

        #[test]
        fn esc_with_finder_open_closes_finder_and_keeps_run_going() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], "");
            app.inflight
                .set_example_output(vec!["line one".to_string()]);
            app.inflight.set_example_running(Some("demo".to_string()));
            input::open_finder(&mut app);

            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

            assert!(
                !app.overlays.is_finder_open(),
                "Esc should close the finder"
            );
            assert!(app.inflight.example_running().is_some());
            assert!(!matches!(
                app.inflight.owned_run_termination(),
                crate::tui::state::OwnedRunTermination::RequestPending { .. }
            ));
        }

        // ── Keymap UI backed by framework keymap ──────────────────────────

        #[test]
        fn framework_keymap_template_matches_golden_file() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path);
            let project = super::make_project(Some("demo"), "~/demo");
            let app = make_app(&[project]);
            let keymap = Rc::clone(&app.framework_keymap);
            let generated = tui_pane::keymap_toml(&app, &keymap);
            let expected = include_str!("../../../tests/assets/default-keymap.toml");

            assert_eq!(
                test_support::normalize_line_endings(&generated),
                test_support::normalize_line_endings(expected),
            );
        }

        #[test]
        fn keymap_template_omits_generated_vim_bindings() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let app = make_app_with_config_and_keymap_toml(&[project], &cargo_port_config, "");

            let keymap = Rc::clone(&app.framework_keymap);
            let generated = tui_pane::keymap_toml(&*app, &keymap);

            assert!(generated.contains("down           = \"down\""));
            assert!(generated.contains("left           = \"left\""));
            assert!(generated.contains("collapse_row = \"left\""));
            assert!(generated.contains("expand_row   = \"right\""));
            assert!(!generated.contains("[\"down\", \"j\"]"));
            assert!(!generated.contains("[\"left\", \"h\"]"));
            assert!(!generated.contains("[\"shift-left\", \"h\"]"));
            assert!(!generated.contains("[\"shift-right\", \"l\"]"));
        }

        #[test]
        fn startup_warns_for_ignored_reserved_vim_keymap_bindings() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let app = make_app_with_config_and_keymap_toml(
                &[project],
                &cargo_port_config,
                "[project_list]\ncollapse_row = [\"shift-left\", \"h\"]\nexpand_row = [\"shift-right\", \"l\"]\n",
            );

            let warnings = app
                .framework
                .toasts
                .active_now()
                .into_iter()
                .filter(|toast| toast.title() == "Keymap warnings")
                .collect::<Vec<_>>();

            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].body().contains("project_list.expand_row"));
            assert!(warnings[0].body().contains("project_list.collapse_row"));
            assert!(!warnings[0].body().contains("using defaults"));
        }

        #[test]
        fn keymap_ui_save_preserves_framework_owned_scopes() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            fs::write(
                &toml_path,
                "[output]\ncancel = \"q\"\n\
                 [finder]\nactivate = \"Tab\"\n\
                 [overlay]\nstart_edit = \"F2\"\n",
            )
            .expect("write keymap toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path.clone());
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            let keymap = Rc::clone(&app.framework_keymap);
            tui_pane::save_keymap_to_disk(&mut app, &keymap);
            let saved = fs::read_to_string(&toml_path).expect("read keymap toml");

            assert!(saved.contains("[finder]"));
            assert!(saved.contains("activate = \"tab\""));
            assert!(saved.contains("[output]"));
            // The output scope now aligns its keys (select_linewise is wider), so
            // match the preserved cancel binding without depending on padding.
            assert!(
                saved
                    .lines()
                    .any(|line| line.starts_with("cancel") && line.contains("\"q\"")),
                "custom output cancel binding must be preserved (got {saved:?})",
            );
            assert!(saved.contains("[overlay]"));
            assert!(saved.contains("start_edit = \"f2\""));
        }

        fn keymap_warning_text(app: &App) -> Vec<String> {
            app.framework
                .toasts
                .active_now()
                .into_iter()
                .filter(|toast| toast.title() == "Keymap warnings")
                .map(|toast| toast.body().to_owned())
                .collect()
        }

        fn assert_old_keymap(entry: &str, expected: &str) {
            let clean = include_str!("../../../tests/assets/default-keymap.toml");
            let old = clean
                .replace("[navigation]", &format!("{entry}\n[navigation]"))
                .replace(
                    "[output]\ncancel     = \"escape\"",
                    "[output]\ncancel = \"z\"",
                );
            let assert_binding = |app: &App| {
                assert_eq!(
                    app.framework_keymap
                        .key_for_toml_key(AppPaneId::Output, OutputAction::Cancel.toml_key()),
                    Some(tui_pane::KeySequence::from(KeyBind::from('z'))),
                );
            };
            let mut app = make_app_with_keymap_toml(&[], clean);
            fs::write(app.keymap_path(), &old).expect("write old keymap");
            app.maybe_reload_keymap_from_disk();
            assert_binding(&app);
            assert_eq!(keymap_warning_text(&app), [expected], "live reload");

            fs::write(app.keymap_path(), clean).expect("restore clean keymap");
            app.maybe_reload_keymap_from_disk();
            let after_exit = std::time::Instant::now() + std::time::Duration::from_secs(1);
            app.framework.toasts.prune(after_exit);
            assert_eq!(keymap_warning_text(&app), Vec::<String>::new());
            drop(app);

            let app = make_app_with_keymap_toml(&[], &old);
            assert_binding(&app);
            assert_eq!(keymap_warning_text(&app), [expected], "startup");
        }

        #[test]
        fn old_keymap_action_warns_at_startup_and_reload() {
            assert_old_keymap(
                "sccache_stats = \"S\"",
                "unknown action 'sccache_stats' in [global] (ignored)",
            );
        }

        #[test]
        fn old_keymap_scope_warns_at_startup_and_reload() {
            assert_old_keymap(
                "[sccache]\ncancel = \"escape\"",
                "unknown scope [sccache] (ignored)",
            );
        }

        #[test]
        fn external_keymap_reload_updates_framework_owned_scope() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            fs::write(&toml_path, "[output]\ncancel = \"Esc\"\n").expect("write keymap toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path.clone());
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            fs::write(
                &toml_path,
                "[output]\ncancel = \"q\"\n[finder]\nactivate = \"Tab\"\n",
            )
            .expect("rewrite keymap toml");
            app.maybe_reload_keymap_from_disk();

            assert_eq!(
                app.framework_keymap
                    .key_for_toml_key(AppPaneId::Output, OutputAction::Cancel.toml_key()),
                Some(tui_pane::KeySequence::from(KeyBind {
                    code: KeyCode::Char('q'),
                    mods: KeyModifiers::NONE,
                })),
            );
        }

        #[test]
        fn external_keymap_reload_missing_actions_does_not_rewrite_file() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            let keymap_path_guard = keymap::override_keymap_path_for_test(toml_path.clone());
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            let keymap = Rc::clone(&app.framework_keymap);
            tui_pane::save_keymap_to_disk(&mut app, &keymap);
            let edited = "[output]\n# cancel = \"Esc\"\n";
            fs::write(&toml_path, edited).expect("rewrite keymap toml");

            app.maybe_reload_keymap_from_disk();

            let saved = fs::read_to_string(&toml_path).expect("read keymap toml");
            assert_eq!(saved, edited);
            assert!(
                app.framework
                    .toasts
                    .active_now()
                    .iter()
                    .any(|toast| toast.title() == "Keymap warnings"),
                "missing entries should warn without rewriting the user's in-progress edit"
            );
            drop(keymap_path_guard);
        }

        #[test]
        fn legacy_project_list_removed_actions_migrate_before_framework_load() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            fs::write(
                &toml_path,
                "[project_list]\nopen_editor = \"E\"\nrescan = \"Ctrl+r\"\n",
            )
            .expect("write keymap toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path.clone());
            let project = super::make_project(Some("demo"), "~/demo");
            let app = make_app(&[project]);

            let globals = app
                .framework_keymap
                .globals::<AppGlobalAction>()
                .expect("app globals registered");
            assert_eq!(
                globals.action_for(&KeyBind::from('E')),
                Some(AppGlobalAction::OpenEditor),
            );
            assert_eq!(
                globals.action_for(&KeyBind::ctrl('r')),
                Some(AppGlobalAction::Rescan),
            );

            let saved = fs::read_to_string(&toml_path).expect("read migrated keymap toml");
            let table: Table = saved.parse().expect("parse migrated keymap toml");
            let project_list = table
                .get("project_list")
                .and_then(toml::Value::as_table)
                .expect("project_list table");
            assert!(!project_list.contains_key("open_editor"));
            assert!(!project_list.contains_key("rescan"));
            let global = table
                .get("global")
                .and_then(toml::Value::as_table)
                .expect("global table");
            assert_eq!(
                global.get("open_editor").and_then(toml::Value::as_str),
                Some("E"),
            );
            assert_eq!(
                global.get("rescan").and_then(toml::Value::as_str),
                Some("ctrl-r"),
            );
        }

        #[test]
        fn legacy_project_list_removed_action_does_not_override_framework_global() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            fs::write(
                &toml_path,
                "[global]\nopen_editor = \"E\"\n[project_list]\nopen_editor = \"Enter\"\n",
            )
            .expect("write keymap toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path);
            let project = super::make_project(Some("demo"), "~/demo");
            let app = make_app(&[project]);

            let globals = app
                .framework_keymap
                .globals::<AppGlobalAction>()
                .expect("app globals registered");
            assert_eq!(
                globals.action_for(&KeyBind::from('E')),
                Some(AppGlobalAction::OpenEditor),
            );
            assert_ne!(
                globals.action_for(&KeyBind::from(KeyCode::Enter)),
                Some(AppGlobalAction::OpenEditor),
            );
        }

        #[test]
        fn keymap_popup_keeps_legacy_global_shortcuts_layout() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path);
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenKeymap);

            let text = buffer_text_sized(&mut app, 120, 80);

            assert_contains_in_order(
                &text,
                &[
                    "Global Navigation:",
                    "Next pane",
                    "Global Shortcuts:",
                    "Dismiss overlay / output",
                    "Open finder",
                    "Open keymap viewer",
                    "Show global shortcuts",
                ],
            );
            // Asserted apart from the run above rather than at the end
            // of it: the overlay draws its sections in columns where
            // the popup has room, so a section in the next column is
            // read out of the buffer ahead of the foot of this one.
            assert!(
                text.contains("Project List:"),
                "the app's own pane sections must still be listed",
            );
            assert!(
                !text.contains("App Global Shortcuts:"),
                "app-owned globals must stay merged into the legacy Global Shortcuts section",
            );
        }

        #[test]
        fn global_shortcuts_overlay_opens_with_question_mark_and_esc_closes() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            press(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);

            assert_eq!(
                app.framework.overlay(),
                Some(tui_pane::FrameworkOverlayId::GlobalShortcuts)
            );

            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

            assert_eq!(app.framework.overlay(), None);
        }

        #[test]
        fn csi_u_shifted_question_mark_opens_global_shortcuts_overlay() {
            for character in ['/', '?'] {
                let project = super::make_project(Some("demo"), "~/demo");
                let mut app = make_app(&[project]);

                press(&mut app, KeyCode::Char(character), KeyModifiers::SHIFT);

                assert_eq!(
                    app.framework.overlay(),
                    Some(FrameworkOverlayId::GlobalShortcuts),
                    "CSI-u character form {character:?} should match the ? binding"
                );
            }
        }

        #[test]
        fn global_shortcuts_overlay_renders_all_global_shortcuts() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenGlobalShortcuts);

            let text = buffer_text_sized(
                &mut app,
                GLOBAL_SHORTCUTS_TEST_WIDTH,
                GLOBAL_SHORTCUTS_TEST_HEIGHT,
            );

            assert_contains_in_order(
                &text,
                &[
                    "Global Shortcuts",
                    "Global Navigation:",
                    "Next pane",
                    "Global Shortcuts:",
                    "Open finder",
                    "Quit",
                    "Show global shortcuts",
                ],
            );
            assert!(
                text.contains("▸ Next pane"),
                "the current global action should render as selected",
            );
            assert!(
                !text.contains("1 of"),
                "the one-row-taller popup should fit the complete global list",
            );
            assert_eq!(
                app.framework
                    .global_shortcuts_pane
                    .viewport()
                    .scroll_offset(),
                0,
            );
        }

        #[test]
        fn enter_remaps_the_selected_global_shortcut() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], "");
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenGlobalShortcuts);
            let _ = buffer_text_sized(
                &mut app,
                GLOBAL_SHORTCUTS_TEST_WIDTH,
                GLOBAL_SHORTCUTS_TEST_HEIGHT,
            );

            press(&mut app, KeyCode::Down, KeyModifiers::NONE);
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

            assert_eq!(app.framework.overlay(), Some(FrameworkOverlayId::Keymap),);
            assert!(app.framework.keymap_pane.is_awaiting());

            press(&mut app, KeyCode::F(12), KeyModifiers::NONE);

            assert_eq!(
                app.framework_keymap
                    .framework_globals()
                    .action_for(&KeyBind::from(KeyCode::F(12))),
                Some(FrameworkGlobalAction::PrevPane),
            );
        }

        #[test]
        fn global_shortcuts_overlay_scrolls_with_vim_navigation() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = make_app_with_config_and_keymap_toml(&[project], &cargo_port_config, "");
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenGlobalShortcuts);
            let _ = buffer_text_sized(&mut app, GLOBAL_SHORTCUTS_TEST_WIDTH, 16);

            for _ in 0..20 {
                press(&mut app, KeyCode::Char('j'), KeyModifiers::NONE);
            }
            let _ = buffer_text_sized(&mut app, GLOBAL_SHORTCUTS_TEST_WIDTH, 16);

            let viewport = app.framework.global_shortcuts_pane.viewport();
            assert!(
                viewport.pos() > 0,
                "vim down navigation should move the cursor"
            );
            assert!(
                viewport.scroll_offset() > 0,
                "the second shortcuts page should become visible"
            );
        }

        #[test]
        fn lint_pause_shortcuts_dispatch_over_global_shortcuts_overlay() {
            let cache_dir = tempfile::tempdir().expect("create lint cache tempdir");
            let project = super::make_project(Some("demo"), "~/demo");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.cache.root = cache_dir.path().to_string_lossy().to_string();
            cargo_port_config.lint.enabled = LintIndicator::Enabled;
            cargo_port_config.lint.include = vec!["demo".to_string()];
            let mut app = super::make_app_with_lint_runtime(&[project], &cargo_port_config);
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenGlobalShortcuts);

            press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
            assert!(matches!(
                app.confirmation_modal_state(),
                super::super::ConfirmationModalState::Open {
                    action: super::super::ConfirmAction::PauseLintProject(_),
                    ..
                }
            ));
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(matches!(
                app.confirmation_modal_state(),
                super::super::ConfirmationModalState::Closed
            ));
            assert_eq!(
                app.framework.overlay(),
                Some(FrameworkOverlayId::GlobalShortcuts),
                "Esc closes only the confirmation; the framework overlay remains open"
            );

            press(&mut app, KeyCode::Char(' '), KeyModifiers::SHIFT);
            assert!(matches!(
                app.confirmation_modal_state(),
                super::super::ConfirmationModalState::Open {
                    action: super::super::ConfirmAction::PauseAllLints,
                    ..
                }
            ));
            drop(app);
        }

        #[test]
        fn keymap_popup_renders_framework_overflow_affordance() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let toml_path = temp_dir.path().join("keymap.toml");
            let _keymap_path = keymap::override_keymap_path_for_test(toml_path);
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenKeymap);

            let text = buffer_text_sized(&mut app, 120, 18);

            assert!(text.contains("Keymap"));
            assert!(
                text.contains("1 of"),
                "keymap overlay should render the framework-owned overflow marker"
            );
        }

        // ── Framework-owned live tab cycle ────────────────────────────────

        #[test]
        fn tab_from_package_lands_on_git_when_lang_is_unavailable() {
            let mut app = make_app_with_git_tabbable();
            app.set_focus(FocusedPane::App(AppPaneId::Package));

            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(app.framework().focused(), &FocusedPane::App(AppPaneId::Git),);
        }

        #[test]
        fn repeated_tab_never_lands_on_unavailable_lang() {
            let mut app = make_app_with_git_tabbable();
            app.set_focus(FocusedPane::App(AppPaneId::Package));

            for step in 0..TAB_WALK_STEPS {
                press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
                assert_ne!(app.focused_pane_id(), PaneId::Lang, "step {step}");
            }
        }

        #[test]
        fn shift_tab_skips_unavailable_panes_in_reverse() {
            let mut app = make_app_with_git_tabbable();
            app.set_focus(FocusedPane::App(AppPaneId::Cpu));

            press(&mut app, KeyCode::Tab, KeyModifiers::SHIFT);

            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(app.framework().focused(), &FocusedPane::App(AppPaneId::Git),);
        }

        #[test]
        fn output_active_excludes_diagnostics_and_reaches_output() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.panes.targets.set_content(targets_data_with_binary());
            app.lint.set_content(lints_data_with_runs(SINGLE_RUN_COUNT));
            app.ci.set_content(ci_data_with_runs(SINGLE_RUN_COUNT));
            app.inflight.example_output_mut().push("line".to_string());
            app.set_focus(FocusedPane::App(AppPaneId::Targets));

            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

            assert_eq!(app.focused_pane_id(), PaneId::Output);
            assert_eq!(
                app.framework().focused(),
                &FocusedPane::App(AppPaneId::Output),
            );
        }

        #[test]
        fn rebound_next_pane_uses_framework_filtered_tab_cycle() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], "[global]\nnext_pane = \"F8\"\n");
            app.panes.git.set_content(GitData {
                checkout: GitCheckout::Branch {
                    name:     "main".to_string(),
                    relation: HeadRelation::Default,
                },
                ..GitData::default()
            });
            app.set_focus(FocusedPane::App(AppPaneId::Package));

            press(&mut app, KeyCode::F(8), KeyModifiers::NONE);

            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(app.framework().focused(), &FocusedPane::App(AppPaneId::Git),);
        }

        #[test]
        fn settings_text_input_esc_wins_over_output_cancel_preflight() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenSettings);
            app.framework
                .settings_pane
                .select_row(SettingOption::CiRunCount as usize);
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            app.inflight.example_output_mut().push("line".to_string());

            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

            assert!(
                !app.inflight.example_output().is_empty(),
                "settings edit cancel must not clear example output",
            );
            assert!(
                !app.framework.settings_pane.is_editing(),
                "Esc must still leave settings edit mode",
            );
        }

        #[test]
        fn framework_overlay_esc_wins_over_output_cancel_preflight() {
            let overlays = [
                (
                    FrameworkGlobalAction::OpenSettings,
                    FrameworkOverlayId::Settings,
                ),
                (
                    FrameworkGlobalAction::OpenKeymap,
                    FrameworkOverlayId::Keymap,
                ),
                (
                    FrameworkGlobalAction::OpenGlobalShortcuts,
                    FrameworkOverlayId::GlobalShortcuts,
                ),
            ];

            for (action, overlay) in overlays {
                let project = super::make_project(Some("demo"), "~/demo");
                let mut app = make_app(&[project]);
                app.inflight.example_output_mut().push("line".to_string());
                open_framework_overlay(&mut app, action);
                assert_eq!(app.framework.overlay(), Some(overlay));

                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);

                assert_eq!(app.framework.overlay(), None);
                assert_eq!(app.inflight.example_output().len(), 1);
                assert_eq!(
                    app.inflight.example_output().first().map(String::as_str),
                    Some("line"),
                );
            }
        }

        // ── Overlay input/render ownership ────────────────────────────────

        #[test]
        fn finder_cancel_rebind_closes_finder_through_production_input() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], "[finder]\ncancel = \"q\"\n");
            input::open_finder(&mut app);

            press(&mut app, KeyCode::Char('q'), KeyModifiers::NONE);

            assert!(!app.overlays.is_finder_open());
            assert_eq!(app.project_list.finder.query, "");
        }

        #[test]
        fn finder_text_input_keeps_vim_k_as_query_text() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = super::make_app_with_config(&[project], &cargo_port_config);
            input::open_finder(&mut app);

            press(&mut app, KeyCode::Char('k'), KeyModifiers::NONE);

            assert_eq!(app.project_list.finder.query, "k");
        }

        #[test]
        fn finder_activate_rebind_wins_over_global_tab_while_finder_is_open() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(
                &[project],
                "[global]\nnext_pane = \"Tab\"\n[finder]\nactivate = \"Tab\"\n",
            );
            input::open_finder(&mut app);
            app.project_list.finder.results = vec![0];
            app.project_list.finder.total = 1;
            let base_before = app.base_focus();

            press(&mut app, KeyCode::Tab, KeyModifiers::NONE);

            assert!(!app.overlays.is_finder_open());
            assert_eq!(
                app.focused_pane_id(),
                base_before,
                "finder Activate must consume Tab before global pane cycling",
            );
        }

        #[test]
        fn keymap_capture_rejects_navigation_key_through_production_input() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            open_framework_overlay(&mut app, FrameworkGlobalAction::OpenKeymap);

            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            press(&mut app, KeyCode::Up, KeyModifiers::NONE);

            assert!(app.framework.keymap_pane.is_capturing());
            assert!(
                app.overlays
                    .inline_error()
                    .is_some_and(|error| error.contains("reserved for navigation")),
            );
        }

        /// The `App::set_focus` override updates framework focus and records
        /// app-pane visits for render selection styling.
        #[test]
        fn set_focus_override_updates_framework_focus_and_visits() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            app.set_focus(FocusedPane::App(AppPaneId::Targets));
            assert!(matches!(
                app.framework().focused(),
                FocusedPane::App(AppPaneId::Targets)
            ));
            assert_eq!(app.focused_pane_id(), panes::PaneId::Targets);

            app.set_focus(FocusedPane::App(AppPaneId::Git));
            assert!(matches!(
                app.framework().focused(),
                FocusedPane::App(AppPaneId::Git)
            ));
            assert_eq!(app.focused_pane_id(), panes::PaneId::Git);
            assert_eq!(
                app.pane_focus_state(panes::PaneId::Targets),
                tui_pane::PaneFocusState::Remembered
            );

            app.set_focus(FocusedPane::Framework(FrameworkFocusId::Toasts));
            assert!(matches!(
                app.framework().focused(),
                FocusedPane::Framework(FrameworkFocusId::Toasts),
            ));
            assert_eq!(app.focused_pane_id(), panes::PaneId::Toasts);
        }

        #[test]
        fn focused_toasts_without_action_falls_through_to_app_globals() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app_with_keymap_toml(&[project], "[global]\nfind = \"Enter\"\n");
            let _ = app.framework.toasts.push("Build done", "ok");
            app.set_focus(FocusedPane::Framework(FrameworkFocusId::Toasts));

            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

            assert!(app.overlays.is_finder_open());
        }

        #[test]
        fn enter_on_focused_toast_with_action_dispatches() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.config.current_mut().tui.editor =
                "/definitely/missing/cargo-port-editor".to_string();
            let action_path = crate::project::AbsolutePath::from(std::path::PathBuf::from(
                "/tmp/cargo-port-keymap.toml",
            ));
            let _ = app.framework.toasts.push_with_action(
                "Keymap errors",
                "bad binding",
                CargoPortToastAction::OpenPath(action_path),
            );
            app.set_focus(FocusedPane::Framework(FrameworkFocusId::Toasts));

            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);

            assert!(
                app.framework
                    .toasts
                    .active_now()
                    .iter()
                    .any(|toast| toast.title() == "Toast action failed"),
                "Enter on a focused toast with an action should dispatch the cargo-port toast action"
            );
        }

        #[test]
        fn focused_package_bar_nav_region_renders_arrow_keys() {
            // Lock the framework's nav-region rendering for a focused
            // Mode::Navigable pane. The nav region surfaces the pane-cycle row
            // plus the navigation defaults; the keymap's default for
            // `NavAction::Up` is `↑` so we look for that glyph as a
            // stable anchor.
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.panes.package.set_content(package_data_no_version());
            focus_app_pane_in_framework(&mut app, AppPaneId::Package);

            let palette = BarPalette::default();
            let bar = render_status_bar(
                &FocusedPane::App(AppPaneId::Package),
                &app,
                &app.framework_keymap,
                app.framework(),
                &palette,
            );
            let nav = flatten(&bar.nav);

            assert_contains_in_order(&nav, &["↑/↓", "nav", "tab", "pane"]);
        }
    }
    mod interaction {
        use std::fmt::Write;
        use std::path::Path;
        use std::path::PathBuf;
        use std::process::Command;
        use std::rc::Rc;
        use std::time::Duration;
        use std::time::Instant;

        use cargo_metadata::PackageId;
        use cargo_metadata::TargetKind;
        use cargo_metadata::semver::Version;
        use crossterm::event::Event;
        use crossterm::event::KeyCode;
        use crossterm::event::KeyEvent;
        use crossterm::event::KeyEventKind;
        use crossterm::event::KeyModifiers;
        use crossterm::event::MouseButton;
        use crossterm::event::MouseEvent;
        use crossterm::event::MouseEventKind;
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::buffer::Buffer;
        use ratatui::layout::Position;
        use ratatui::layout::Rect;
        use ratatui::widgets::Widget;
        use tempfile::TempDir;
        use tui_pane::AppContext;
        use tui_pane::Appearance;
        use tui_pane::ClipboardBackend;
        use tui_pane::ClipboardError;
        use tui_pane::ColorMode;
        use tui_pane::EdgeScroll;
        use tui_pane::FocusedPane;
        use tui_pane::FrameworkFocusId;
        use tui_pane::GlobalAction as FrameworkGlobalAction;
        use tui_pane::PaneBorders;
        use tui_pane::PaneFocusState;
        use tui_pane::PaneSelectionState;
        use tui_pane::RenderFocus;
        use tui_pane::SettingsLineTarget;
        use tui_pane::SettingsRowPayload;
        use tui_pane::ToastActivation;
        use tui_pane::ToastId;
        use tui_pane::ToastStyle;
        use tui_pane::Viewport;
        use tui_pane::VimMode;

        use super::FocusedDismissal;
        use super::apply_bg_msg;
        use crate::ci::CiJob;
        use crate::ci::CiJobTiming;
        use crate::ci::CiRun;
        use crate::ci::CiStatus;
        use crate::ci::FetchStatus;
        use crate::config::CargoPortConfig;
        use crate::constants::GIT_STATUS_UNREADABLE;
        use crate::constants::GIT_UNREADABLE_LABEL;
        use crate::http::RepositoryDescription;
        use crate::lint::ArchiveSizeLookup;
        use crate::lint::LintCommand;
        use crate::lint::LintCommandDuration;
        use crate::lint::LintCommandExitCode;
        use crate::lint::LintCommandStatus;
        use crate::lint::LintRun;
        use crate::lint::LintRunDuration;
        use crate::lint::LintRunFinishTime;
        use crate::lint::LintRunPhase;
        use crate::lint::LintRunStatus;
        use crate::project;
        use crate::project::AbsolutePath;
        use crate::project::AheadBehind;
        use crate::project::Cargo;
        use crate::project::CargoParseResult;
        use crate::project::CheckoutBisect;
        use crate::project::CheckoutInfo;
        use crate::project::CheckoutProbe;
        use crate::project::CommitDate;
        use crate::project::Comparison;
        use crate::project::ExampleGroup;
        use crate::project::FileStamp;
        use crate::project::FirstCommit;
        use crate::project::GitStatus;
        use crate::project::HeadState;
        use crate::project::LibraryTargetKind;
        use crate::project::ManifestDescription;
        use crate::project::ManifestFingerprint;
        use crate::project::ManifestHomepage;
        use crate::project::ManifestLicense;
        use crate::project::ManifestRepository;
        use crate::project::MemberGroup;
        use crate::project::Package;
        use crate::project::PackageDeclaredName;
        use crate::project::PackageRecord;
        use crate::project::PinnedCommit;
        use crate::project::ProjectCiInfoAccess;
        use crate::project::PublishPolicy;
        use crate::project::PublishStatus;
        use crate::project::RemoteFetchUrl;
        use crate::project::RemoteInfo;
        use crate::project::RemoteKind;
        use crate::project::RemoteList;
        use crate::project::RemoteOwnerName;
        use crate::project::RemoteRepositoryName;
        use crate::project::RepoInfo;
        use crate::project::ResolvedBranch;
        use crate::project::RootItem;
        use crate::project::RustProject;
        use crate::project::Submodule;
        use crate::project::SubmoduleRepoEnrichment;
        use crate::project::SubmoduleTrackingBranch;
        use crate::project::SubmoduleUrl;
        use crate::project::TargetRecord;
        use crate::project::TargetSizeMeasurement;
        use crate::project::TrackedRef;
        use crate::project::Visibility;
        use crate::project::WorkflowPresence;
        use crate::project::Workspace;
        use crate::project::WorkspaceMetadata;
        use crate::project::WorktreeGroup;
        use crate::project::WorktreeHealth;
        use crate::project::WorktreeStatus;
        use crate::scan::BackgroundMsg;
        use crate::scan::DirSizes;
        use crate::tui::app::App;
        use crate::tui::app::ConfirmAction;
        use crate::tui::app::HoveredPaneRow;
        use crate::tui::app::OverlayRenderInputs;
        use crate::tui::columns::COL_NAME;
        use crate::tui::dismiss_target::DismissTarget;
        use crate::tui::finder;
        use crate::tui::hit_test::HoverTarget;
        use crate::tui::input;
        use crate::tui::integration::AppPaneId;
        use crate::tui::integration::NavAction;
        use crate::tui::interaction;
        use crate::tui::interaction::AppHitResolution;
        use crate::tui::interaction::PaneHoverResolution;
        use crate::tui::panes;
        use crate::tui::panes::BROKEN_WORKTREE_DISK_SUFFIX;
        use crate::tui::panes::DISMISS_SUFFIX;
        use crate::tui::panes::DetailField;
        use crate::tui::panes::GitData;
        use crate::tui::panes::HEAD_UNREADABLE_LABEL;
        use crate::tui::panes::LintsData;
        use crate::tui::panes::LintsProjectKind;
        use crate::tui::panes::OutputSelectionRange;
        use crate::tui::panes::PackageContent;
        use crate::tui::panes::PackageData;
        use crate::tui::panes::PackageRow;
        use crate::tui::panes::PaneId;
        use crate::tui::panes::SyncedDescriptionHeight;
        use crate::tui::project_list::ExpandKey;
        use crate::tui::project_list::ProjectPathLookup::Found;
        use crate::tui::project_list::ProjectPathLookup::StaleRoute;
        use crate::tui::project_list::ProjectPathLookup::UnknownPath;
        use crate::tui::project_list_state::ProjectList;
        use crate::tui::render;
        use crate::tui::render_context::RenderProjectSelection;
        use crate::tui::settings;
        use crate::tui::settings::SettingOption;
        use crate::tui::test_support as tui_test_support;
        fn open_settings_overlay(app: &mut App) {
            let keymap = Rc::clone(&app.framework_keymap);
            keymap.dispatch_framework_global(FrameworkGlobalAction::OpenSettings, app);
        }

        fn open_keymap_overlay(app: &mut App) {
            let keymap = Rc::clone(&app.framework_keymap);
            keymap.dispatch_framework_global(FrameworkGlobalAction::OpenKeymap, app);
        }

        use crate::project::DiskMeasurement;
        use crate::tui::panes::DescriptionState;
        use crate::tui::project_list::ReplacementExpansion;
        use crate::tui::test_support;

        fn make_package_with_cargo(name: &str, path: &Path, cargo: Cargo) -> RootItem {
            let mut item = test_support::make_package(name, path);
            if let RootItem::Rust(project) = &mut item {
                project.rust_info_mut().cargo = cargo;
            }
            item
        }

        fn make_package_worktree(
            name: &str,
            path: &Path,
            is_linked_worktree: bool,
            primary_abs_path: Option<&Path>,
        ) -> Package {
            let worktree_status = match (is_linked_worktree, primary_abs_path) {
                (true, Some(p)) => WorktreeStatus::Linked {
                    primary: AbsolutePath::from(p),
                },
                (false, Some(p)) => WorktreeStatus::Primary {
                    root: AbsolutePath::from(p),
                },
                _ => WorktreeStatus::NotGit,
            };
            Package {
                path: AbsolutePath::from(path),
                name: PackageDeclaredName::Named(name.to_string()),
                worktree_status,
                ..Package::default()
            }
        }

        fn inline_group(members: Vec<Package>) -> MemberGroup { MemberGroup::Inline { members } }

        fn make_member(name: &str, path: &Path) -> Package {
            Package {
                path: AbsolutePath::from(path),
                name: PackageDeclaredName::Named(name.to_string()),
                ..Package::default()
            }
        }

        fn make_workspace_with_members(
            name: &str,
            path: &Path,
            groups: Vec<MemberGroup>,
        ) -> RootItem {
            RootItem::Rust(RustProject::Workspace(Workspace {
                path: AbsolutePath::from(path),
                name: Some(name.to_string()).into(),
                groups,
                ..Workspace::default()
            }))
        }

        fn make_git_info(url: Option<&str>) -> (CheckoutInfo, RepoInfo) {
            let checkout = CheckoutInfo {
                status:               GitStatus::Clean,
                head:                 HeadState::Branch("main".to_string()),
                last_commit:          CommitDate::At("2024-01-02T00:00:00Z".to_string()),
                ahead_behind_local:   Comparison::Counted(AheadBehind {
                    ahead:  0,
                    behind: 0,
                }),
                ahead_behind_primary: Comparison::NotCompared,
                primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                bisect:               CheckoutBisect::Inactive,
            };
            let repo = RepoInfo {
                remotes:           RemoteList::Listed(vec![RemoteInfo {
                    name:         "origin".to_string(),
                    url:          url.map_or(RemoteFetchUrl::Unrecognized, |url| {
                        RemoteFetchUrl::Normalized(url.to_string())
                    }),
                    owner:        RemoteOwnerName::Extracted("natepiano".to_string()),
                    repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                    tracked_ref:  crate::project::TrackedRef::Named("origin/main".to_string()),
                    ahead_behind: crate::project::Comparison::Counted(
                        crate::project::AheadBehind {
                            ahead:  0,
                            behind: 0,
                        },
                    ),
                    kind:         RemoteKind::Clone,
                    push:         crate::project::PushState::Enabled {
                        push_url: String::new(),
                    },
                }]),
                workflows:         WorkflowPresence::Present,
                first_commit:      FirstCommit::Probed(CommitDate::At(
                    "2024-01-01T00:00:00Z".to_string(),
                )),
                last_fetched:      None,
                default_branch:    ResolvedBranch::Named("main".to_string()),
                local_main_branch: ResolvedBranch::Named("main".to_string()),
            };
            (checkout, repo)
        }

        fn make_ci_run(run_id: u64, conclusion: CiStatus) -> CiRun {
            CiRun {
                run_id,
                created_at: "2024-01-01T00:00:00Z".to_string(),
                branch: "main".to_string(),
                url: format!("https://github.com/natepiano/demo/actions/runs/{run_id}"),
                ci_status: conclusion,
                jobs: vec![CiJob {
                    name:      "build".to_string(),
                    ci_status: conclusion,
                    timing:    CiJobTiming::Measured(60),
                }],
                wall_clock_secs: Some(60),
                commit_title: Some("commit".to_string()),
                updated_at: None,
                fetched: FetchStatus::Fetched,
            }
        }

        fn make_lint_run(run_id: &str, status: LintRunStatus) -> LintRun {
            LintRun {
                run_id: run_id.to_string(),
                started_at: "2024-01-01T00:00:00Z".to_string(),
                finished_at: LintRunFinishTime::Recorded("2024-01-01T00:01:00Z".to_string()),
                duration_ms: LintRunDuration::MeasuredMilliseconds(60_000),
                status,
                commands: vec![LintCommand {
                    name:        "clippy".to_string(),
                    command:     "cargo clippy".to_string(),
                    status:      LintCommandStatus::Passed,
                    duration_ms: LintCommandDuration::MeasuredMilliseconds(1_000),
                    exit_code:   LintCommandExitCode::Recorded(0),
                    log_file:    "clippy.log".to_string(),
                }],
                archive_bytes: 0,
            }
        }

        fn make_app(projects: &[RootItem]) -> App { tui_test_support::make_app(projects) }

        /// Build an app with vim navigation enabled so the output pane's `V`
        /// toggles the visual-line sub-mode (it is inert with vim off). The
        /// config is passed through the constructor so the built keymap matches,
        /// and vim mode is re-asserted on the app's own config afterward so the
        /// runtime `V` check does not depend on the process-wide active-config
        /// singleton that concurrent tests mutate.
        fn make_app_vim(projects: &[RootItem]) -> App {
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = tui_test_support::make_app_with_config(projects, &cargo_port_config);
            app.config.current_mut().tui.navigation_keys = VimMode::Enabled;
            app
        }

        /// The output pane's inclusive selection range against the live buffer.
        fn output_range(app: &App) -> OutputSelectionRange {
            app.panes
                .output
                .selected_range(app.inflight.example_output())
        }

        /// The output pane's selection line count against the live buffer.
        fn output_count(app: &App) -> usize {
            app.panes
                .output
                .selection_line_count(app.inflight.example_output())
        }

        fn render_ui(app: &mut App) {
            app.ensure_visible_rows_cached();
            app.ensure_detail_cached();
            let backend = TestBackend::new(120, 40);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            terminal
                .draw(|frame| render::ui(frame, app))
                .expect("draw test frame");
        }

        fn render_lints_panel(app: &mut App, runs: &[LintRun]) {
            app.ensure_detail_cached();
            app.lint.set_content(LintsData {
                runs:         runs.to_vec(),
                sizes:        vec![ArchiveSizeLookup::KnownBytes(0); runs.len()],
                phases:       vec![LintRunPhase::Executing; runs.len()],
                owner_paths:  Vec::new(),
                owner_of:     Vec::new(),
                project_kind: LintsProjectKind::Rust,
            });
            let backend = TestBackend::new(120, 20);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            let focus = RenderFocus {
                pane_focus_state: app.pane_focus_state(PaneId::Lints),
            };
            app.lint.focus = focus;
            let animation_elapsed = app.animation_started.elapsed();
            let selected_path = app
                .selected_project_path_for_render()
                .map(std::path::Path::to_path_buf);
            let ci_status_lookup = app.ci.status_lookup();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let split = app.split_for_render(
                        RenderProjectSelection::from(selected_path.as_deref()),
                        animation_elapsed,
                        &ci_status_lookup,
                        OverlayRenderInputs::none(),
                        SyncedDescriptionHeight::default(),
                        app.empty_package_description(),
                    );
                    tui_pane::Renderable::render(
                        split.registry.lint,
                        frame,
                        area,
                        &split.pane_render_ctx,
                    );
                })
                .expect("draw test frame");
        }

        fn render_ci_panel(app: &mut App, runs: &[CiRun]) {
            app.ensure_detail_cached();
            app.ci.override_runs_for_test(runs.to_vec());
            let backend = TestBackend::new(120, 20);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            let focus = RenderFocus {
                pane_focus_state: app.pane_focus_state(PaneId::CiRuns),
            };
            app.ci.focus = focus;
            let animation_elapsed = app.animation_started.elapsed();
            let selected_path = app
                .selected_project_path_for_render()
                .map(std::path::Path::to_path_buf);
            let ci_status_lookup = app.ci.status_lookup();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let split = app.split_for_render(
                        RenderProjectSelection::from(selected_path.as_deref()),
                        animation_elapsed,
                        &ci_status_lookup,
                        OverlayRenderInputs::none(),
                        SyncedDescriptionHeight::default(),
                        app.empty_package_description(),
                    );
                    tui_pane::Renderable::render(
                        split.registry.ci,
                        frame,
                        area,
                        &split.pane_render_ctx,
                    );
                })
                .expect("draw test frame");
        }

        fn click(app: &mut App, column: u16, row: u16) {
            input::handle_event(
                app,
                &Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        }

        fn move_mouse(app: &mut App, column: u16, row: u16) {
            input::handle_event(
                app,
                &Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Moved,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        }

        fn scroll_down(app: &mut App, column: u16, row: u16) {
            input::handle_event(
                app,
                &Event::Mouse(MouseEvent {
                    kind: MouseEventKind::ScrollDown,
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        }

        fn drag(app: &mut App, column: u16, row: u16) {
            input::handle_event(
                app,
                &Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        }

        fn press_key(app: &mut App, code: KeyCode) {
            input::handle_event(
                app,
                &Event::Key(KeyEvent {
                    code,
                    modifiers: KeyModifiers::NONE,
                    kind: KeyEventKind::Press,
                    state: crossterm::event::KeyEventState::NONE,
                }),
            );
        }

        fn press_shift_key(app: &mut App, code: KeyCode) {
            input::handle_event(
                app,
                &Event::Key(KeyEvent {
                    code,
                    modifiers: KeyModifiers::SHIFT,
                    kind: KeyEventKind::Press,
                    state: crossterm::event::KeyEventState::NONE,
                }),
            );
        }

        fn press_ctrl_shift_key(app: &mut App, code: KeyCode) {
            input::handle_event(
                app,
                &Event::Key(KeyEvent {
                    code,
                    modifiers: KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                    kind: KeyEventKind::Press,
                    state: crossterm::event::KeyEventState::NONE,
                }),
            );
        }

        fn focus_gained(app: &mut App) { input::handle_event(app, &Event::FocusGained); }

        fn row_body_point(app: &App, row_index: usize) -> (u16, u16) {
            let area = app.panes.project_list.body_rect;
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(u16::try_from(row_index).unwrap_or(u16::MAX)),
            )
        }

        fn row_dismiss_point(app: &App, row_index: usize) -> (u16, u16) {
            let area = app.panes.project_list.body_rect;
            (
                area.x.saturating_add(area.width.saturating_sub(2)),
                area.y
                    .saturating_add(u16::try_from(row_index).unwrap_or(u16::MAX)),
            )
        }

        fn pane_row_point(pane: &Viewport, row_index: usize) -> (u16, u16) {
            let area = pane.content_area();
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(u16::try_from(row_index).unwrap_or(u16::MAX)),
            )
        }

        fn package_metadata_row_point(app: &App, row_index: usize) -> (u16, u16) {
            let area = app.panes.package.viewport.content_area();
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(2)
                    .saturating_add(u16::try_from(row_index).unwrap_or(u16::MAX)),
            )
        }

        fn pane_row_hit_point(app: &App, pane: PaneId, row: usize) -> (u16, u16) {
            let area = app
                .panes
                .tiled_layout
                .panes
                .iter()
                .find_map(|resolved| (resolved.pane == pane).then_some(resolved.area))
                .expect("pane must be laid out");
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    if interaction::hovered_pane_row_at(app, Position::new(x, y))
                        == PaneHoverResolution::PaneRow(HoveredPaneRow { pane, row })
                    {
                        return (x, y);
                    }
                }
            }
            panic!("row {row} in pane {pane:?} was not hit-testable");
        }

        fn framework_pane_row_point(pane: &Viewport, row_index: usize) -> (u16, u16) {
            let area = pane.content_area();
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(u16::try_from(row_index).unwrap_or(u16::MAX)),
            )
        }

        fn settings_point_for_setting(app: &App, setting: SettingOption) -> (u16, u16) {
            let row = settings::selection_index_for_setting_for_test(app, setting)
                .expect("setting must be visible");
            let pane = &app.framework.settings_pane;
            let height = usize::from(pane.viewport().content_area().height);
            let line = (0..height)
                .find(|line| {
                    pane.line_target(*line) == SettingsLineTarget::Row(SettingsRowPayload::new(row))
                })
                .expect("setting must have a rendered hit target");
            framework_pane_row_point(pane.viewport(), line)
        }

        fn keymap_point_for_row_after(app: &App, min_row: usize) -> (u16, u16, usize) {
            let pane = &app.framework.keymap_pane;
            let height = usize::from(pane.viewport().content_area().height);
            let (line, row) = (0..height)
                .filter_map(|line| pane.line_target(line).map(|row| (line, row)))
                .find(|(_, row)| *row > min_row)
                .expect("keymap row must have a rendered hit target");
            let (x, y) = framework_pane_row_point(pane.viewport(), line);
            (x, y, row)
        }

        fn finder_result_point(app: &App, result_index: usize) -> (u16, u16) {
            let area = app.overlays.finder_pane.viewport.content_area();
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(1)
                    .saturating_add(u16::try_from(result_index).unwrap_or(u16::MAX)),
            )
        }

        fn lint_run_point(app: &App, run_index: usize) -> (u16, u16) {
            let area = app.lint.viewport.content_area();
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(1)
                    .saturating_add(u16::try_from(run_index).unwrap_or(u16::MAX)),
            )
        }

        fn ci_run_point(app: &App, run_index: usize) -> (u16, u16) {
            let area = app.ci.viewport.content_area();
            (
                area.x.saturating_add(1),
                area.y
                    .saturating_add(1)
                    .saturating_add(u16::try_from(run_index).unwrap_or(u16::MAX)),
            )
        }

        /// Screen point for output row `row`. The output pane has no header, so
        /// rows start at the top of the content area; `content_area` is already
        /// the inner rect inside the border.
        fn output_point(app: &App, row: usize) -> (u16, u16) {
            let area = app.panes.output.viewport.content_area();
            (
                area.x,
                area.y
                    .saturating_add(u16::try_from(row).unwrap_or(u16::MAX)),
            )
        }

        fn toast_close_point(app: &App, toast_id: ToastId) -> (u16, u16) {
            let Some(rect) = app
                .framework
                .toasts
                .hits()
                .iter()
                .find(|h| h.id == toast_id)
                .map(|h| h.close_rect)
            else {
                panic!("toast close hit should be rendered for test toast");
            };
            (
                rect.x.saturating_add(rect.width.saturating_sub(1) / 2),
                rect.y.saturating_add(rect.height.saturating_sub(1) / 2),
            )
        }

        fn toast_body_point(app: &App, toast_id: ToastId) -> (u16, u16) {
            let Some(rect) = app
                .framework
                .toasts
                .hits()
                .iter()
                .find(|h| h.id == toast_id)
                .map(|h| h.card_rect)
            else {
                panic!("toast body hit should be rendered for test toast");
            };
            (
                rect.x.saturating_add(rect.width.saturating_sub(1) / 2),
                rect.y.saturating_add(rect.height.saturating_sub(1) / 2),
            )
        }

        fn mark_deleted(app: &mut App, path: &Path) {
            let project = app
                .project_list
                .at_path_mut(path)
                .expect_found("test project should exist in project list");
            project.disk = DiskMeasurement::TotalOnly(0);
            project.visibility = Visibility::Deleted;
        }

        #[test]
        fn deleted_project_row_mouse_click_dismisses_it() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let deleted_dir = tmp.path().join("deleted");
            std::fs::create_dir_all(&deleted_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("deleted", &deleted_dir)]);
            mark_deleted(&mut app, &deleted_dir);
            render_ui(&mut app);

            let (x, y) = row_dismiss_point(&app, 0);
            click(&mut app, x, y);
            render_ui(&mut app);

            assert!(
                app.visible_rows().is_empty(),
                "clicking deleted row [x] should stop rendering that row"
            );
        }

        #[test]
        fn mouse_and_keyboard_dismiss_resolve_same_deleted_project_target() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let deleted_dir = tmp.path().join("deleted");
            std::fs::create_dir_all(&deleted_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("deleted", &deleted_dir)]);
            mark_deleted(&mut app, &deleted_dir);
            app.project_list.set_cursor(0);
            render_ui(&mut app);

            let FocusedDismissal::Target(keyboard_target) = app.focused_dismiss_target() else {
                panic!("deleted project should have a focused dismiss target");
            };
            let (x, y) = row_dismiss_point(&app, 0);
            let AppHitResolution::Target(hit) = interaction::hit_test_at(&app, Position::new(x, y))
            else {
                panic!("deleted row dismiss point should hit a target");
            };
            let HoverTarget::Dismiss(mouse_target) = hit else {
                unreachable!("deleted row dismiss point should hit dismiss target");
            };

            let DismissTarget::DeletedProject(lhs) = keyboard_target else {
                unreachable!("keyboard dismiss target should be deleted project");
            };
            let DismissTarget::DeletedProject(rhs) = mouse_target else {
                unreachable!("mouse dismiss target should be deleted project");
            };
            assert_eq!(lhs, rhs);
        }

        #[test]
        fn row_body_click_selects_clicked_project() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let first = tmp.path().join("first");
            let second = tmp.path().join("second");
            std::fs::create_dir_all(&first).expect("create test directory");
            std::fs::create_dir_all(&second).expect("create test directory");

            let mut app = make_app(&[
                test_support::make_package("first", &first),
                test_support::make_package("second", &second),
            ]);
            render_ui(&mut app);

            let (x, y) = row_body_point(&app, 1);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::ProjectList);
            assert_eq!(app.project_list.cursor(), 1);
            assert_eq!(
                app.project_list
                    .selected_project_path()
                    .map(Path::to_path_buf),
                Some(second),
            );
        }

        #[test]
        fn expandable_project_row_click_toggles_children() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let root_dir = tmp.path().join("demo");
            let sub_dir = root_dir.join("vendor").join("dep");
            std::fs::create_dir_all(&sub_dir).expect("create test directory");

            let root = test_support::make_package("demo", &root_dir);
            let mut app = make_app(&[root]);
            (app.project_list
                .at_path_mut(&root_dir)
                .expect_found("test project should exist in project list"))
            .submodules
            .push(Submodule {
                name:          "vendor/dep".to_string(),
                path:          AbsolutePath::from(sub_dir),
                relative_path: "vendor/dep".to_string(),
                url:           SubmoduleUrl::Unspecified,
                branch:        SubmoduleTrackingBranch::Unspecified,
                commit:        PinnedCommit::Absent,
                project_info:  crate::project::ProjectInfo::default(),
                git_repo:      SubmoduleRepoEnrichment::NotAttached,
            });
            render_ui(&mut app);

            let (x, y) = pane_row_hit_point(&app, PaneId::ProjectList, 0);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::ProjectList);
            assert_eq!(app.project_list.cursor(), 0);
            assert_eq!(app.visible_rows().len(), 2);

            render_ui(&mut app);
            let (x, y) = pane_row_hit_point(&app, PaneId::ProjectList, 0);
            click(&mut app, x, y);

            assert_eq!(app.project_list.cursor(), 0);
            assert_eq!(app.visible_rows().len(), 1);
        }

        #[test]
        fn focus_gained_on_project_row_selects_without_toggling_children() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let root_dir = tmp.path().join("demo");
            let sub_dir = root_dir.join("vendor").join("dep");
            std::fs::create_dir_all(&sub_dir).expect("create test directory");

            let root = test_support::make_package("demo", &root_dir);
            let mut app = make_app(&[root]);
            (app.project_list
                .at_path_mut(&root_dir)
                .expect_found("test project should exist in project list"))
            .submodules
            .push(Submodule {
                name:          "vendor/dep".to_string(),
                path:          AbsolutePath::from(sub_dir),
                relative_path: "vendor/dep".to_string(),
                url:           SubmoduleUrl::Unspecified,
                branch:        SubmoduleTrackingBranch::Unspecified,
                commit:        PinnedCommit::Absent,
                project_info:  crate::project::ProjectInfo::default(),
                git_repo:      SubmoduleRepoEnrichment::NotAttached,
            });
            render_ui(&mut app);

            app.set_focus(FocusedPane::App(AppPaneId::Package));
            let (x, y) = pane_row_hit_point(&app, PaneId::ProjectList, 0);
            input::set_last_mouse_pos_for_test(Some((x, y)));
            focus_gained(&mut app);

            assert_eq!(app.focused_pane_id(), PaneId::ProjectList);
            assert_eq!(app.project_list.cursor(), 0);
            assert_eq!(app.visible_rows().len(), 1);

            render_ui(&mut app);
            let (x, y) = pane_row_hit_point(&app, PaneId::ProjectList, 0);
            click(&mut app, x, y);

            assert_eq!(app.visible_rows().len(), 2);

            for expected_rows in [2, 1] {
                app.set_focus(FocusedPane::App(AppPaneId::Package));
                render_ui(&mut app);
                let (x, y) = row_body_point(&app, 0);
                assert!(interaction::handle_click(
                    &mut app,
                    Position::new(x, y),
                    interaction::ClickMode::FocusOnly,
                ));

                assert_eq!(app.focused_pane_id(), PaneId::ProjectList);
                assert_eq!(app.project_list.cursor(), 0);
                assert_eq!(app.visible_rows().len(), expected_rows);
                click(&mut app, x, y);
            }
        }

        // The "overlay surface beats content surface" priority is now
        // encoded by the order of `HITTABLE_Z_ORDER` in
        // `panes::dispatch`. The strum-backed
        // `z_order_covers_every_hittable_id` test pins coverage; the
        // ordering itself is enforced by the literal constant value.

        #[test]
        fn hovered_pane_row_resolves_project_list_rows() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let first = tmp.path().join("first");
            let second = tmp.path().join("second");
            std::fs::create_dir_all(&first).expect("create test directory");
            std::fs::create_dir_all(&second).expect("create test directory");

            let mut app = make_app(&[
                test_support::make_package("first", &first),
                test_support::make_package("second", &second),
            ]);
            render_ui(&mut app);

            let (x, y) = row_body_point(&app, 1);
            assert_eq!(
                interaction::hovered_pane_row_at(&app, Position::new(x, y)),
                PaneHoverResolution::PaneRow(HoveredPaneRow {
                    pane: PaneId::ProjectList,
                    row:  1,
                }),
            );
        }

        #[test]
        fn finder_row_click_uses_result_index_not_visual_table_row() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let alpha = tmp.path().join("alpha");
            let beta = tmp.path().join("beta");
            std::fs::create_dir_all(&alpha).expect("create test directory");
            std::fs::create_dir_all(&beta).expect("create test directory");

            let mut app = make_app(&[
                test_support::make_package("alpha", &alpha),
                test_support::make_package("beta", &beta),
            ]);
            let (index, col_widths) = finder::build_finder_index(&app.project_list);
            let finder = &mut app.project_list.finder;
            finder.index = index;
            finder.col_widths = col_widths;
            finder.results = vec![0, 1];
            finder.total = 2;
            app.overlays
                .set_finder_return(FocusedPane::App(AppPaneId::ProjectList));
            app.set_focus(FocusedPane::App(AppPaneId::Finder));
            app.overlays.open_finder();
            render_ui(&mut app);

            let (x, y) = finder_result_point(&app, 1);
            click(&mut app, x, y);

            assert_eq!(
                app.overlays.finder_pane.viewport.pos(),
                1,
                "clicking the second rendered finder result should select result index 1, not the header-offset visual row"
            );
        }

        #[test]
        fn git_hover_uses_owner_backed_pane_surface_for_workspace_member() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let workspace = tmp.path().join("ws");
            let member = workspace.join("core");
            std::fs::create_dir_all(&member).expect("create test directory");

            let root = make_workspace_with_members(
                "ws",
                &workspace,
                vec![inline_group(vec![make_member("core", &member)])],
            );
            let mut app = make_app(&[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.ensure_visible_rows_cached();
            app.project_list.move_down();
            let (checkout, repo) = make_git_info(Some("https://github.com/natepiano/demo"));
            app.handle_repo_info(&workspace, repo);
            app.handle_checkout_info(&workspace, checkout);

            render_ui(&mut app);

            let (x, y) = pane_row_point(&app.panes.git.viewport, 0);
            assert_eq!(
                interaction::hovered_pane_row_at(&app, Position::new(x, y)),
                PaneHoverResolution::PaneRow(HoveredPaneRow {
                    pane: PaneId::Git,
                    row:  0,
                }),
            );
        }

        #[test]
        fn settings_row_click_uses_setting_index_not_visual_line() {
            let mut app = make_app(&[]);
            open_settings_overlay(&mut app);
            render_ui(&mut app);
            let ci_run_count_row =
                settings::selection_index_for_setting_for_test(&app, SettingOption::CiRunCount)
                    .expect("CI run count row");

            let (x, y) = settings_point_for_setting(&app, SettingOption::CiRunCount);
            click(&mut app, x, y);

            assert_eq!(
                app.framework.settings_pane.viewport().pos(),
                ci_run_count_row,
                "clicking a rendered settings option should select the logical setting, not the visual line index including spacer/header rows"
            );
        }

        #[test]
        fn keymap_row_click_uses_keymap_line_targets() {
            let mut app = make_app(&[]);
            open_keymap_overlay(&mut app);
            render_ui(&mut app);

            let (x, y, row) = keymap_point_for_row_after(&app, 0);
            click(&mut app, x, y);

            assert_eq!(
                app.framework.keymap_pane.viewport().pos(),
                row,
                "clicking a keymap row should select the logical keymap entry, not the visual line including spacer/header rows"
            );
        }

        fn assert_overlay_blocks_underlying_project_list_mouse(
            overlay_name: &str,
            open_overlay: fn(&mut App),
        ) {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let first = tmp.path().join("first");
            let second = tmp.path().join("second");
            std::fs::create_dir_all(&first).expect("create test directory");
            std::fs::create_dir_all(&second).expect("create test directory");
            let mut app = make_app(&[
                test_support::make_package("first", &first),
                test_support::make_package("second", &second),
            ]);
            render_ui(&mut app);
            open_overlay(&mut app);
            render_ui(&mut app);

            let (x, y) = row_body_point(&app, 1);
            click(&mut app, x, y);
            scroll_down(&mut app, x, y);

            assert_eq!(
                app.project_list.cursor(),
                0,
                "project-list mouse input must not pass through an open {overlay_name} overlay"
            );
        }

        #[test]
        fn overlays_block_underlying_project_list_mouse() {
            for (overlay_name, open_overlay) in [
                ("keymap", open_keymap_overlay as fn(&mut App)),
                ("finder", input::open_finder as fn(&mut App)),
                ("settings", open_settings_overlay as fn(&mut App)),
            ] {
                assert_overlay_blocks_underlying_project_list_mouse(overlay_name, open_overlay);
            }
        }

        #[test]
        fn settings_overlay_moves_with_vim_keys() {
            let projects = vec![super::make_project(Some("alpha"), "~/alpha")];
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = tui_test_support::make_app_with_config(&projects, &cargo_port_config);
            open_settings_overlay(&mut app);
            render_ui(&mut app);

            press_key(&mut app, KeyCode::Char('j'));
            assert_eq!(
                app.framework.settings_pane.viewport().pos(),
                1,
                "j moves down"
            );

            press_key(&mut app, KeyCode::Char('k'));
            assert_eq!(
                app.framework.settings_pane.viewport().pos(),
                0,
                "k moves up"
            );
        }

        #[test]
        fn settings_overlay_vim_keys_ignore_the_pane_underneath() {
            // The CPU pane folds h/l into up/down; an open overlay must
            // not inherit that, or h/l would scroll settings instead of
            // adjusting the selected value.
            let projects = vec![super::make_project(Some("alpha"), "~/alpha")];
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.tui.navigation_keys = VimMode::Enabled;
            let mut app = tui_test_support::make_app_with_config(&projects, &cargo_port_config);
            app.set_focus_to_pane(PaneId::Cpu);
            open_settings_overlay(&mut app);
            render_ui(&mut app);

            press_key(&mut app, KeyCode::Char('l'));
            assert_eq!(
                app.framework.settings_pane.viewport().pos(),
                0,
                "l is not down"
            );
            press_key(&mut app, KeyCode::Char('j'));
            assert_eq!(app.framework.settings_pane.viewport().pos(), 1, "j is down");
            press_key(&mut app, KeyCode::Char('h'));
            assert_eq!(
                app.framework.settings_pane.viewport().pos(),
                1,
                "h is not up"
            );
        }

        #[test]
        fn settings_overlay_moves_before_its_first_frame() {
            // A Down queued in the same input batch as the key that opened
            // the overlay reaches the handler before any frame has sized
            // the viewport.
            let mut app = make_app(&[]);
            open_settings_overlay(&mut app);

            press_key(&mut app, KeyCode::Down);
            assert_eq!(app.framework.settings_pane.viewport().pos(), 1);
            press_key(&mut app, KeyCode::Up);
            assert_eq!(app.framework.settings_pane.viewport().pos(), 0);
        }

        #[test]
        fn keyboard_navigation_clears_stale_settings_hover() {
            let mut app = make_app(&[]);
            open_settings_overlay(&mut app);
            render_ui(&mut app);

            let hovered_row =
                settings::selection_index_for_setting_for_test(&app, SettingOption::CiRunCount)
                    .expect("CI run count row");
            let (x, y) = settings_point_for_setting(&app, SettingOption::CiRunCount);
            move_mouse(&mut app, x, y);
            render_ui(&mut app);

            assert_eq!(
                tui_pane::selection_state(
                    app.framework.settings_pane.viewport(),
                    hovered_row,
                    PaneFocusState::Active,
                ),
                PaneSelectionState::Hovered,
            );

            press_key(&mut app, KeyCode::Down);
            render_ui(&mut app);

            assert_eq!(app.framework.settings_pane.viewport().pos(), 1);
            assert_eq!(
                tui_pane::selection_state(
                    app.framework.settings_pane.viewport(),
                    hovered_row,
                    PaneFocusState::Active,
                ),
                PaneSelectionState::Unselected,
            );
            assert_eq!(
                tui_pane::selection_state(
                    app.framework.settings_pane.viewport(),
                    1,
                    PaneFocusState::Active,
                ),
                PaneSelectionState::Active,
            );
        }

        #[test]
        fn mouse_move_restores_hover_after_keyboard_navigation() {
            let mut app = make_app(&[]);
            open_settings_overlay(&mut app);
            render_ui(&mut app);

            let hovered_row =
                settings::selection_index_for_setting_for_test(&app, SettingOption::CiRunCount)
                    .expect("CI run count row");
            let (x, y) = settings_point_for_setting(&app, SettingOption::CiRunCount);
            move_mouse(&mut app, x, y);
            render_ui(&mut app);
            press_key(&mut app, KeyCode::Down);
            render_ui(&mut app);

            assert_eq!(
                tui_pane::selection_state(
                    app.framework.settings_pane.viewport(),
                    hovered_row,
                    PaneFocusState::Active,
                ),
                PaneSelectionState::Unselected,
            );

            move_mouse(&mut app, x, y);
            render_ui(&mut app);

            assert_eq!(
                tui_pane::selection_state(
                    app.framework.settings_pane.viewport(),
                    hovered_row,
                    PaneFocusState::Active,
                ),
                PaneSelectionState::Hovered,
            );
        }

        #[test]
        fn focus_gained_restores_selection_from_last_mouse_position() {
            let mut app = make_app(&[]);
            open_settings_overlay(&mut app);
            render_ui(&mut app);

            let hovered_row =
                settings::selection_index_for_setting_for_test(&app, SettingOption::CiRunCount)
                    .expect("CI run count row");
            let (x, y) = settings_point_for_setting(&app, SettingOption::CiRunCount);
            input::set_last_mouse_pos_for_test(Some((x, y)));
            focus_gained(&mut app);
            render_ui(&mut app);

            assert_eq!(app.framework.settings_pane.viewport().pos(), hovered_row);
            assert_eq!(
                tui_pane::selection_state(
                    app.framework.settings_pane.viewport(),
                    hovered_row,
                    PaneFocusState::Active,
                ),
                PaneSelectionState::Active,
            );
        }

        #[test]
        fn lint_row_click_uses_run_index_not_header_row() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            let runs = vec![
                make_lint_run("run-1", LintRunStatus::Passed),
                make_lint_run("run-2", LintRunStatus::Failed),
            ];
            render_lints_panel(&mut app, &runs);

            let (x, y) = lint_run_point(&app, 1);
            click(&mut app, x, y);

            assert_eq!(
                app.lint.viewport.pos(),
                1,
                "clicking the second rendered lint run should select run index 1, not the header-offset visual row"
            );
        }

        #[test]
        fn ci_row_click_uses_run_index_not_header_row() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[make_package_with_cargo(
                "demo",
                &project_dir,
                Cargo {
                    binaries: vec!["demo".to_string()],
                    examples: vec![ExampleGroup {
                        category: String::new(),
                        names:    vec!["example".to_string()],
                    }],
                    ..Cargo::default()
                },
            )]);
            let runs = vec![
                make_ci_run(1, CiStatus::Passed),
                make_ci_run(2, CiStatus::Failed),
            ];
            render_ci_panel(&mut app, &runs);

            let (x, y) = ci_run_point(&app, 1);
            click(&mut app, x, y);

            assert_eq!(
                app.ci.viewport.pos(),
                1,
                "clicking the second rendered CI run should select run index 1, not the header-offset visual row"
            );
        }

        #[test]
        fn expanded_tree_rebuild_refreshes_clickable_rows() {
            let primary: AbsolutePath = "/abs/app".into();
            let linked: AbsolutePath = "/abs/app_feat".into();
            let mut app = make_app(&[RootItem::Rust(RustProject::Package(make_package_worktree(
                "app",
                &primary,
                false,
                Some(primary.as_path()),
            )))]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            render_ui(&mut app);

            app.project_list.replace_roots_from(
                ProjectList::new(vec![RootItem::Worktrees(WorktreeGroup::new(
                    RustProject::Package(make_package_worktree(
                        "app",
                        &primary,
                        false,
                        Some(primary.as_path()),
                    )),
                    vec![RustProject::Package(make_package_worktree(
                        "app",
                        &linked,
                        true,
                        Some(primary.as_path()),
                    ))],
                ))]),
                ReplacementExpansion::KeepValidKeys,
            );
            render_ui(&mut app);

            let (x, y) = row_body_point(&app, 2);
            click(&mut app, x, y);

            assert_eq!(
                app.project_list.selected_project_path(),
                Some(linked.as_path()),
                "clicking the linked worktree row after regroup should select it"
            );
        }

        #[test]
        fn old_dismiss_click_location_does_not_dismiss_surviving_row_after_rerender() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let deleted_dir = tmp.path().join("deleted");
            let live_dir = tmp.path().join("live");
            std::fs::create_dir_all(&deleted_dir).expect("create test directory");
            std::fs::create_dir_all(&live_dir).expect("create test directory");

            let mut app = make_app(&[
                test_support::make_package("deleted", &deleted_dir),
                test_support::make_package("live", &live_dir),
            ]);
            mark_deleted(&mut app, &deleted_dir);
            render_ui(&mut app);
            let stale_click = row_dismiss_point(&app, 0);

            app.project_list.set_cursor(0);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted project should have a focused dismiss target");
            };
            app.dismiss(target);
            render_ui(&mut app);

            click(&mut app, stale_click.0, stale_click.1);
            render_ui(&mut app);

            assert!(
                match app.project_list.at_path(&live_dir) {
                    Found(info) => info.visibility == Visibility::Visible,
                    UnknownPath | StaleRoute => false,
                },
                "clicking the old dismiss location after rerender must not dismiss the surviving row"
            );
            assert_eq!(
                app.project_list
                    .selected_project_path()
                    .map(Path::to_path_buf),
                Some(live_dir),
                "the surviving row may be selected, but it must not be dismissed by stale geometry"
            );
        }

        #[test]
        fn toast_close_click_dismisses_toast() {
            let mut app = make_app(&[]);
            let toast_id = app.framework.toasts.push_persistent(
                "Error",
                "toast body",
                ToastStyle::Error,
                ToastActivation::Informational,
                1,
            );
            let toast_len = app.framework.toasts.active_now().len();
            app.framework.toasts.viewport.set_len(toast_len);
            render_ui(&mut app);

            let (x, y) = toast_close_point(&app, toast_id);
            click(&mut app, x, y);
            let after_exit = Instant::now() + Duration::from_secs(1);
            app.framework.toasts.prune(after_exit);

            assert!(
                app.framework
                    .toasts
                    .active_views(after_exit)
                    .iter()
                    .all(|toast| toast.id() != toast_id),
                "clicking the toast close affordance should start dismissal and let the toast exit"
            );
        }

        #[test]
        fn toast_body_click_focuses_toast_over_underlying_content() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            let toast_id = app.framework.toasts.push_persistent(
                "Error",
                "toast body",
                ToastStyle::Error,
                ToastActivation::Informational,
                1,
            );
            let toast_len = app.framework.toasts.active_now().len();
            app.framework.toasts.viewport.set_len(toast_len);
            render_ui(&mut app);

            let (x, y) = toast_body_point(&app, toast_id);
            click(&mut app, x, y);

            assert_eq!(
                app.focused_pane_id(),
                PaneId::Toasts,
                "toast body click should focus the toast surface over underlying content"
            );
        }

        #[test]
        fn package_pane_row_click_selects_field() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            render_ui(&mut app);

            let (x, y) = pane_row_hit_point(&app, PaneId::Package, 1);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Package);
            assert_eq!(app.panes.package.viewport.pos(), 1);
        }

        #[test]
        fn edge_scroll_down_past_bottom_advances_to_next_pane() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            app.config.current_mut().tui.edge_scroll = EdgeScroll::AdvancesPane;
            render_ui(&mut app);
            app.set_focus(FocusedPane::App(AppPaneId::ProjectList));
            app.project_list.move_to_bottom();

            panes::dispatch_navigation_action(
                NavAction::Down,
                FocusedPane::App(AppPaneId::ProjectList),
                &mut app,
            );

            assert_eq!(
                app.focused_pane_id(),
                PaneId::Package,
                "Down at the bottom row should roll focus to the next pane in tab order",
            );
        }

        #[test]
        fn edge_scroll_down_past_last_toast_advances_to_next_pane() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            app.config.current_mut().tui.edge_scroll = EdgeScroll::AdvancesPane;
            let _ = app.framework.toasts.push_persistent(
                "First",
                "",
                ToastStyle::Normal,
                ToastActivation::Informational,
                1,
            );
            let _ = app.framework.toasts.push_persistent(
                "Second",
                "",
                ToastStyle::Normal,
                ToastActivation::Informational,
                1,
            );
            app.set_focus_to_pane(PaneId::Toasts);
            app.framework.toasts.reset_to_last();

            panes::dispatch_navigation_action(
                NavAction::Down,
                FocusedPane::Framework(FrameworkFocusId::Toasts),
                &mut app,
            );

            assert_eq!(
                app.focused_pane_id(),
                PaneId::ProjectList,
                "Down at the last toast should roll focus to the next pane in tab order",
            );
        }

        #[test]
        fn edge_scroll_off_holds_focus_at_list_edge() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            render_ui(&mut app);
            app.set_focus(FocusedPane::App(AppPaneId::ProjectList));
            app.project_list.move_to_bottom();

            panes::dispatch_navigation_action(
                NavAction::Down,
                FocusedPane::App(AppPaneId::ProjectList),
                &mut app,
            );

            assert_eq!(
                app.focused_pane_id(),
                PaneId::ProjectList,
                "with edge scroll off, focus stays at the list edge",
            );
        }

        #[test]
        fn package_pane_description_row_click_selects_first_row() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            app.ensure_visible_rows_cached();
            app.ensure_detail_cached();
            let mut package = match app.panes.package.content() {
                PackageContent::Selected(data) => PackageData::clone(data),
                PackageContent::NoProjectSelected => PackageData::default(),
            };
            package.description = DescriptionState::KnownEmpty;
            app.panes.package.set_content(package);
            let mut git = app.panes.git.content().cloned().unwrap_or_default();
            git.description = DescriptionState::KnownEmpty;
            app.panes.git.set_content(git);
            app.panes.package.viewport.set_pos(1);
            render_ui(&mut app);

            let (x, y) = pane_row_hit_point(&app, PaneId::Package, 0);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Package);
            assert_eq!(app.panes.package.viewport.pos(), 0);
        }

        #[test]
        fn render_reads_worktree_comparisons_without_git() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary = tmp.path().join("demo");
            let linked = tmp.path().join("demo_fix");
            std::fs::create_dir_all(&primary).expect("create test directory");
            crate::test_support::init_git_repo(&primary);
            assert!(
                std::process::Command::new(crate::test_support::git_binary())
                    .args(["worktree", "add", "-b", "fix"])
                    .arg(&linked)
                    .current_dir(&primary)
                    .output()
                    .expect("add worktree")
                    .status
                    .success()
            );
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(make_package_worktree(
                    "demo",
                    &primary,
                    false,
                    Some(&primary),
                )),
                vec![RustProject::Package(make_package_worktree(
                    "demo",
                    &linked,
                    true,
                    Some(&primary),
                ))],
            ))]);
            let (mut checkout, _) = make_git_info(None);
            checkout.ahead_behind_primary = Comparison::Counted(AheadBehind {
                ahead:  2,
                behind: 1,
            });
            app.handle_checkout_info(&AbsolutePath::from(linked.as_path()), checkout);
            app.ensure_visible_rows_cached();
            crate::project::GIT_COMMANDS.with(|commands| commands.set(0));

            render_ui(&mut app);

            assert_eq!(
                crate::project::GIT_COMMANDS.with(std::cell::Cell::get),
                0,
                "render must read stored worktree comparisons and run no git"
            );
            let git = app.panes.git.content().expect("git pane content");
            assert_eq!(
                git.worktrees
                    .iter()
                    .map(|worktree| worktree.ahead_behind)
                    .collect::<Vec<_>>(),
                vec![
                    Comparison::NotCompared,
                    Comparison::Counted(AheadBehind {
                        ahead:  2,
                        behind: 1,
                    }),
                ]
            );
        }

        #[test]
        fn package_pane_section_row_click_is_ignored() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary = tmp.path().join("demo");
            let linked = tmp.path().join("demo_fix");
            std::fs::create_dir_all(&primary).expect("create test directory");
            std::fs::create_dir_all(&linked).expect("create test directory");

            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(make_package_worktree(
                    "demo",
                    &primary,
                    false,
                    Some(&primary),
                )),
                vec![RustProject::Package(make_package_worktree(
                    "demo",
                    &linked,
                    true,
                    Some(&primary),
                ))],
            ))]);
            app.set_focus_to_pane(PaneId::Package);
            app.ensure_visible_rows_cached();
            app.ensure_detail_cached();
            let mut package = match app.panes.package.content() {
                PackageContent::Selected(data) => PackageData::clone(data),
                PackageContent::NoProjectSelected => PackageData::default(),
            };
            package.description = DescriptionState::KnownEmpty;
            app.panes.package.set_content(package);
            let mut git = app.panes.git.content().cloned().unwrap_or_default();
            git.description = DescriptionState::KnownEmpty;
            app.panes.git.set_content(git);
            app.panes.package.viewport.set_pos(1);
            render_ui(&mut app);

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            assert!(matches!(
                panes::package_rows_from_data(package).get(1),
                Some(panes::PackageRow::Section(_))
            ));

            let pos_before = app.panes.package.viewport.pos();
            let (x, y) = package_metadata_row_point(&app, 0);
            assert_eq!(
                interaction::hovered_pane_row_at(&app, Position::new(x, y)),
                PaneHoverResolution::NoPaneRow
            );
            click(&mut app, x, y);

            assert_eq!(app.panes.package.viewport.pos(), pos_before);
        }

        #[test]
        fn package_pane_keyboard_navigation_skips_section_rows() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary = tmp.path().join("demo");
            let linked = tmp.path().join("demo_fix");
            std::fs::create_dir_all(&primary).expect("create test directory");
            std::fs::create_dir_all(&linked).expect("create test directory");

            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(make_package_worktree(
                    "demo",
                    &primary,
                    false,
                    Some(&primary),
                )),
                vec![RustProject::Package(make_package_worktree(
                    "demo",
                    &linked,
                    true,
                    Some(&primary),
                ))],
            ))]);
            app.set_focus_to_pane(PaneId::Package);
            app.ensure_visible_rows_cached();
            app.ensure_detail_cached();
            let mut package = match app.panes.package.content() {
                PackageContent::Selected(data) => PackageData::clone(data),
                PackageContent::NoProjectSelected => PackageData::default(),
            };
            package.description = DescriptionState::KnownEmpty;
            app.panes.package.set_content(package);
            let mut git = app.panes.git.content().cloned().unwrap_or_default();
            git.description = DescriptionState::KnownEmpty;
            app.panes.git.set_content(git);
            render_ui(&mut app);

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            let rows = panes::package_rows_from_data(package);
            assert!(matches!(rows.get(1), Some(panes::PackageRow::Section(_))));
            assert!(matches!(rows.get(5), Some(panes::PackageRow::Section(_))));
            assert_eq!(app.panes.package.viewport.pos(), 0);

            press_key(&mut app, KeyCode::Up);
            assert_eq!(app.panes.package.viewport.pos(), 0);
            press_key(&mut app, KeyCode::Down);
            assert_eq!(app.panes.package.viewport.pos(), 2);
            for _ in 0..3 {
                press_key(&mut app, KeyCode::Down);
            }
            assert_eq!(app.panes.package.viewport.pos(), 6);

            press_key(&mut app, KeyCode::Down);
            assert_eq!(app.panes.package.viewport.pos(), 7);

            press_key(&mut app, KeyCode::Up);
            assert_eq!(app.panes.package.viewport.pos(), 6);
        }

        #[test]
        fn package_pane_structure_rows_are_clickable_after_metadata_rows() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project = tmp.path().join("app");
            std::fs::create_dir_all(&project).expect("create test directory");
            let cargo = Cargo {
                library_target_kind: LibraryTargetKind::Library,
                binaries:            Vec::new(),
                examples:            vec![ExampleGroup {
                    category: String::new(),
                    names:    vec!["demo".to_string()],
                }],
                benches:             Vec::new(),
                publish_status:      PublishStatus::Publishable,
            };
            let root = make_package_with_cargo("app", &project, cargo);
            let mut app = make_app(&[root]);
            app.set_focus_to_pane(PaneId::Package);
            render_ui(&mut app);

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            let rows = panes::package_rows_from_data(package);
            let structure_row = rows
                .iter()
                .position(|row| matches!(row, panes::PackageRow::Structure(0)))
                .expect("first structure row");
            let before_structure =
                panes::package_selectable_row_at_or_before(&rows, structure_row.saturating_sub(1))
                    .expect("selectable row before structure");

            app.panes.package.viewport.set_pos(before_structure);
            press_key(&mut app, KeyCode::Down);
            assert_eq!(app.panes.package.viewport.pos(), structure_row);

            let (x, y) = pane_row_hit_point(&app, PaneId::Package, structure_row);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Package);
            assert_eq!(app.panes.package.viewport.pos(), structure_row);
        }

        #[test]
        fn targets_pane_row_click_selects_target() {
            // The Targets pane sources its data from the `cargo metadata`
            // result. Populate two Example targets via a CargoMetadata
            // arrival so the pane has at least two rows to click on.
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            let make_target = |name: &str| TargetRecord {
                name:              name.to_string(),
                kinds:             vec![TargetKind::Example],
                required_features: vec![],
                src_path:          AbsolutePath::from(
                    project_dir.join(format!("examples/{name}.rs")),
                ),
            };
            let pkg_id = PackageId {
                repr: "demo-id".into(),
            };
            let pkg = PackageRecord {
                name:          "demo".into(),
                version:       Version::new(0, 1, 0),
                edition:       "2021".into(),
                description:   ManifestDescription::Unreported,
                license:       ManifestLicense::Unreported,
                homepage:      ManifestHomepage::Unreported,
                repository:    ManifestRepository::Unreported,
                manifest_path: AbsolutePath::from(project_dir.join("Cargo.toml")),
                targets:       vec![make_target("example_a"), make_target("example_b")],
                publish:       PublishPolicy::Any,
            };
            let mut packages = std::collections::HashMap::new();
            packages.insert(pkg_id, pkg);
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .upsert(WorkspaceMetadata {
                    declared_checkout_root: AbsolutePath::from(project_dir.clone()),
                    target_directory: AbsolutePath::from(project_dir.join("target")),
                    packages,
                    fingerprint: ManifestFingerprint {
                        manifest:       FileStamp {
                            content_hash: [0_u8; 32],
                        },
                        lockfile:       None,
                        rust_toolchain: None,
                        configs:        std::collections::BTreeMap::new(),
                    },
                    out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
                });
            render_ui(&mut app);

            let (x, y) = pane_row_point(&app.panes.targets.viewport, 1);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Targets);
            assert_eq!(app.panes.targets.viewport.pos(), 1);
        }

        fn render_selected_git(app: &mut App, rows: u16) -> Buffer {
            app.ensure_detail_cached();
            let mut terminal =
                Terminal::new(TestBackend::new(80, rows)).expect("create Git pane terminal");
            let animation_elapsed = app.animation_started.elapsed();
            let selected_path = app
                .selected_project_path_for_render()
                .map(Path::to_path_buf);
            let ci_status_lookup = app.ci.status_lookup();
            terminal
                .draw(|frame| {
                    let area = frame.area();
                    let split = app.split_for_render(
                        RenderProjectSelection::from(selected_path.as_deref()),
                        animation_elapsed,
                        &ci_status_lookup,
                        OverlayRenderInputs::none(),
                        SyncedDescriptionHeight::default(),
                        app.empty_package_description(),
                    );
                    tui_pane::Renderable::render(
                        split.registry.git,
                        frame,
                        area,
                        &split.pane_render_ctx,
                    );
                })
                .expect("render selected Git pane");
            terminal.backend().buffer().clone()
        }

        fn find_text_cell_in_row(buffer: &Buffer, y: u16, text: &str) -> Option<(u16, u16)> {
            crate::tui::test_support::find_text_cell(
                buffer,
                Rect::new(buffer.area.x, y, buffer.area.width, 1),
                text,
            )
        }

        fn assert_git_error_colors(app: &mut App, error_value: &str) {
            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                let buffer = render_selected_git(app, 8);
                let value_position =
                    crate::tui::test_support::find_text_cell(&buffer, buffer.area, error_value)
                        .expect("Error value should be rendered");
                let cell = &buffer[value_position];
                assert_eq!(cell.fg, tui_pane::on_error_color());
                assert_eq!(cell.bg, tui_pane::error_color());
            }
        }

        #[test]
        fn selecting_checkout_with_unreadable_head_renders_head_unreadable() {
            let tmp = tempfile::tempdir().expect("create unreadable checkout");
            let path = tmp.path();
            std::fs::write(
                path.join("Cargo.toml"),
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
            )
            .expect("write project manifest");
            crate::test_support::init_git_repo(path);
            std::fs::write(path.join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
            let Ok(CargoParseResult::Package(package)) =
                project::from_cargo_toml(&path.join("Cargo.toml"))
            else {
                panic!("project manifest should load as a package");
            };
            let mut app = make_app(&[RootItem::Rust(RustProject::Package(package))]);
            app.project_list.select_project_in_tree(path, false);
            app.sync_selected_project();
            apply_bg_msg(
                &mut app,
                BackgroundMsg::CheckoutInfo {
                    path: path.to_path_buf().into(),
                    info: match CheckoutInfo::get(path, &ResolvedBranch::NotFound) {
                        CheckoutProbe::Detected(info) => info,
                        CheckoutProbe::NoRepositoryDetected => panic!("probe unreadable checkout"),
                    },
                },
            );
            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                let buffer = render_selected_git(&mut app, 8);
                let data = app.panes.git.content().expect("selected Git pane content");
                assert!(matches!(data.checkout, panes::GitCheckout::UnreadableHead));
                assert!(app.is_pane_tabbable(PaneId::Git));
                let (x, y) = crate::tui::test_support::find_text_cell(
                    &buffer,
                    buffer.area,
                    HEAD_UNREADABLE_LABEL,
                )
                .expect("unreadable HEAD should render");
                let (_, label_y) = crate::tui::test_support::find_text_cell(
                    &buffer,
                    buffer.area,
                    DetailField::Head.label(),
                )
                .expect("unreadable HEAD should have a Branch label");
                assert_eq!(label_y, y);
                assert!(
                    crate::tui::test_support::find_text_cell(&buffer, buffer.area, "local")
                        .is_none()
                );
                assert!(
                    crate::tui::test_support::find_text_cell(&buffer, buffer.area, "unborn")
                        .is_none()
                );
                for column in x..x + u16::try_from(HEAD_UNREADABLE_LABEL.len()).expect("value fits")
                {
                    assert_eq!(
                        buffer[(column, y)].fg,
                        tui_pane::error_color(),
                        "{appearance:?}"
                    );
                }
            }
        }

        #[test]
        fn unreadable_submodule_version_renders_in_error_color() {
            let temp = tempfile::tempdir().expect("fixture");
            let root = temp.path();
            let child = root.join("dependency");
            std::fs::create_dir(&child).expect("submodule directory");
            let mut app = make_app(&[test_support::make_package("demo", root)]);
            (app.project_list
                .at_path_mut(root)
                .expect_found("root project"))
            .submodules
            .push(Submodule {
                name:          "dependency".to_string(),
                path:          AbsolutePath::from(child),
                relative_path: "dependency".to_string(),
                url:           SubmoduleUrl::Unspecified,
                branch:        SubmoduleTrackingBranch::Unspecified,
                commit:        PinnedCommit::Unreadable,
                project_info:  crate::project::ProjectInfo::default(),
                git_repo:      SubmoduleRepoEnrichment::NotAttached,
            });
            app.project_list.set_cursor(0);
            assert!(app.expand());
            app.ensure_visible_rows_cached();
            app.project_list.set_cursor(1);
            app.sync_selected_project();
            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                app.ensure_detail_cached();
                let mut terminal = Terminal::new(TestBackend::new(80, 16)).expect("terminal");
                let selected_path = app
                    .selected_project_path_for_render()
                    .map(Path::to_path_buf);
                let lookup = app.ci.status_lookup();
                let elapsed = app.animation_started.elapsed();
                terminal
                    .draw(|frame| {
                        let area = frame.area();
                        let split = app.split_for_render(
                            RenderProjectSelection::from(selected_path.as_deref()),
                            elapsed,
                            &lookup,
                            OverlayRenderInputs::none(),
                            SyncedDescriptionHeight::default(),
                            app.empty_package_description(),
                        );
                        tui_pane::Renderable::render(
                            split.registry.package,
                            frame,
                            area,
                            &split.pane_render_ctx,
                        );
                    })
                    .expect("render submodule Package pane");
                let buffer = terminal.backend().buffer();
                let (_, y) = crate::tui::test_support::find_text_cell(
                    buffer,
                    buffer.area,
                    DetailField::Version.label(),
                )
                .expect("submodule Version row");
                let (x, _) = find_text_cell_in_row(buffer, y, GIT_UNREADABLE_LABEL)
                    .expect("unreadable submodule pin");
                for column in x..x + u16::try_from(GIT_UNREADABLE_LABEL.len()).expect("value fits")
                {
                    assert_eq!(
                        buffer[(column, y)].fg,
                        tui_pane::error_color(),
                        "{appearance:?}"
                    );
                }
            }
        }

        #[test]
        fn unreadable_remote_listing_renders_unreadable_ci_instead_of_missing_remote() {
            let temp = tempfile::tempdir().expect("fixture");
            let path = temp.path();
            crate::test_support::init_git_repo(path);
            let config_path = path.join(".git/config");
            let mut config = std::fs::read_to_string(&config_path).expect("config");
            config.push_str("\n[remote \"-x\"]\nurl = https://github.com/natepiano/demo\n");
            std::fs::write(config_path, config).expect("remote config");
            let mut app = make_app(&[test_support::make_package("demo", path)]);
            app.project_list.set_cursor(0);
            let repo = RepoInfo::get(path).expect("repo");
            assert!(matches!(repo.remotes, RemoteList::Unreadable));
            let checkout = match CheckoutInfo::get(path, &repo.local_main_branch) {
                CheckoutProbe::Detected(info) => info,
                CheckoutProbe::NoRepositoryDetected => panic!("checkout"),
            };
            super::apply_git_info(&mut app, path, (checkout, repo));
            app.sync_selected_project();
            let buffer = render_selected_ci(&mut app);
            assert!(
                crate::tui::test_support::find_text_cell(
                    &buffer,
                    buffer.area,
                    GIT_UNREADABLE_LABEL
                )
                .is_some()
            );
            assert!(
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, "requires a GitHub")
                    .is_none()
            );
        }

        #[test]
        fn unreadable_branch_evidence_hides_cached_runs_in_ci_pane() {
            for corrupt_head in [false, true] {
                let temp = tempfile::tempdir().expect("fixture");
                let path = temp.path();
                crate::test_support::init_git_repo(path);
                let head = std::fs::read_to_string(path.join(".git/HEAD")).expect("HEAD");
                let sha = std::fs::read_to_string(
                    path.join(".git")
                        .join(head.trim().strip_prefix("ref: ").expect("branch")),
                )
                .expect("ref");
                std::fs::write(path.join(".git/refs/heads/feature-x"), sha).expect("branch");
                std::fs::write(
                    path.join(".git/HEAD"),
                    if corrupt_head {
                        "garbage\n"
                    } else {
                        "ref: refs/heads/feature-x\n"
                    },
                )
                .expect("HEAD");
                std::fs::create_dir_all(path.join(".git/refs/remotes/origin")).expect("refs");
                std::fs::write(path.join(".git/refs/remotes/origin/HEAD"), "garbage\n")
                    .expect("remote HEAD");
                let config_path = path.join(".git/config");
                let mut config = std::fs::read_to_string(&config_path).expect("config");
                config.push_str("\n[remote \"origin\"]\nurl = https://github.com/natepiano/demo\n");
                std::fs::write(config_path, config).expect("remote config");
                let mut app = make_app(&[test_support::make_package("demo", path)]);
                app.project_list.set_cursor(0);
                let mut repo = RepoInfo::get(path).expect("repo");
                repo.workflows = WorkflowPresence::Present;
                let checkout = match CheckoutInfo::get(path, &repo.local_main_branch) {
                    CheckoutProbe::Detected(info) => info,
                    CheckoutProbe::NoRepositoryDetected => panic!("checkout"),
                };
                super::apply_git_info(&mut app, path, (checkout, repo));
                super::set_loaded_ci(
                    &mut app,
                    path,
                    vec![make_ci_run(81, CiStatus::Passed)],
                    false,
                    1,
                );
                app.sync_selected_project();
                let buffer = render_selected_ci(&mut app);
                assert!(
                    crate::tui::test_support::find_text_cell(
                        &buffer,
                        buffer.area,
                        GIT_UNREADABLE_LABEL
                    )
                    .is_some(),
                    "corrupt HEAD: {corrupt_head}"
                );
                assert!(app.ci.content().expect("CI content").runs.is_empty());
            }
        }

        #[test]
        fn unreadable_remote_metadata_marks_both_list_sync_columns() {
            for unreadable_listing in [false, true] {
                let project = super::make_project(Some("demo"), "~/demo");
                let mut app = make_app(std::slice::from_ref(&project));
                let (mut checkout, mut repo) =
                    make_git_info(Some("https://github.com/natepiano/demo"));
                checkout.primary_tracked_ref = TrackedRef::Untracked;
                checkout.ahead_behind_local = Comparison::NotCompared;
                if unreadable_listing {
                    repo.remotes = RemoteList::Unreadable;
                } else if let RemoteList::Listed(remotes) = &mut repo.remotes {
                    remotes[0].ahead_behind = Comparison::Unreadable;
                }
                super::apply_git_info(&mut app, project.path(), (checkout, repo));
                let (buffer, widths) = super::render_tree_buffer(&mut app);
                let (_, y) = crate::tui::test_support::find_text_cell(&buffer, buffer.area, "demo")
                    .expect("project row");
                let mut header = Buffer::empty(Rect::new(0, 0, buffer.area.width, 1));
                crate::tui::columns::header_line(&widths, "Name").render(header.area, &mut header);
                for label in ["Sync", "Main"] {
                    let (x, _) =
                        crate::tui::test_support::find_text_cell(&header, header.area, label)
                            .expect("sync column header");
                    let x = x + u16::try_from(
                        crate::tui::columns::display_width(label)
                            - crate::tui::columns::display_width(GIT_STATUS_UNREADABLE),
                    )
                    .expect("sync column offset");
                    assert_eq!(
                        buffer[(x, y)].symbol(),
                        GIT_STATUS_UNREADABLE,
                        "{label} marks unreadable input"
                    );
                }
            }
        }

        #[test]
        fn unreadable_inception_marks_an_otherwise_clean_project_row() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let (checkout, mut repo) = make_git_info(None);
            repo.first_commit = FirstCommit::Probed(CommitDate::Unreadable);
            super::apply_git_info(&mut app, project.path(), (checkout, repo));
            let (buffer, _) = super::render_tree_buffer(&mut app);
            let (_, y) = crate::tui::test_support::find_text_cell(&buffer, buffer.area, "demo")
                .expect("project row");
            assert!(find_text_cell_in_row(&buffer, y, GIT_STATUS_UNREADABLE).is_some());
        }

        #[test]
        fn repository_without_workflows_keeps_no_workflow_when_head_is_unreadable() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let (mut checkout, mut repo) = make_git_info(None);
            checkout.head = HeadState::Unreadable;
            repo.workflows = WorkflowPresence::Missing;
            super::apply_git_info(&mut app, project.path(), (checkout, repo));
            let display = app.ci.package_display(
                project.path(),
                app.project_list.repo_info_for(project.path()),
                app.project_list.git_info_for(project.path()),
                ProjectCiInfoAccess::Unfetched,
                None,
                false,
            );
            assert_eq!(display, crate::tui::state::CiDisplay::NoWorkflow);
        }

        #[test]
        fn awaiting_repository_probe_does_not_label_checkout_local() {
            let project = super::make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            let (checkout, _) = make_git_info(None);
            apply_bg_msg(
                &mut app,
                BackgroundMsg::CheckoutInfo {
                    path: project.path().clone(),
                    info: checkout,
                },
            );
            let buffer = render_selected_git(&mut app, 8);
            assert!(
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, "local").is_none()
            );
            assert!(
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, "feature").is_none()
            );
        }

        fn render_selected_ci(app: &mut App) -> Buffer {
            app.ensure_detail_cached();
            let backend = TestBackend::new(120, 20);
            let mut terminal = Terminal::new(backend).expect("terminal");
            let selected_path = app
                .selected_project_path_for_render()
                .map(Path::to_path_buf);
            let ci_status_lookup = app.ci.status_lookup();
            let elapsed = app.animation_started.elapsed();
            terminal
                .draw(|frame| {
                    let split = app.split_for_render(
                        RenderProjectSelection::from(selected_path.as_deref()),
                        elapsed,
                        &ci_status_lookup,
                        OverlayRenderInputs::none(),
                        SyncedDescriptionHeight::default(),
                        app.empty_package_description(),
                    );
                    let area = frame.area();
                    let chrome = tui_pane::Renderable::render(
                        split.registry.ci,
                        frame,
                        area,
                        &split.pane_render_ctx,
                    )
                    .expect("CI frame");
                    let pane_frame = tui_pane::PaneFrame::new(area).with_focus(chrome.focused);
                    let mut grid = tui_pane::GridLines::new(area);
                    grid.add_titled(pane_frame, chrome.title);
                    grid.render(
                        frame.buffer_mut(),
                        tui_pane::default_pane_chrome(ColorMode::Colored),
                        PaneBorders::Separate,
                    );
                })
                .expect("draw CI pane");
            terminal.backend().buffer().clone()
        }

        fn probe_corrupt_remote_head_fixtures(
            directory: &Path,
        ) -> Vec<(&'static str, PathBuf, CheckoutInfo, RepoInfo)> {
            let bare = directory.join("origin.git");
            let git = |path: &Path, args: &[&str]| {
                let output = Command::new(crate::test_support::git_binary())
                    .current_dir(path)
                    .args(args)
                    .output()
                    .expect("fixture git");
                assert!(output.status.success(), "{args:?}: {output:?}");
                String::from_utf8(output.stdout).expect("git output")
            };
            let probe = |name, url| {
                let path = directory.join(name);
                std::fs::create_dir(&path).expect("package directory");
                std::fs::write(
                    path.join("Cargo.toml"),
                    "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
                )
                .expect("manifest");
                crate::test_support::init_git_repo_on_branch(&path, "main");
                let sha = git(&path, &["rev-parse", "HEAD"]);
                std::fs::create_dir_all(path.join(".git/refs/remotes/origin"))
                    .expect("remote refs");
                std::fs::write(path.join(".git/refs/remotes/origin/main"), sha)
                    .expect("remote branch");
                let config_path = path.join(".git/config");
                let mut config = std::fs::read_to_string(&config_path).expect("fixture config");
                write!(
                    config,
                    "\n[remote \"origin\"]\nurl = {url}\nfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"main\"]\nremote = origin\nmerge = refs/heads/main\n"
                ).expect("append remote configuration");
                std::fs::write(config_path, config).expect("remote config");
                std::fs::write(path.join(".git/refs/remotes/origin/HEAD"), "garbage\n")
                    .expect("corrupt remote HEAD");
                let repo = RepoInfo::get(&path).expect("repository probe");
                let checkout = match CheckoutInfo::get(&path, &repo.local_main_branch) {
                    CheckoutProbe::Detected(info) => info,
                    CheckoutProbe::NoRepositoryDetected => panic!("checkout probe"),
                };
                (name, path, checkout, repo)
            };
            // The URL cases have separate repositories; their real Git probes
            // can run together without duplicating the fixture's critical path.
            std::thread::scope(|scope| {
                let local = scope.spawn(|| probe("p14sync", bare.to_str().expect("origin path")));
                let github = scope
                    .spawn(|| probe("p14ci", "https://github.com/natepiano/p14ci-fixture.git"));
                vec![
                    local.join().expect("local remote fixture"),
                    github.join().expect("GitHub remote fixture"),
                ]
            })
        }

        #[test]
        fn corrupt_remote_head_renders_unreadable_branch_and_marks_project() {
            let tmp = tempfile::tempdir().expect("fixture");
            let fixtures = probe_corrupt_remote_head_fixtures(tmp.path());
            for (name, path, checkout, repo) in fixtures {
                let mut app = make_app(&[test_support::make_package("demo", &path)]);
                app.project_list.select_project_in_tree(&path, false);
                app.sync_selected_project();
                super::apply_git_info(&mut app, &path, (checkout, repo));
                for appearance in [Appearance::Dark, Appearance::Light] {
                    let _theme = crate::tui::test_support::ThemeOverride::install(
                        tui_pane::fallback_theme(appearance),
                    );
                    let buffer = render_selected_git(&mut app, 16);
                    let (_, y) = crate::tui::test_support::find_text_cell(
                        &buffer,
                        buffer.area,
                        DetailField::Head.label(),
                    )
                    .expect("Branch row");
                    let (x, _) = find_text_cell_in_row(&buffer, y, GIT_UNREADABLE_LABEL)
                        .expect("failed branch lookup is drawn on Branch row");
                    for column in
                        x..x + u16::try_from(GIT_UNREADABLE_LABEL.len()).expect("label width")
                    {
                        assert_eq!(
                            buffer[(column, y)].fg,
                            tui_pane::error_color(),
                            "{name}: {appearance:?}"
                        );
                    }
                    let (tree, _) = super::render_tree_buffer(&mut app);
                    assert!(
                        crate::tui::test_support::find_text_cell(
                            &tree,
                            tree.area,
                            GIT_STATUS_UNREADABLE
                        )
                        .is_some()
                    );
                }
            }
        }

        #[test]
        fn selecting_an_unreadable_checkout_renders_unreadable_rows() {
            let tmp = tempfile::tempdir().expect("fixture");
            let path = tmp.path();
            std::fs::write(
                path.join("Cargo.toml"),
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
            )
            .expect("manifest");
            crate::test_support::init_git_repo(path);
            std::fs::write(path.join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
            let mut app = make_app(&[test_support::make_package("demo", path)]);
            app.project_list.select_project_in_tree(path, false);
            app.sync_selected_project();
            let repo = RepoInfo::get(path).expect("repository");
            let checkout = match CheckoutInfo::get(path, &repo.local_main_branch) {
                CheckoutProbe::Detected(info) => info,
                CheckoutProbe::NoRepositoryDetected => panic!("checkout"),
            };
            super::apply_git_info(&mut app, path, (checkout, repo));
            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                let buffer = render_selected_git(&mut app, 12);
                let data = app.panes.git.content().expect("Git pane content");
                let fields = panes::git_fields_from_data(data);
                let remotes = fields
                    .iter()
                    .position(|field| *field == DetailField::RemotesUnreadable)
                    .expect("remotes row");
                if let Some(last_fetched) = fields
                    .iter()
                    .position(|field| *field == DetailField::LastFetched)
                {
                    assert!(last_fetched < remotes);
                }
                for field in [
                    DetailField::GitStatus,
                    DetailField::VsLocal,
                    DetailField::LastCommit,
                    DetailField::RemotesUnreadable,
                ] {
                    let (_, y) = crate::tui::test_support::find_text_cell(
                        &buffer,
                        buffer.area,
                        field.label(),
                    )
                    .expect("field label");
                    let (x, _) = find_text_cell_in_row(&buffer, y, GIT_UNREADABLE_LABEL)
                        .expect("unreadable value");
                    assert_eq!(
                        buffer[(x, y)].fg,
                        tui_pane::error_color(),
                        "{appearance:?}: {field:?}"
                    );
                }
                assert!(
                    crate::tui::test_support::find_text_cell(
                        &buffer,
                        buffer.area,
                        GitStatus::Clean.label()
                    )
                    .is_none()
                );
                let (tree, _) = super::render_tree_buffer(&mut app);
                assert!(
                    crate::tui::test_support::find_text_cell(
                        &tree,
                        tree.area,
                        GIT_STATUS_UNREADABLE
                    )
                    .is_some()
                );
            }
        }

        #[test]
        fn selecting_worktree_with_missing_gitdir_renders_git_error() {
            let error_label = DetailField::WorktreeError.label();
            let error_value = DetailField::WorktreeError.git_value(&GitData::default());
            let tmp = tempfile::tempdir().expect("create test directory");
            let primary_path = tmp.path().join("primary");
            let linked_path = tmp.path().join("linked");
            std::fs::create_dir_all(primary_path.join(".git"))
                .expect("create primary git directory");
            std::fs::create_dir(&linked_path).expect("create linked worktree directory");
            std::fs::write(
                linked_path.join(".git"),
                "gitdir: ../primary/.git/worktrees/missing\n",
            )
            .expect("write broken worktree gitfile");

            std::fs::write(
                linked_path.join("Cargo.toml"),
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
            )
            .expect("write linked project manifest");
            let primary = make_package_worktree("demo", &primary_path, false, Some(&primary_path));
            let Ok(CargoParseResult::Package(linked)) =
                project::from_cargo_toml(&linked_path.join("Cargo.toml"))
            else {
                panic!("linked project manifest should load as a package");
            };
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ))]);
            app.project_list
                .select_project_in_tree(&primary_path, false);
            app.sync_selected_project();
            let buffer = render_selected_git(&mut app, 8);
            assert!(
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, &error_value)
                    .is_none()
            );

            app.project_list.select_project_in_tree(&linked_path, false);
            app.sync_selected_project();
            assert_eq!(
                app.project_list.selected_project_path(),
                Some(linked_path.as_path())
            );
            let info = match CheckoutInfo::get(&linked_path, &ResolvedBranch::NotFound) {
                CheckoutProbe::Detected(info) => info,
                CheckoutProbe::NoRepositoryDetected => {
                    panic!("the live checkout probe accepts the broken gitfile")
                },
            };
            apply_bg_msg(
                &mut app,
                BackgroundMsg::CheckoutInfo {
                    path: linked_path.clone().into(),
                    info,
                },
            );
            let buffer = render_selected_git(&mut app, 8);
            assert!(app.is_pane_tabbable(PaneId::Git));
            let data = app.panes.git.content().expect("selected Git pane content");
            assert!(
                matches!(data.checkout, crate::tui::panes::GitCheckout::Broken),
                "an unreadable gitdir supplies no HEAD row"
            );
            let (_, error_y) =
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, &error_value)
                    .expect("Git pane should render the broken worktree error");
            let (_, label_y) =
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, error_label)
                    .expect("Git pane should label the broken worktree error");
            assert_eq!(error_y, label_y);
            assert!(
                crate::tui::test_support::find_text_cell(
                    &buffer,
                    buffer.area,
                    DetailField::Head.label()
                )
                .is_none(),
                "a failed HEAD probe must not produce a Branch row",
            );

            assert_git_error_colors(&mut app, &error_value);
        }

        #[test]
        fn vendored_name_fit_matches_rendered_label() {
            let name = "vendored-package-with-long-name";
            let package = super::make_package_with_vendored(
                Some("app"),
                "~/app",
                vec![super::make_vendored(Some(name), "~/app/vendor/helper")],
            );
            let mut app = make_app(&[RootItem::Rust(RustProject::Package(package))]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            assert_name_fit_matches_frame(&mut app, &format!("{name} (v)"));
        }

        #[test]
        fn flattened_worktree_member_name_fit_matches_rendered_prefix() {
            let name = "member-with-long-name";
            let workspace = Workspace {
                path: AbsolutePath::from(Path::new("/ws")),
                groups: vec![inline_group(vec![make_member(
                    name,
                    Path::new("/ws/member"),
                )])],
                ..Workspace::default()
            };
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Workspace(workspace),
                Vec::new(),
            ))]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            assert_name_fit_matches_frame(&mut app, name);
        }

        fn assert_name_fit_matches_frame(app: &mut App, label: &str) {
            app.ensure_visible_rows_cached();
            app.ensure_disk_cache();
            app.ensure_fit_widths_cached();
            app.ensure_detail_cached();
            let mut terminal =
                Terminal::new(TestBackend::new(160, 40)).expect("create project list terminal");
            terminal
                .draw(|frame| render::ui(frame, app))
                .expect("render project list frame");
            let buffer = terminal.backend().buffer();
            let (column, _) = crate::tui::test_support::find_text_cell(buffer, buffer.area, label)
                .expect("project list row should render");
            let drawn_width = usize::from(column) + crate::tui::columns::display_width(label) - 1;
            assert_eq!(
                app.project_list.cached_fit_widths.get(COL_NAME),
                panes::name_width_with_gutter(drawn_width),
                "fitted Name width must equal the drawn prefix and label plus its gutter"
            );
        }

        #[test]
        fn linked_package_worktree_name_fit_matches_rendered_prefix() {
            let linked_name = "linked-package-with-long-name";
            let tmp = tempfile::tempdir().expect("create worktree row directory");
            let primary_path = tmp.path().join("primary");
            let linked_path = tmp.path().join(linked_name);
            let primary = make_package_worktree("demo", &primary_path, false, Some(&primary_path));
            let linked = make_package_worktree("demo", &linked_path, true, Some(&primary_path));
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ))]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            let (buffer, widths) = super::render_tree_buffer(&mut app);
            let (column, _) =
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, linked_name)
                    .expect("linked package worktree should render");
            let drawn_width = usize::from(column) + crate::tui::columns::display_width(linked_name);
            assert_eq!(
                widths.get(COL_NAME),
                panes::name_width_with_gutter(drawn_width),
                "fitted Name width must reserve the drawn prefix and label plus its gutter"
            );
        }

        #[test]
        fn delete_marked_root_and_member_draw_whole_disk_suffix_at_160_columns() {
            for delete_member in [false, true] {
                let tmp = tempfile::tempdir().expect("create deleted row fixture");
                let root = tmp.path().join("root");
                let member = root.join("member");
                std::fs::create_dir_all(&member).expect("create workspace member directory");
                let workspace = Workspace {
                    path: AbsolutePath::from(root.clone()),
                    groups: vec![inline_group(vec![make_member("member", &member)])],
                    ..Workspace::default()
                };
                let items = [RootItem::Rust(RustProject::Workspace(workspace))];
                let mut app = make_app(&items);
                super::apply_items(&mut app, &items);
                let deleted_path = if delete_member { &member } else { &root };
                mark_deleted(&mut app, deleted_path);
                app.project_list.expanded.expand(ExpandKey::Node(0), 0);
                app.ensure_visible_rows_cached();
                app.ensure_disk_cache();
                app.ensure_fit_widths_cached();
                app.ensure_detail_cached();
                let mut terminal =
                    Terminal::new(TestBackend::new(160, 40)).expect("create project list terminal");
                terminal
                    .draw(|frame| render::ui(frame, &mut app))
                    .expect("render deleted row frame");
                let buffer = terminal.backend().buffer();
                let label = if delete_member { "member" } else { "root" };
                let (_, suffix_y) =
                    crate::tui::test_support::find_text_cell(buffer, buffer.area, DISMISS_SUFFIX)
                        .unwrap_or_else(|| panic!("{label}: delete-marked Disk suffix is clipped"));
                assert!(
                    find_text_cell_in_row(buffer, suffix_y, label).is_some(),
                    "deleted row draws its whole suffix"
                );
            }
        }

        fn render_metadata_app(app: &mut App, width: u16) -> Buffer {
            app.ensure_visible_rows_cached();
            app.ensure_disk_cache();
            app.ensure_fit_widths_cached();
            app.ensure_detail_cached();
            let mut terminal = Terminal::new(TestBackend::new(width, 44)).expect("app terminal");
            terminal
                .draw(|frame| render::ui(frame, app))
                .expect("real pane layout");
            terminal.backend().buffer().clone()
        }

        #[test]
        fn manifest_error_marker_and_name_style_survive_real_layout() {
            let mode = ColorMode::Colored;
            let tmp = tempfile::tempdir().expect("project root");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project directory");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            app.scan
                .manifest_metadata
                .record_failure(&root, "error: invalid manifest");
            for width in [100, 160, 240] {
                let buffer = render_metadata_app(&mut app, width);
                let y = app.panes.project_list.body_rect.y;
                let (x, _) = find_text_cell_in_row(&buffer, y, "a !")
                    .expect("visible name and error marker in fitted pane");
                assert_eq!(
                    buffer[(x, y)].fg,
                    crate::tui::theme_roles::selection_style(
                        tui_pane::PaneSelectionState::Active,
                        mode
                    )
                    .fg
                    .expect("selected text colour")
                );
                assert_eq!(buffer[(x + 2, y)].fg, buffer[(x, y)].fg);
                let table_start = app.panes.project_list.body_rect.x;
                let name_end = table_start
                    + u16::try_from(app.project_list.cached_fit_widths.get(COL_NAME))
                        .expect("name width");
                assert!(x + 3 < name_end, "fit reserves marker and gutter");
                let expected_header = crate::tui::columns::header_line(
                    &app.project_list.cached_fit_widths,
                    "   Projects",
                );
                let expected_area = Rect::new(0, 0, 320, 1);
                let mut expected = Buffer::empty(expected_area);
                ratatui::widgets::Widget::render(
                    ratatui::widgets::Paragraph::new(expected_header),
                    expected_area,
                    &mut expected,
                );
                let table_end = table_start
                    + u16::try_from(app.project_list.cached_fit_widths.total_width())
                        .expect("table width");
                for col in name_end..table_end.min(app.panes.project_list.body_rect.right()) {
                    assert_eq!(
                        buffer[(col, y - 1)].symbol(),
                        expected[(col - table_start, 0)].symbol(),
                        "header x={col}"
                    );
                }
                let failed = buffer;
                app.scan.manifest_metadata.record_success(&root);
                // Keep the fitted layout; only the failed name cell changes.
                let mut terminal = Terminal::new(TestBackend::new(width, 44)).expect("healthy app");
                terminal
                    .draw(|frame| render::ui(frame, &mut app))
                    .expect("healthy frame");
                let healthy = terminal.backend().buffer();
                for col in name_end..table_end.min(app.panes.project_list.body_rect.right()) {
                    assert_eq!(
                        failed[(col, y)].symbol(),
                        healthy[(col, y)].symbol(),
                        "later column x={col} stays aligned"
                    );
                }
                assert!(
                    find_text_cell_in_row(healthy, y, "a !").is_none(),
                    "healthy project has no marker"
                );
                app.scan
                    .manifest_metadata
                    .record_failure(&root, "error: invalid manifest");
            }
        }

        #[test]
        fn manifest_error_visible_dismiss_uses_real_layout() {
            let tmp = tempfile::tempdir().expect("project root");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project directory");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            app.scan
                .manifest_metadata
                .record_failure(&root, "error: invalid manifest");
            mark_deleted(&mut app, &root);
            for width in [100, 160, 240] {
                let buffer = render_metadata_app(&mut app, width);
                let y = app.panes.project_list.body_rect.y;
                assert!(
                    find_text_cell_in_row(&buffer, y, "a !").is_some(),
                    "deleted error marker remains visible"
                );
                let (x, y) = find_text_cell_in_row(&buffer, y, "[x]").expect("visible dismiss");
                let hit =
                    tui_pane::Hittable::hit_test_at(&app.panes.project_list, Position::new(x, y));
                assert!(
                    matches!(hit, Some(HoverTarget::Dismiss(DismissTarget::DeletedProject(path))) if path == root)
                );
            }
        }

        fn assert_clipped_manifest_error_keeps_field_access(height: u16, description: &str) {
            let tmp = tempfile::tempdir().expect("project root");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project directory");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            let error = format!(
                "error: failed to parse manifest at {}Cargo.toml",
                "/long/path".repeat(200)
            );
            app.scan.manifest_metadata.record_failure(&root, &error);
            app.ensure_visible_rows_cached();
            app.ensure_disk_cache();
            app.ensure_fit_widths_cached();
            app.ensure_detail_cached();
            let PackageContent::Selected(package_data) = app.panes.package.content() else {
                panic!("selected package");
            };
            let mut package = PackageData::clone(package_data);
            package.description = DescriptionState::Known(description.to_string());
            let rows = panes::package_rows_from_data(&package);
            let (field_row, field) = rows
                .iter()
                .enumerate()
                .find_map(|(row, value)| match value {
                    PackageRow::Field(field) => Some((row, *field)),
                    _ => None,
                })
                .expect("selectable field");
            app.panes.package.set_content(package);
            let mut git = app.panes.git.content().expect("selected Git data").clone();
            git.description = DescriptionState::Known(description.to_string());
            app.panes.git.set_content(git);
            app.set_focus_to_pane(PaneId::Package);
            let mut terminal = Terminal::new(TestBackend::new(160, height)).expect("app terminal");
            terminal
                .draw(|frame| render::ui(frame, &mut app))
                .expect("real pane layout");
            let body = app.panes.package.viewport.content_area();
            let buffer = terminal.backend().buffer();
            let diagnostic_rows: Vec<_> = (body.y..body.bottom())
                .filter(|&y| {
                    (body.x..body.right()).any(|x| {
                        buffer[(x, y)].fg == tui_pane::error_color()
                            && buffer[(x, y)].symbol() != " "
                    })
                })
                .collect();
            assert!(
                diagnostic_rows.len() <= usize::from(body.height.div_ceil(2)),
                "diagnostic occupies at most half the Package body"
            );
            let last_y = *diagnostic_rows.last().expect("visible diagnostic");
            assert!(
                (body.x..body.right()).any(|x| buffer[(x, last_y)].symbol() == "…"),
                "clipped diagnostic ends with ellipsis"
            );
            let (_, field_y) = pane_row_hit_point(&app, PaneId::Package, field_row);
            assert!(
                find_text_cell_in_row(buffer, field_y, field.label()).is_some(),
                "a selectable field is drawn below the diagnostic and description"
            );
            for _ in 0..rows.len() {
                if app.panes.package.viewport.pos() == field_row {
                    break;
                }
                press_key(&mut app, KeyCode::Down);
            }
            assert_eq!(
                app.panes.package.viewport.pos(),
                field_row,
                "field reachable by navigation"
            );
            terminal
                .draw(|frame| render::ui(frame, &mut app))
                .expect("navigated frame");
            let (_, field_y) = pane_row_hit_point(&app, PaneId::Package, field_row);
            assert!(
                find_text_cell_in_row(terminal.backend().buffer(), field_y, field.label())
                    .is_some()
            );
        }

        #[test]
        fn clipped_manifest_error_keeps_selectable_package_fields() {
            assert_clipped_manifest_error_keeps_field_access(44, "");
        }

        #[test]
        fn clipped_manifest_error_in_short_pane_yields_description_to_fields() {
            assert_clipped_manifest_error_keeps_field_access(
                18,
                &"Long package description. ".repeat(100),
            );
        }

        #[test]
        fn selected_manifest_error_is_shown_in_package_pane() {
            let tmp = tempfile::tempdir().expect("project root");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project directory");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            app.scan
                .manifest_metadata
                .record_failure(&root, "error: invalid manifest");
            let buffer = render_metadata_app(&mut app, 240);
            let (x, y) = crate::tui::test_support::find_text_cell(
                &buffer,
                buffer.area,
                "error: invalid manifest",
            )
            .expect("selected project's diagnostic");
            assert!(
                app.panes
                    .package
                    .viewport
                    .content_area()
                    .contains(Position::new(x, y)),
                "diagnostic belongs to Package pane"
            );
            assert_eq!(buffer[(x, y)].fg, tui_pane::error_color());
            assert!(
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, "more context")
                    .is_none()
            );
            app.scan.manifest_metadata.record_success(&root);
            let healthy = render_metadata_app(&mut app, 240);
            assert!(
                crate::tui::test_support::find_text_cell(
                    &healthy,
                    healthy.area,
                    "error: invalid manifest"
                )
                .is_none()
            );
        }

        #[test]
        fn selected_manifest_error_wraps_its_full_first_line_in_real_layout() {
            let tmp = tempfile::tempdir().expect("project root");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project directory");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            let error = "error: failed to parse manifest at /very/long/project/path/with/more/characters/than/a/narrow/Package/pane/Cargo.toml";
            app.scan.manifest_metadata.record_failure(&root, error);
            for width in [100, 160, 240] {
                let buffer = render_metadata_app(&mut app, width);
                let inner = app.panes.package.viewport.content_area();
                let mut rendered = String::new();
                for y in inner.y..inner.bottom() {
                    for x in inner.x..inner.right() {
                        rendered.push_str(buffer[(x, y)].symbol());
                    }
                }
                let without_spaces = |text: &str| {
                    text.chars()
                        .filter(|c| !c.is_whitespace())
                        .collect::<String>()
                };
                assert!(
                    without_spaces(&rendered).contains(&without_spaces(error)),
                    "entire first line survives wrapping at width {width}: {rendered}"
                );
            }
        }

        fn render_manifest_metadata_pane(app: &mut App) -> Buffer { render_metadata_app(app, 240) }

        #[test]
        fn manifest_error_name_cell_keeps_later_columns_under_headers() {
            let tmp = tempfile::tempdir().expect("short-name project");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project folder");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            let baseline = render_manifest_metadata_pane(&mut app);
            app.scan
                .manifest_metadata
                .record_failure(&root, "error: rejected manifest");
            let failed = render_manifest_metadata_pane(&mut app);
            let row_y = app.panes.project_list.body_rect.y;
            let table_start = app.panes.project_list.body_rect.x;
            let name_width = u16::try_from(app.project_list.cached_fit_widths.get(COL_NAME))
                .expect("name width");
            let table_end = table_start
                + u16::try_from(app.project_list.cached_fit_widths.total_width())
                    .expect("table width");
            for x in table_start + name_width..table_end {
                assert_eq!(
                    failed[(x, row_y)].symbol(),
                    baseline[(x, row_y)].symbol(),
                    "later column must stay at its header coordinate x={x}"
                );
            }
            let (marker_x, marker_y) =
                find_text_cell_in_row(&failed, row_y, "a !").expect("row diagnostic marker");
            assert_eq!(marker_y, row_y);
            assert!(
                marker_x + 3 < table_start + name_width,
                "marker stays inside the name cell"
            );
            let (error_x, error_y) = crate::tui::test_support::find_text_cell(
                &failed,
                failed.area,
                "error: rejected manifest",
            )
            .expect("Package diagnostic");
            assert!(
                app.panes
                    .package
                    .viewport
                    .content_area()
                    .contains(Position::new(error_x, error_y))
            );
        }

        #[test]
        fn manifest_error_row_keeps_deleted_project_dismiss_target() {
            let tmp = tempfile::tempdir().expect("deleted project");
            let root = AbsolutePath::from(tmp.path().join("a"));
            std::fs::create_dir(&root).expect("project folder");
            let mut app = make_app(&[test_support::make_package("a", &root)]);
            app.scan
                .manifest_metadata
                .record_failure(&root, "error: rejected manifest");
            mark_deleted(&mut app, &root);
            let buffer = render_manifest_metadata_pane(&mut app);
            let (x, y) = crate::tui::test_support::find_text_cell(&buffer, buffer.area, "[x]")
                .expect("visible dismiss suffix");
            let hit = tui_pane::Hittable::hit_test_at(&app.panes.project_list, Position::new(x, y));
            assert!(
                matches!(hit,
                    Some(HoverTarget::Dismiss(DismissTarget::DeletedProject(path))) if path == root
                ),
                "clicking the visible [x] must hit the deleted project"
            );
        }

        #[test]
        fn broken_worktree_disk_suffix_is_drawn_whole_at_160_columns() {
            let linked_name = "broken-linked";
            let tmp = tempfile::tempdir().expect("create worktree row directory");
            let primary_path = tmp.path().join("primary");
            let linked_path = tmp.path().join(linked_name);
            let mut primary =
                make_package_worktree("demo", &primary_path, false, Some(&primary_path));
            primary.rust.project_info.disk = DiskMeasurement::TotalOnly(39_000_000_000);
            let mut linked = make_package_worktree("demo", &linked_path, true, Some(&primary_path));
            linked.rust.project_info.worktree_health = WorktreeHealth::Broken;
            linked.rust.project_info.disk = DiskMeasurement::TotalOnly(304);
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ))]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                app.ensure_visible_rows_cached();
                app.ensure_disk_cache();
                app.ensure_fit_widths_cached();
                app.ensure_detail_cached();
                let mut terminal =
                    Terminal::new(TestBackend::new(160, 40)).expect("create project list terminal");
                terminal
                    .draw(|frame| render::ui(frame, &mut app))
                    .expect("render project list frame");
                let buffer = terminal.backend().buffer();
                let (_, name_y) =
                    crate::tui::test_support::find_text_cell(buffer, buffer.area, linked_name)
                        .expect("broken worktree name should render");
                let disk = format!("304 B{BROKEN_WORKTREE_DISK_SUFFIX}");
                let (_, disk_y) =
                    crate::tui::test_support::find_text_cell(buffer, buffer.area, &disk)
                        .expect("broken worktree disk suffix should render whole");
                assert_eq!(name_y, disk_y, "{appearance:?}");
                let (column, y) = crate::tui::test_support::find_text_cell(
                    buffer,
                    buffer.area,
                    BROKEN_WORKTREE_DISK_SUFFIX,
                )
                .expect("whole suffix should render");
                for x in column
                    ..column
                        + u16::try_from(BROKEN_WORKTREE_DISK_SUFFIX.len())
                            .expect("suffix fits buffer")
                {
                    let cell = &buffer[(x, y)];
                    assert_eq!(cell.fg, tui_pane::on_error_color(), "{appearance:?}");
                    assert_eq!(cell.bg, tui_pane::error_color(), "{appearance:?}");
                }
            }
        }

        #[test]
        fn broken_worktree_project_row_draws_on_error_text_on_error_red() {
            let linked_name = "broken-linked";
            let tmp = tempfile::tempdir().expect("create worktree row directory");
            let primary_path = tmp.path().join("primary");
            let linked_path = tmp.path().join(linked_name);
            let mut primary =
                make_package_worktree("demo", &primary_path, false, Some(&primary_path));
            // The fitted Disk width includes the linked row's whole suffix,
            // even alongside a primary with a larger size value.
            primary.rust.project_info.disk = DiskMeasurement::TotalOnly(1_073_741_824);
            let mut linked = make_package_worktree("demo", &linked_path, true, Some(&primary_path));
            linked.rust.project_info.worktree_health = WorktreeHealth::Broken;
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ))]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                let (buffer, _) = super::render_tree_buffer(&mut app);
                for text in [linked_name, BROKEN_WORKTREE_DISK_SUFFIX] {
                    let (column, y) =
                        crate::tui::test_support::find_text_cell(&buffer, buffer.area, text)
                            .expect("whole broken row text should render");
                    for x in
                        column..column + u16::try_from(text.len()).expect("ASCII text fits buffer")
                    {
                        let cell = &buffer[(x, y)];
                        assert_eq!(
                            cell.fg,
                            tui_pane::on_error_color(),
                            "{appearance:?}: {text}"
                        );
                        assert_eq!(cell.bg, tui_pane::error_color(), "{appearance:?}: {text}");
                    }
                }
            }
        }

        #[test]
        fn broken_worktree_row_with_unreadable_status_draws_no_unreadable_icon() {
            let linked_name = "broken-linked";
            let tmp = tempfile::tempdir().expect("create worktree row directory");
            let primary_path = tmp.path().join("primary");
            let linked_path = tmp.path().join(linked_name);
            let mut primary =
                make_package_worktree("demo", &primary_path, false, Some(&primary_path));
            // The fitted Disk width includes the linked row's whole suffix,
            // even alongside a primary with a larger size value.
            primary.rust.project_info.disk = DiskMeasurement::TotalOnly(1_073_741_824);
            let mut linked = make_package_worktree("demo", &linked_path, true, Some(&primary_path));
            linked.rust.project_info.worktree_health = WorktreeHealth::Broken;
            let mut app = make_app(&[RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ))]);
            let (mut checkout, repo) = make_git_info(None);
            checkout.status = GitStatus::Unreadable;
            super::apply_git_info(&mut app, &linked_path, (checkout, repo));
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            for appearance in [Appearance::Dark, Appearance::Light] {
                let _theme = crate::tui::test_support::ThemeOverride::install(
                    tui_pane::fallback_theme(appearance),
                );
                let (buffer, _) = super::render_tree_buffer(&mut app);
                let (_, row) =
                    crate::tui::test_support::find_text_cell(&buffer, buffer.area, linked_name)
                        .expect("broken worktree row should render");
                assert!(find_text_cell_in_row(&buffer, row, GIT_STATUS_UNREADABLE).is_none());
                for text in [linked_name, BROKEN_WORKTREE_DISK_SUFFIX] {
                    let (column, y) =
                        crate::tui::test_support::find_text_cell(&buffer, buffer.area, text)
                            .expect("whole broken row text should render");
                    for x in
                        column..column + u16::try_from(text.len()).expect("ASCII text fits buffer")
                    {
                        let cell = &buffer[(x, y)];
                        assert_eq!(
                            cell.fg,
                            tui_pane::on_error_color(),
                            "{appearance:?}: {text}"
                        );
                        assert_eq!(cell.bg, tui_pane::error_color(), "{appearance:?}: {text}");
                    }
                }
            }
        }

        #[test]
        fn git_pane_row_click_selects_field() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            let (checkout, repo) = make_git_info(Some("https://github.com/natepiano/demo"));
            app.handle_repo_info(&project_dir, repo);
            app.handle_checkout_info(&project_dir, checkout);
            render_ui(&mut app);

            let (x, y) = pane_row_point(&app.panes.git.viewport, 1);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(app.panes.git.viewport.pos(), 1);
        }

        #[test]
        fn git_pane_description_row_click_selects_first_row() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            let (checkout, repo) = make_git_info(Some("https://github.com/natepiano/demo"));
            app.handle_repo_info(&project_dir, repo);
            app.handle_checkout_info(&project_dir, checkout);
            app.project_list.handle_repo_meta(
                &project_dir,
                7,
                RepositoryDescription::Text("A useful demo repo".to_string()),
            );
            app.panes.git.viewport.set_pos(1);
            render_ui(&mut app);

            let git = app.panes.git.content().expect("git pane content");
            assert!(matches!(
                panes::git_row_at(git, 0),
                Some(panes::GitRow::Description(_))
            ));

            let (x, y) = pane_row_hit_point(&app, PaneId::Git, 0);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(app.panes.git.viewport.pos(), 0);

            press_key(&mut app, KeyCode::Down);
            assert_eq!(app.panes.git.viewport.pos(), 1);
        }

        // ── Confirm popup renders resolved target dir (Step 2) ─────────

        fn buffer_text(app: &mut App) -> String { buffer_text_sized(app, 120, 40) }

        fn buffer_text_sized(app: &mut App, width: u16, height: u16) -> String {
            app.ensure_visible_rows_cached();
            app.ensure_detail_cached();
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            terminal
                .draw(|frame| render::ui(frame, app))
                .expect("draw test frame");
            let area = terminal.size().expect("read test terminal size");
            let buffer = terminal.backend().buffer();
            let mut text = String::new();
            for y in 0..area.height {
                for x in 0..area.width {
                    text.push_str(buffer[(x, y)].symbol());
                }
                text.push('\n');
            }
            text
        }

        fn make_many_packages(tmp: &TempDir, count: usize) -> Vec<RootItem> {
            (0..count)
                .map(|index| {
                    let name = format!("project-{index:02}");
                    let dir = tmp.path().join(&name);
                    std::fs::create_dir_all(&dir).expect("create test directory");
                    test_support::make_package(&name, &dir)
                })
                .collect()
        }

        #[test]
        fn project_list_renders_framework_overflow_affordance() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let projects = make_many_packages(&tmp, 40);
            let mut app = make_app(&projects);

            let rendered = buffer_text_sized(&mut app, 100, 18);

            assert!(
                rendered.contains("1 of"),
                "project list should render the framework-owned overflow marker:\n{rendered}"
            );
        }

        #[test]
        fn finder_results_render_framework_overflow_affordance() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let projects = make_many_packages(&tmp, 40);
            let mut app = make_app(&projects);
            input::open_finder(&mut app);
            let result_count = app.project_list.finder.index.len();
            app.project_list.finder.results = (0..result_count).collect();
            app.project_list.finder.total = result_count;

            let rendered = buffer_text_sized(&mut app, 100, 20);

            assert!(rendered.contains("Find Anything"));
            assert!(
                rendered.contains("1 of"),
                "finder should render the framework-owned overflow marker"
            );
        }

        #[test]
        fn settings_popup_renders_framework_overflow_affordance() {
            let mut app = make_app(&[]);
            open_settings_overlay(&mut app);

            let rendered = buffer_text_sized(&mut app, 100, 18);

            assert!(rendered.contains("Settings"));
            assert!(
                rendered.contains("1 of"),
                "settings should render the framework-owned overflow marker"
            );
        }

        #[test]
        fn clean_confirm_popup_shows_resolved_out_of_tree_target_dir() {
            let project_dir = PathBuf::from("/projects/demo");
            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);

            let custom_target = PathBuf::from("/projects/out-of-tree-target");
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .upsert(WorkspaceMetadata {
                    declared_checkout_root:   AbsolutePath::from(project_dir.clone()),
                    target_directory:         AbsolutePath::from(custom_target.clone()),
                    packages:                 std::collections::HashMap::new(),
                    fingerprint:              ManifestFingerprint {
                        manifest:       FileStamp {
                            content_hash: [0_u8; 32],
                        },
                        lockfile:       None,
                        rust_toolchain: None,
                        configs:        std::collections::BTreeMap::new(),
                    },
                    out_of_tree_target_bytes: TargetSizeMeasurement::AwaitingExternalWalk,
                });

            app.open_ready_confirmation_for_test(ConfirmAction::Clean(AbsolutePath::from(
                project_dir,
            )));
            let rendered = buffer_text(&mut app);

            assert!(
                rendered.contains("Run cargo clean?"),
                "prompt line still renders"
            );
            let expected = project::home_relative_path(custom_target.as_path());
            assert!(
                rendered.contains(&expected),
                "resolved out-of-tree target dir is shown in the popup (expected {expected:?})"
            );
        }

        fn upsert_fake_package_metadata(
            app: &App,
            project_dir: &Path,
            license: Option<&str>,
            homepage: Option<&str>,
            repository: Option<&str>,
        ) {
            let root = AbsolutePath::from(project_dir);
            let manifest = AbsolutePath::from(project_dir.join("Cargo.toml"));
            let pkg_id = PackageId {
                repr: "demo-id".into(),
            };
            let pkg = PackageRecord {
                name:          "demo".into(),
                version:       Version::new(0, 1, 0),
                edition:       "2021".into(),
                description:   ManifestDescription::Unreported,
                license:       license
                    .map(String::from)
                    .map_or(ManifestLicense::Unreported, ManifestLicense::Reported),
                homepage:      homepage
                    .map(String::from)
                    .map_or(ManifestHomepage::Unreported, ManifestHomepage::Reported),
                repository:    repository
                    .map(String::from)
                    .map_or(ManifestRepository::Unreported, ManifestRepository::Reported),
                manifest_path: manifest,
                targets:       Vec::new(),
                publish:       PublishPolicy::Any,
            };
            let mut packages = std::collections::HashMap::new();
            packages.insert(pkg_id, pkg);
            let workspace_metadata = WorkspaceMetadata {
                declared_checkout_root: root,
                target_directory: AbsolutePath::from(project_dir.join("target")),
                packages,
                fingerprint: ManifestFingerprint {
                    manifest:       FileStamp {
                        content_hash: [0_u8; 32],
                    },
                    lockfile:       None,
                    rust_toolchain: None,
                    configs:        std::collections::BTreeMap::new(),
                },
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            };
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .upsert(workspace_metadata);
        }

        #[test]
        fn package_pane_renders_metadata_edition_license_homepage_repository() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");
            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            upsert_fake_package_metadata(
                &app,
                &project_dir,
                Some("MIT"),
                Some("a.test/hp"),
                Some("a.test/rp"),
            );
            // Use a taller backend so the package pane's full field list
            // fits without scrolling — recent steps added rows (Targets /
            // Lint / CI / Disk breakdown) ahead of Edition..Repository.
            let rendered = buffer_text_sized(&mut app, 120, 80);

            // All four Step-4 field labels must be present when their
            // corresponding value is populated (edition is always set by
            // the fake metadata). Value fragments are kept short to fit
            // the test backend's 120-column layout once the package pane
            // has split off its allotted share.
            for label in ["Edition", "License", "Homepage", "Repository"] {
                assert!(
                    rendered.contains(label),
                    "{label} label missing from rendered package pane"
                );
            }
            assert!(rendered.contains("2021"), "edition value (2021) missing");
            assert!(rendered.contains("MIT"), "license value missing");
            assert!(rendered.contains("a.test/hp"), "homepage value missing");
            assert!(rendered.contains("a.test/rp"), "repository value missing");
        }

        #[test]
        fn package_pane_renders_em_dash_for_missing_metadata_fields() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");
            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);
            upsert_fake_package_metadata(&app, &project_dir, None, None, None);
            // Taller backend so the full field list fits — see the sibling
            // test for why the default 120×40 isn't enough here.
            let rendered = buffer_text_sized(&mut app, 120, 80);

            // Absent manifest fields render as `—`. Count dashes in the
            // rendered screen — license / homepage / repository are all
            // None here, so at least three should show.
            let dash_count = rendered.matches('—').count();
            assert!(
                dash_count >= 3,
                "expected at least 3 em-dash placeholders for missing \
                 license/homepage/repository, got {dash_count}"
            );
        }

        #[test]
        fn package_pane_renders_target_and_non_target_disk_breakdown() {
            // When the walker has reported the breakdown, the Package
            // pane shows two rows beneath `Disk` — `target/` and `other` —
            // so the user can see at a glance which half of their disk is
            // build artifact vs source. Uses the bytes reported by
            // handle_bg_msg::DiskUsageBatch.
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");
            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);

            // Stage a disk-usage batch with a clearly-split breakdown.
            // 10 MiB target, 2 MiB source: assert both lines render with
            // distinct byte formatting.
            let abs_path = AbsolutePath::from(project_dir);
            let sizes = DirSizes {
                total:                 12 * 1024 * 1024,
                in_project_target:     10 * 1024 * 1024,
                in_project_non_target: 2 * 1024 * 1024,
                max_source_mtime:      None,
            };
            app.handle_bg_msg(BackgroundMsg::DiskUsageBatch {
                root_path: abs_path.clone(),
                entries:   vec![(abs_path, sizes)],
            });

            let rendered = buffer_text(&mut app);
            assert!(
                rendered.contains("target/"),
                "detail pane must surface the target/ breakdown label"
            );
            assert!(
                rendered.contains("Other"),
                "detail pane must surface the non-target (other) breakdown label"
            );
            assert!(
                rendered.contains("10.0 MiB"),
                "in-target value renders using format_bytes"
            );
            assert!(
                rendered.contains("2.0 MiB"),
                "non-target value renders using format_bytes"
            );
        }

        #[test]
        fn package_pane_renders_out_of_tree_target_size_for_sharer() {
            // When the workspace's target_directory sits outside
            // workspace_root (e.g. redirected via CARGO_TARGET_DIR or an
            // ancestor .cargo/config.toml), the per-project walker can't
            // reach it. The cached walk fills in the sharer target size,
            // which shows up beneath Disk as `target/ (out of tree)`.
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            let shared_target = tmp.path().join("shared-target");
            std::fs::create_dir_all(&project_dir).expect("create test directory");
            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);

            let root = AbsolutePath::from(project_dir);
            let target = AbsolutePath::from(shared_target);
            {
                let store = app.scan.metadata_store_handle();
                let mut guard = store.lock().expect("lock test store");
                guard.upsert(WorkspaceMetadata {
                    declared_checkout_root:   root,
                    target_directory:         target,
                    packages:                 std::collections::HashMap::new(),
                    fingerprint:              ManifestFingerprint {
                        manifest:       FileStamp {
                            content_hash: [0_u8; 32],
                        },
                        lockfile:       None,
                        rust_toolchain: None,
                        configs:        std::collections::BTreeMap::new(),
                    },
                    out_of_tree_target_bytes: TargetSizeMeasurement::Measured(42 * 1024 * 1024),
                });
            }

            let rendered = buffer_text(&mut app);
            assert!(
                rendered.contains("out of tree"),
                "sharer detail pane must surface the out-of-tree target label"
            );
            assert!(
                rendered.contains("42.0 MiB"),
                "out-of-tree target size renders using format_bytes"
            );
        }

        /// Helper for the shared-target popup tests: stage two project
        /// metadata "arrivals" pointing at the same `target_directory`,
        /// so the `TargetDirIndex` reports sibling B when we confirm a
        /// clean on A.
        fn upsert_shared_target_metadata(
            app: &mut App,
            primary_dir: &Path,
            sibling_dirs: &[&Path],
            target_dir: &Path,
        ) {
            for dir in std::iter::once(primary_dir).chain(sibling_dirs.iter().copied()) {
                let root = AbsolutePath::from(dir);
                let manifest = AbsolutePath::from(dir.join("Cargo.toml"));
                let pkg_name = dir
                    .file_name()
                    .map_or_else(|| "demo".to_string(), |n| n.to_string_lossy().into_owned());
                let pkg_id = PackageId {
                    repr: format!("{pkg_name}-id"),
                };
                let pkg = PackageRecord {
                    name:          pkg_name,
                    version:       Version::new(0, 1, 0),
                    edition:       "2021".into(),
                    description:   ManifestDescription::Unreported,
                    license:       ManifestLicense::Unreported,
                    homepage:      ManifestHomepage::Unreported,
                    repository:    ManifestRepository::Unreported,
                    manifest_path: manifest,
                    targets:       Vec::new(),
                    publish:       PublishPolicy::Any,
                };
                let mut packages = std::collections::HashMap::new();
                packages.insert(pkg_id, pkg);
                let target_directory = AbsolutePath::from(target_dir);
                let workspace_metadata = WorkspaceMetadata {
                    out_of_tree_target_bytes: TargetSizeMeasurement::initial(
                        &target_directory,
                        &root,
                    ),
                    declared_checkout_root: root.clone(),
                    target_directory,
                    packages,
                    fingerprint: ManifestFingerprint {
                        manifest:       FileStamp {
                            content_hash: [0_u8; 32],
                        },
                        lockfile:       None,
                        rust_toolchain: None,
                        configs:        std::collections::BTreeMap::new(),
                    },
                };
                // Route through handle_bg_msg so the TargetDirIndex gets
                // refreshed alongside the store (Step 6c handler path).
                let store = app.scan.metadata_store_handle();
                let generation = store
                    .lock()
                    .expect("lock test store")
                    .next_generation(&root);
                app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                    workspace_root: root,
                    generation,
                    result: Ok(workspace_metadata),
                });
            }
        }

        #[test]
        fn clean_confirm_popup_lists_affected_siblings_on_shared_target() {
            let primary_dir = PathBuf::from("/projects/main");
            let sibling_dir = PathBuf::from("/projects/feat");
            let target_dir = PathBuf::from("/projects/shared-target");
            let mut app = make_app(&[
                test_support::make_package("main", &primary_dir),
                test_support::make_package("feat", &sibling_dir),
            ]);
            upsert_shared_target_metadata(
                &mut app,
                &primary_dir,
                &[sibling_dir.as_path()],
                &target_dir,
            );

            app.open_ready_confirmation_for_test(ConfirmAction::Clean(AbsolutePath::from(
                primary_dir,
            )));
            let rendered = buffer_text(&mut app);

            assert!(
                rendered.contains("Also affects:"),
                "shared-target popup should label the collateral list"
            );
            let sibling_label = project::home_relative_path(sibling_dir.as_path());
            assert!(
                rendered.contains(&sibling_label),
                "sibling path should appear in the affected list (expected {sibling_label:?})"
            );
        }

        #[test]
        fn clean_confirm_popup_falls_back_to_in_tree_target_without_metadata() {
            let project_dir = PathBuf::from("/projects/demo");
            let mut app = make_app(&[test_support::make_package("demo", &project_dir)]);

            app.open_ready_confirmation_for_test(ConfirmAction::Clean(AbsolutePath::from(
                project_dir.clone(),
            )));
            let rendered = buffer_text(&mut app);

            let fallback_target = project_dir.join("target");
            let expected = project::home_relative_path(fallback_target.as_path());
            assert!(
                rendered.contains(&expected),
                "without metadata, popup shows the default <project>/target (expected {expected:?})"
            );
        }

        #[test]
        fn clean_group_confirm_popup_lists_all_checkouts() {
            // Selecting Clean on a worktree-group root should open the
            // confirm popup with every checkout listed — the UX regression
            // was that the WorktreeGroup arm was stubbed out so the popup
            // never appeared at all.
            let primary = PathBuf::from("/projects/main");
            let linked_a = PathBuf::from("/projects/feat-a");
            let linked_b = PathBuf::from("/projects/feat-b");
            let mut app = make_app(&[]);
            app.open_ready_confirmation_for_test(ConfirmAction::CleanGroup {
                primary: AbsolutePath::from(primary.clone()),
                linked:  vec![
                    AbsolutePath::from(linked_a.clone()),
                    AbsolutePath::from(linked_b.clone()),
                ],
            });
            let rendered = buffer_text_sized(&mut app, 160, 40);

            assert!(
                rendered.contains("Run cargo clean on all checkouts?"),
                "group confirm uses the fan-out prompt"
            );
            assert!(
                rendered.contains("Checkouts:"),
                "group confirm labels the checkout list"
            );
            for dir in [&primary, &linked_a, &linked_b] {
                let label = project::home_relative_path(dir.as_path());
                assert!(
                    rendered.contains(&label),
                    "every checkout appears in the popup (expected {label:?})"
                );
            }
        }

        // ── Output-pane linewise yank ─────────────────────────────────────

        /// Test clipboard backend that records the most recent write.
        #[derive(Default)]
        struct RecordingClipboard {
            written: Option<String>,
        }

        impl ClipboardBackend for RecordingClipboard {
            fn write_clipboard(&mut self, text: &str) -> Result<(), ClipboardError> {
                self.written = Some(text.to_string());
                Ok(())
            }
        }

        /// Open the output pane with `lines` and render once so the viewport
        /// syncs to the streaming tail (the realistic open state).
        fn open_output(app: &mut App, lines: &[&str]) {
            app.set_example_output(lines.iter().map(|line| (*line).to_string()).collect());
            let _ = buffer_text_sized(app, 120, 48);
        }

        #[test]
        fn output_row_click_selects_clicked_line() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // Opening follows the tail, so the cursor starts on the last row.
            assert_eq!(app.focused_pane_id(), PaneId::Output);
            assert!(app.panes.output.is_following());

            let (x, y) = output_point(&app, 1);
            click(&mut app, x, y);

            assert_eq!(app.focused_pane_id(), PaneId::Output);
            assert_eq!(
                app.panes.output.viewport.pos(),
                1,
                "clicking the second output line selects row index 1",
            );
            assert!(
                !app.panes.output.is_following(),
                "selecting an interior row freezes the view off the tail",
            );
        }

        #[test]
        fn output_drag_selects_the_line_range_and_yanks_it() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // Press on "beta" (row 1) positions the cursor; dragging to "delta"
            // (row 3) enters visual mode anchored at the press row and grows the
            // range to cover the pointer.
            let (x1, y1) = output_point(&app, 1);
            click(&mut app, x1, y1);
            let (x3, y3) = output_point(&app, 3);
            drag(&mut app, x3, y3);

            assert!(app.panes.output.selection().is_visual());
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 1, last: 3 }
            );

            // Dragging back up past the anchor flips the range without losing it.
            let (x0, y0) = output_point(&app, 0);
            drag(&mut app, x0, y0);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 0, last: 1 }
            );

            // Drag down again, then yank the selected lines.
            drag(&mut app, x3, y3);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 1, last: 3 }
            );

            let mut clipboard = RecordingClipboard::default();
            app.copy_focused_selection_with_backend(&mut clipboard);
            assert_eq!(clipboard.written.as_deref(), Some("beta\ngamma\ndelta"));
        }

        #[test]
        fn output_click_after_drag_clears_the_selection_to_the_clicked_line() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // Drag out a multi-line range.
            let (x1, y1) = output_point(&app, 1);
            click(&mut app, x1, y1);
            let (x3, y3) = output_point(&app, 3);
            drag(&mut app, x3, y3);
            assert!(app.panes.output.selection().is_visual());
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 1, last: 3 }
            );

            // A fresh click (no drag) collapses the range to just the clicked
            // line and leaves visual mode, so it does not extend from the old
            // anchor.
            let (x0, y0) = output_point(&app, 0);
            click(&mut app, x0, y0);
            assert!(!app.panes.output.selection().is_visual());
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 0, last: 0 }
            );

            // Dragging again anchors at the new click, not the stale one.
            let (x2, y2) = output_point(&app, 2);
            drag(&mut app, x2, y2);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 0, last: 2 }
            );
        }

        #[test]
        fn output_drag_ignored_when_output_not_focused() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma"]);

            // Focus elsewhere; a stray drag must not start an output selection.
            app.set_focus(FocusedPane::App(AppPaneId::ProjectList));
            let (x, y) = output_point(&app, 0);
            drag(&mut app, x, y);

            assert!(!app.panes.output.selection().is_visual());
        }

        /// Regression: with the diagnostics panes shown first (recording their
        /// content area), switching to Output and clicking must land on Output —
        /// the hidden Lints/CiRuns rects are reset each frame so they cannot
        /// claim the click.
        #[test]
        fn output_click_does_not_hit_stale_diagnostics_rect() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);

            // Render once with output empty so the bottom row shows Lints/CiRuns
            // and they record a content area over the bottom strip.
            let _ = buffer_text_sized(&mut app, 120, 40);

            // Now show output (hiding Lints/CiRuns) and click an output line.
            open_output(&mut app, &["alpha", "beta", "gamma"]);
            let (x, y) = output_point(&app, 0);
            click(&mut app, x, y);

            assert_eq!(
                app.focused_pane_id(),
                PaneId::Output,
                "the click must focus Output, not a hidden diagnostics pane",
            );
            assert_eq!(app.panes.output.viewport.pos(), 0);
        }

        #[test]
        fn output_toggle_visual_enters_and_leaves_visual_mode() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma"]);

            assert_eq!(app.focused_pane_id(), PaneId::Output);
            assert!(app.panes.output.is_following());

            // There is always a selection — at rest the single cursor row.
            assert_eq!(output_count(&app), 1);

            // Entering vim visual-line mode anchors on the cursor row.
            let live = app.inflight.example_output().to_vec();
            app.panes.output.toggle_visual(&live);
            assert!(app.panes.output.selection().is_visual());
            assert_eq!(output_count(&app), 1);

            // Toggling again leaves visual mode, collapsing to the cursor row.
            let live = app.inflight.example_output().to_vec();
            app.panes.output.toggle_visual(&live);
            assert!(!app.panes.output.selection().is_visual());
            assert_eq!(output_count(&app), 1);
        }

        #[test]
        fn output_v_is_inert_without_vim() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma"]);

            // `V` is the vim affordance; with vim navigation off it does nothing.
            press_key(&mut app, KeyCode::Char('V'));
            assert!(!app.panes.output.selection().is_visual());
            assert!(app.panes.output.is_following());
            assert_eq!(output_count(&app), 1);
        }

        #[test]
        fn output_selection_extends_and_yanks_against_snapshot() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            press_shift_key(&mut app, KeyCode::Up); // extend up one row, freezing
            press_shift_key(&mut app, KeyCode::Up); // extend up another row

            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 2, last: 4 }
            );

            // Streaming output after the snapshot must not drift the frozen range.
            app.inflight
                .apply_example_progress("epsilon-updated".to_string());
            app.inflight.example_output_mut().push("zeta".to_string());

            let mut clipboard = RecordingClipboard::default();
            app.copy_focused_selection_with_backend(&mut clipboard);

            assert_eq!(clipboard.written.as_deref(), Some("gamma\ndelta\nepsilon"));
            assert!(
                app.panes.output.is_following(),
                "a yank collapses back to following the tail",
            );
            assert_eq!(output_count(&app), 1);
        }

        #[test]
        fn output_ctrl_a_selects_all_lines_and_yanks_them() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta"]);

            input::handle_event(
                &mut app,
                &Event::Key(KeyEvent {
                    code:      KeyCode::Char('a'),
                    modifiers: KeyModifiers::CONTROL,
                    kind:      KeyEventKind::Press,
                    state:     crossterm::event::KeyEventState::NONE,
                }),
            );

            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 0, last: 3 },
                "Ctrl-A selects every line",
            );
            assert_eq!(output_count(&app), 4, "the selection spans every line");

            let mut clipboard = RecordingClipboard::default();
            app.copy_focused_selection_with_backend(&mut clipboard);
            assert_eq!(
                clipboard.written.as_deref(),
                Some("alpha\nbeta\ngamma\ndelta"),
            );
        }

        #[test]
        fn output_esc_collapses_vim_visual_to_the_cursor_row() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app_vim(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // Enter visual mode at the tail, then extend up one row.
            press_key(&mut app, KeyCode::Char('V'));
            press_key(&mut app, KeyCode::Up);
            let _ = buffer_text_sized(&mut app, 120, 40);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 3, last: 4 }
            );

            // Esc leaves visual mode, collapsing the selection back to the single
            // cursor row where the user was reading — not snapping to the tail.
            press_key(&mut app, KeyCode::Esc);
            assert!(!app.panes.output.selection().is_visual());
            assert_eq!(output_count(&app), 1);
            assert_eq!(
                app.panes.output.viewport.pos(),
                3,
                "collapse leaves the cursor where the visual range ended",
            );
            assert!(
                !app.panes.output.is_following(),
                "the view stays where the user was reading, not at the tail",
            );
        }

        #[test]
        fn output_shift_arrows_grow_the_selection_from_the_cursor_row() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // Opening follows the tail; the at-rest selection is the cursor row.
            assert!(app.panes.output.is_following());
            assert_eq!(output_count(&app), 1);

            // Shift+Up grows the selection upward from the anchor (no vim needed).
            press_shift_key(&mut app, KeyCode::Up);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 3, last: 4 },
                "the selection spans the anchor row and the row above",
            );
            assert!(
                !app.panes.output.is_following(),
                "extending the selection freezes the view off the tail",
            );

            // Shift+Down shrinks it back toward the anchor.
            press_shift_key(&mut app, KeyCode::Down);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 4, last: 4 }
            );
        }

        #[test]
        fn shift_arrows_do_nothing_outside_the_output_pane() {
            let mut app = make_app(&[
                test_support::make_package("first", Path::new("/tmp/first")),
                test_support::make_package("second", Path::new("/tmp/second")),
            ]);
            app.set_focus(FocusedPane::App(AppPaneId::ProjectList));
            let _ = buffer_text_sized(&mut app, 120, 40);
            app.project_list.move_down();
            assert_eq!(app.project_list.cursor(), 1);

            // Shift+arrows are an output-only gesture; in other panes they are
            // inert (they would only duplicate the plain arrow navigation).
            press_shift_key(&mut app, KeyCode::Up);
            assert_eq!(
                app.project_list.cursor(),
                1,
                "Shift+Up is inert outside Output",
            );
            press_shift_key(&mut app, KeyCode::Down);
            assert_eq!(
                app.project_list.cursor(),
                1,
                "Shift+Down is inert outside Output",
            );
        }

        #[test]
        fn output_ctrl_shift_up_selects_from_the_cursor_to_the_top() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // Park the cursor on an interior row; the at-rest selection follows it.
            press_key(&mut app, KeyCode::Up);
            press_key(&mut app, KeyCode::Up);
            assert_eq!(app.panes.output.viewport.pos(), 2);
            assert_eq!(output_count(&app), 1);

            // Ctrl+Shift+Up extends the selection from here to row 0.
            press_ctrl_shift_key(&mut app, KeyCode::Up);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 0, last: 2 }
            );
        }

        #[test]
        fn output_ctrl_shift_down_selects_from_the_cursor_to_the_bottom() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            press_key(&mut app, KeyCode::Up);
            press_key(&mut app, KeyCode::Up);
            assert_eq!(app.panes.output.viewport.pos(), 2);

            // Ctrl+Shift+Down extends the selection from here to the last row.
            press_ctrl_shift_key(&mut app, KeyCode::Down);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 2, last: 4 }
            );
        }

        #[test]
        fn output_shift_arrows_extend_and_shrink_an_active_selection() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma", "delta", "epsilon"]);

            // The at-rest selection is the tail row; grow it upward with Shift+Up.
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 4, last: 4 }
            );

            press_shift_key(&mut app, KeyCode::Up);
            press_shift_key(&mut app, KeyCode::Up);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 2, last: 4 },
                "Shift+Up extends the selection from the anchor",
            );

            // Shift+Down shrinks it back toward the anchor.
            press_shift_key(&mut app, KeyCode::Down);
            assert_eq!(
                output_range(&app),
                crate::tui::panes::OutputSelectionRange::Rows { first: 3, last: 4 },
                "Shift+Down shrinks the selection",
            );
        }

        #[test]
        fn output_esc_collapses_vim_visual_before_requesting_termination() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app_vim(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma"]);
            // A process is still streaming while the user enters visual mode.
            app.inflight.set_example_running(Some("demo".to_string()));

            press_key(&mut app, KeyCode::Char('V'));
            assert!(app.panes.output.selection().is_visual());

            // First Esc leaves visual mode — it must NOT kill the run.
            press_key(&mut app, KeyCode::Esc);
            assert!(!app.panes.output.selection().is_visual());
            assert!(
                app.inflight.example_running().is_some(),
                "leaving visual mode must not stop the running process",
            );

            // Second Esc submits termination but leaves the run live until the actor
            // reports whether it sent the signal.
            press_key(&mut app, KeyCode::Esc);
            assert!(app.inflight.example_running().is_some());
            assert!(matches!(
                app.inflight.owned_run_termination(),
                crate::tui::state::OwnedRunTermination::RequestPending { .. }
            ));
            assert!(
                !app.inflight
                    .example_output()
                    .iter()
                    .any(|line| line == "── killed ──"),
                "submission alone must not claim the actor sent a signal",
            );
        }

        #[test]
        fn output_title_shows_visual_hint_even_while_running() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app_vim(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma"]);
            app.inflight.set_example_running(Some("demo".to_string()));

            // At rest (collapsed, following), the title advertises the run.
            let running = buffer_text_sized(&mut app, 120, 40);
            assert!(
                running.contains("Running: demo"),
                "title shows the running process before entering visual mode",
            );

            press_key(&mut app, KeyCode::Char('V'));
            let visual = buffer_text_sized(&mut app, 120, 40);
            assert!(
                visual.contains("visual") && visual.contains("y copy"),
                "pressing V switches the title to the visual hint even while running",
            );
        }

        #[test]
        fn output_title_keeps_target_path_after_run_finishes() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha"]);
            app.inflight
                .set_example_title(Some("workspace/member/smoke".to_string()));
            app.inflight
                .set_example_running(Some("workspace/member/smoke (dev)".to_string()));

            let running = buffer_text_sized(&mut app, 120, 40);
            assert!(
                running.contains("Running: workspace/member/smoke"),
                "running title includes target path",
            );

            app.inflight.set_example_running(None);
            let finished = buffer_text_sized(&mut app, 120, 40);
            assert!(
                finished.contains("Output: workspace/member/smoke"),
                "finished output title keeps target path",
            );
        }

        #[test]
        fn output_yank_strips_ansi_from_selection() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["\u{1b}[31mred line\u{1b}[0m"]);

            // The at-rest selection is the cursor row; yank copies it ANSI-stripped.
            let mut clipboard = RecordingClipboard::default();
            app.copy_focused_selection_with_backend(&mut clipboard);

            assert_eq!(clipboard.written.as_deref(), Some("red line"));
        }

        #[test]
        fn output_render_drops_non_sgr_escape_sequences() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(
                &mut app,
                &["before \u{1b}[6nafter", "start \u{1b}Pignored\u{1b}\\end"],
            );

            let text = buffer_text_sized(&mut app, 120, 40);
            assert!(text.contains("before after"));
            assert!(text.contains("start end"));
            assert!(!text.contains('\u{1b}'));
            assert!(!text.contains("[6n"));
            assert!(!text.contains("ignored"));
        }

        #[test]
        fn output_vim_esc_collapses_then_a_second_esc_closes_the_pane() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app_vim(&[project]);
            open_output(&mut app, &["alpha", "beta"]);

            // Enter visual mode, then extend so the selection spans two rows.
            press_key(&mut app, KeyCode::Char('V'));
            press_key(&mut app, KeyCode::Up);
            assert!(app.panes.output.selection().is_visual());

            // First Esc leaves visual mode without closing the pane.
            press_key(&mut app, KeyCode::Esc);
            assert!(!app.panes.output.selection().is_visual());
            assert!(
                !app.inflight.example_output().is_empty(),
                "the first Esc only leaves visual mode, not the pane",
            );
            assert_eq!(app.focused_pane_id(), PaneId::Output);

            // Second Esc closes the pane.
            press_key(&mut app, KeyCode::Esc);
            assert!(
                app.inflight.example_output().is_empty(),
                "the second Esc closes the pane",
            );
            assert_eq!(app.focused_pane_id(), PaneId::Targets);
        }

        #[test]
        fn focused_output_selection_row_highlight_fills_full_width() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta", "gamma"]);

            assert_eq!(app.focused_pane_id(), PaneId::Output);
            assert!(
                app.panes.output.is_following(),
                "cursor sits on the tail row"
            );

            let backend = TestBackend::new(120, 40);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            terminal
                .draw(|frame| render::ui(frame, &mut app))
                .expect("draw test frame");
            let buffer = terminal.backend().buffer().clone();
            // Find the tail row ("gamma") — the one-line selection while following.
            let (text_col, y) =
                crate::tui::test_support::find_text_cell(&buffer, buffer.area, "gamma")
                    .expect("the tail row is rendered");

            // A cell well past the 5-char text must carry the selection
            // background — the cursor row is a one-line selection, drawn in the
            // single selection color — so the highlight spans the full width.
            let probe = buffer[(text_col + 30, y)].bg;
            assert_eq!(
                probe,
                tui_pane::finder_match_bg(),
                "selection row highlight should fill the full pane width",
            );
        }

        #[test]
        fn selection_row_highlight_covers_ansi_colored_log_text() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            // A green ANSI segment followed by plain text — the colored span
            // carries its own background, which must not punch a hole in the
            // row highlight.
            open_output(&mut app, &["\u{1b}[32mINFO\u{1b}[0m starting up"]);

            assert_eq!(app.focused_pane_id(), PaneId::Output);

            let backend = TestBackend::new(120, 40);
            let mut terminal = Terminal::new(backend).expect("create test terminal");
            terminal
                .draw(|frame| render::ui(frame, &mut app))
                .expect("draw test frame");
            let buffer = terminal.backend().buffer().clone();
            let (col, y) = crate::tui::test_support::find_text_cell(&buffer, buffer.area, "INFO")
                .expect("the colored log line is rendered");

            // The 'I' of the green "INFO" must carry the selection-row background
            // (the cursor row is a one-line selection), not the bare default
            // behind the colored glyph.
            assert_eq!(
                buffer[(col, y)].bg,
                tui_pane::finder_match_bg(),
                "the highlight must cover the ANSI-colored text, not just the padding",
            );
            // And the green foreground survives the highlight.
            assert_eq!(buffer[(col, y)].fg, ratatui::style::Color::Green);
        }

        #[test]
        fn overlaid_output_steals_focus_from_hidden_diagnostics_pane() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta"]);

            // Simulate the stale focus left when a pane that the Output layout
            // hides was focused before output appeared.
            app.set_focus_to_pane(PaneId::CiRuns);
            assert_eq!(app.focused_pane_id(), PaneId::CiRuns);

            // Rendering reconciles focus to the visible bottom-row pane.
            let _ = buffer_text_sized(&mut app, 120, 40);
            assert_eq!(
                app.focused_pane_id(),
                PaneId::Output,
                "focus must not stay on a pane the Output overlay hides",
            );
        }

        #[test]
        fn closing_output_releases_focus_to_a_visible_pane() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            super::panes::seed_single_example_metadata(
                &app,
                &AbsolutePath::from("/tmp/demo"),
                "example",
            );
            open_output(&mut app, &["alpha", "beta"]);
            assert_eq!(app.focused_pane_id(), PaneId::Output);

            // Output emptied without the Esc-close path redirecting focus.
            app.inflight.example_output_mut().clear();

            let _ = buffer_text_sized(&mut app, 120, 40);
            assert_eq!(
                app.focused_pane_id(),
                PaneId::Targets,
                "focus must not stay on the Output pane once it is hidden",
            );
        }

        #[test]
        fn output_yank_copies_the_cursor_row_by_default() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["alpha", "beta"]);

            // The cursor row is always a one-line selection, so a yank copies it
            // (here the followed tail row) rather than copying nothing.
            let mut clipboard = RecordingClipboard::default();
            app.copy_focused_selection_with_backend(&mut clipboard);

            assert_eq!(clipboard.written.as_deref(), Some("beta"));
        }

        #[test]
        fn output_scroll_up_freezes_and_end_resumes_follow() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["a", "b", "c", "d", "e"]);

            assert!(app.panes.output.is_following());
            press_key(&mut app, KeyCode::Up);
            assert!(
                !app.panes.output.is_following(),
                "scrolling up freezes the view",
            );
            press_key(&mut app, KeyCode::End);
            assert!(
                app.panes.output.is_following(),
                "End resumes following the tail",
            );
        }

        #[test]
        fn output_process_exit_holds_a_range_but_resumes_when_collapsed() {
            let project = test_support::make_package("demo", Path::new("/tmp/demo"));
            let mut app = make_app(&[project]);
            open_output(&mut app, &["a", "b", "c"]);

            // Collapsed but scrolled up: a process exit snaps back to the tail so
            // the final output shows.
            press_key(&mut app, KeyCode::Up);
            assert!(!app.panes.output.is_following());
            app.panes.output.on_process_exit();
            assert!(
                app.panes.output.is_following(),
                "exit resumes follow when the selection is a single collapsed row",
            );

            // A multi-row selection (the user is copying): exit must leave it put.
            let live = app.inflight.example_output().to_vec();
            app.panes.output.select_extend_up(&live);
            assert_eq!(output_count(&app), 2);
            app.panes.output.on_process_exit();
            assert!(
                output_count(&app) >= 2,
                "exit must not collapse a range the user is selecting",
            );
            assert!(
                !app.panes.output.is_following(),
                "exit must not resume follow while a range holds the view",
            );
        }
    }
    mod panes {
        use cargo_metadata::PackageId;
        use cargo_metadata::TargetKind;
        use cargo_metadata::semver::Version;
        use crossterm::event::Event;
        use crossterm::event::KeyCode;
        use crossterm::event::KeyEvent;
        use crossterm::event::KeyModifiers;
        use tui_pane::GlobalAction;

        use super::FocusedDismissal;
        use super::*;
        use crate::config::LintIndicator;
        use crate::lint::LintRun;
        use crate::lint::LintRunDuration;
        use crate::lint::LintRunFinishTime;
        use crate::lint::LintRunPhase;
        use crate::lint::LintRunStatus;
        use crate::project::Cargo;
        use crate::project::CheckoutBisect;
        use crate::project::CommitDate;
        use crate::project::Comparison;
        use crate::project::ExampleGroup;
        use crate::project::FileStamp;
        use crate::project::FirstCommit;
        use crate::project::LibraryTargetKind;
        use crate::project::ManifestDescription;
        use crate::project::ManifestFingerprint;
        use crate::project::ManifestHomepage;
        use crate::project::ManifestLicense;
        use crate::project::ManifestRepository;
        use crate::project::PackageRecord;
        use crate::project::PinnedCommit;
        use crate::project::ProjectInfo;
        use crate::project::ProjectName;
        use crate::project::PublishPolicy;
        use crate::project::PublishStatus;
        use crate::project::RemoteList;
        use crate::project::ResolvedBranch;
        use crate::project::Submodule;
        use crate::project::SubmoduleRepoEnrichment;
        use crate::project::SubmoduleTrackingBranch;
        use crate::project::SubmoduleUrl;
        use crate::project::TargetRecord;
        use crate::project::TargetSizeMeasurement;
        use crate::project::TrackedRef;
        use crate::project::WorkspaceMetadata;
        use crate::project::WorktreeHealth::Normal;
        use crate::tui::app::startup;
        use crate::tui::columns;
        use crate::tui::columns::LintColumnStatus;
        use crate::tui::columns::ProjectDiskAnnotation;
        use crate::tui::columns::ProjectNamePresentation;
        use crate::tui::columns::ProjectRow;
        use crate::tui::columns::RowLifecycle;
        use crate::tui::input;
        use crate::tui::panes::PackageContent;
        use crate::tui::panes::TargetsContent;
        fn test_submodule(name: &str, path: &str) -> Submodule {
            Submodule {
                name:          name.to_string(),
                path:          test_path(path),
                relative_path: name.to_string(),
                url:           SubmoduleUrl::Unspecified,
                branch:        SubmoduleTrackingBranch::Unspecified,
                commit:        PinnedCommit::Absent,
                project_info:  ProjectInfo::default(),
                git_repo:      SubmoduleRepoEnrichment::NotAttached,
            }
        }

        fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
            input::handle_event(app, &Event::Key(KeyEvent::new(code, modifiers)));
        }

        #[test]
        fn collapse_all_anchors_member_selection_to_root() {
            let workspace = make_workspace_project(Some("hana"), "~/rust/hana");
            let member = make_project(Some("hana_core"), "~/rust/hana/crates/hana_core");
            let root = make_workspace_with_members(
                Some("hana"),
                "~/rust/hana",
                vec![inline_group(vec![make_member(
                    Some("hana_core"),
                    "~/rust/hana/crates/hana_core",
                )])],
            );

            let mut app = make_app(&[workspace, member.clone()]);
            apply_items(&mut app, &[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.project_list
                .select_project_in_tree(member.path(), false);

            app.project_list.collapse_all(false);

            assert_eq!(
                app.project_list.selected_row(),
                Some(VisibleRow::Root { node_index: 0 })
            );
        }

        #[test]
        fn expand_all_preserves_selected_project_path() {
            let workspace = make_workspace_project(Some("hana"), "~/rust/hana");
            let member = make_project(Some("hana_core"), "~/rust/hana/crates/hana_core");
            let root = make_workspace_with_members(
                Some("hana"),
                "~/rust/hana",
                vec![inline_group(vec![make_member(
                    Some("hana_core"),
                    "~/rust/hana/crates/hana_core",
                )])],
            );

            let mut app = make_app(&[workspace, member.clone()]);
            apply_items(&mut app, &[root]);
            app.project_list
                .select_project_in_tree(member.path(), false);
            app.project_list.collapse_all(false);

            app.project_list.expand_all(false);

            assert_eq!(
                app.project_list.selected_project_path(),
                Some(member.path().as_path())
            );
        }

        #[test]
        fn name_width_with_gutter_reserves_space_before_lint() {
            assert_eq!(crate::tui::panes::name_width_with_gutter(0), 1);
            assert_eq!(crate::tui::panes::name_width_with_gutter(42), 43);
        }

        #[test]
        fn workspace_structure_counts_tree_children_and_cargo_targets() {
            let mut core = make_package_with_vendored(
                Some("core"),
                "~/ws/crates/core",
                vec![make_vendored(
                    Some("helper"),
                    "~/ws/crates/core/vendor/helper",
                )],
            );
            core.rust.cargo = Cargo {
                library_target_kind: LibraryTargetKind::Library,
                binaries:            Vec::new(),
                examples:            vec![ExampleGroup {
                    category: String::new(),
                    names:    vec!["demo".to_string()],
                }],
                benches:             Vec::new(),
                publish_status:      PublishStatus::NotPublishable,
            };
            let mut cli = make_member(Some("cli"), "~/ws/crates/cli");
            cli.rust.cargo = Cargo {
                library_target_kind: LibraryTargetKind::Absent,
                binaries:            vec!["cli".to_string()],
                examples:            Vec::new(),
                benches:             Vec::new(),
                publish_status:      PublishStatus::NotPublishable,
            };

            let mut root = make_workspace_with_members(
                Some("ws"),
                "~/ws",
                vec![inline_group(vec![core, cli])],
            );
            let RootItem::Rust(RustProject::Workspace(ws)) = &mut root else {
                unreachable!("test root should be a workspace");
            };
            ws.rust.cargo = Cargo {
                library_target_kind: LibraryTargetKind::Absent,
                binaries:            Vec::new(),
                examples:            Vec::new(),
                benches:             vec!["smoke".to_string()],
                publish_status:      PublishStatus::NotPublishable,
            };
            ws.rust.vendored = vec![make_vendored(
                Some("root-helper"),
                "~/ws/vendor/root-helper",
            )];
            ws.rust.project_info.submodules = vec![
                test_submodule("native", "~/ws/native"),
                test_submodule("assets", "~/ws/assets"),
            ];

            let mut app = make_app(std::slice::from_ref(&root));
            apply_items(&mut app, &[root]);
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("pane should have rendered test content");
            };
            assert_eq!(
                package.stats_rows,
                vec![
                    ("members", 2),
                    ("vendored", 2),
                    ("submodules", 2),
                    ("lib", 1),
                    ("binary", 1),
                    ("example", 1),
                    ("bench", 1),
                ]
            );
        }

        #[test]
        fn package_structure_counts_direct_vendored_children() {
            let mut package = make_package_with_vendored(
                Some("app"),
                "~/app",
                vec![
                    make_vendored(Some("helper-a"), "~/app/vendor/helper-a"),
                    make_vendored(Some("helper-b"), "~/app/vendor/helper-b"),
                ],
            );
            package.rust.cargo = Cargo {
                library_target_kind: LibraryTargetKind::Absent,
                binaries:            vec!["app".to_string()],
                examples:            Vec::new(),
                benches:             Vec::new(),
                publish_status:      PublishStatus::NotPublishable,
            };
            let root = RootItem::Rust(RustProject::Package(package));

            let mut app = make_app(std::slice::from_ref(&root));
            apply_items(&mut app, &[root]);
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("pane should have rendered test content");
            };
            assert_eq!(package.stats_rows, vec![("vendored", 2), ("binary", 1)]);
        }

        /// Add metadata with one Example target for `project_path`.
        /// The target makes the Targets pane available to focus tests.
        pub(super) fn seed_single_example_metadata(
            app: &App,
            project_path: &AbsolutePath,
            example_name: &str,
        ) {
            let pkg_id = PackageId {
                repr: "demo-id".into(),
            };
            let pkg = PackageRecord {
                name:          "demo".into(),
                version:       Version::new(0, 1, 0),
                edition:       "2021".into(),
                description:   ManifestDescription::Unreported,
                license:       ManifestLicense::Unreported,
                homepage:      ManifestHomepage::Unreported,
                repository:    ManifestRepository::Unreported,
                manifest_path: AbsolutePath::from(project_path.as_path().join("Cargo.toml")),
                targets:       vec![crate::project::TargetRecord {
                    name:              example_name.to_string(),
                    kinds:             vec![TargetKind::Example],
                    required_features: vec![],
                    src_path:          AbsolutePath::from(
                        project_path
                            .as_path()
                            .join(format!("examples/{example_name}.rs")),
                    ),
                }],
                publish:       PublishPolicy::Any,
            };
            let mut packages = std::collections::HashMap::new();
            packages.insert(pkg_id, pkg);
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .upsert(WorkspaceMetadata {
                    declared_checkout_root: project_path.clone(),
                    target_directory: AbsolutePath::from(project_path.as_path().join("target")),
                    packages,
                    fingerprint: ManifestFingerprint {
                        manifest:       FileStamp {
                            content_hash: [0_u8; 32],
                        },
                        lockfile:       None,
                        rust_toolchain: None,
                        configs:        std::collections::BTreeMap::new(),
                    },
                    out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
                });
        }

        #[test]
        fn tabbable_panes_follow_canonical_order() {
            // Targets pane requires workspace metadata.
            let project_path = test_path("~/demo");
            let project = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".to_string()),
                ..Package::default()
            }));
            let mut app = make_app(std::slice::from_ref(&project));
            seed_single_example_metadata(&app, &project_path, "example");
            app.framework.toasts = tui_pane::Toasts::default();
            app.framework.toasts.viewport.set_len(0);
            app.scan.state.phase = ScanPhase::Complete;
            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Unborn,
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Untracked,
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::NotExtracted,
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Untracked,
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::NotFound,
                        local_main_branch: ResolvedBranch::NotFound,
                    },
                ),
            );
            app.ensure_detail_cached();
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![make_ci_run(1, CiStatus::Passed)],
                false,
                0,
            );
            app.ensure_detail_cached();

            let expected_without_toasts = app.tabbable_panes();
            assert!(expected_without_toasts.contains(&PaneId::Cpu));
            let cpu_index = expected_without_toasts
                .iter()
                .position(|pane| *pane == PaneId::Cpu)
                .expect("CPU pane should be tabbable");
            let targets_index = expected_without_toasts
                .iter()
                .position(|pane| *pane == PaneId::Targets)
                .expect("Targets pane should be tabbable");
            assert!(cpu_index < targets_index);

            app.show_timed_toast("Settings", "Updated");
            let expected_with_toasts = app.tabbable_panes();

            assert_eq!(
                expected_with_toasts,
                expected_without_toasts
                    .iter()
                    .copied()
                    .chain(std::iter::once(PaneId::Toasts))
                    .collect::<Vec<_>>()
            );

            for &pane in &expected_with_toasts[1..] {
                press(&mut app, KeyCode::Tab, KeyModifiers::NONE);
                assert_eq!(app.focused_pane_id(), pane);
            }
            press(&mut app, KeyCode::Tab, KeyModifiers::SHIFT);
            assert_eq!(
                app.focused_pane_id(),
                expected_with_toasts[expected_with_toasts.len() - 2]
            );
        }

        #[test]
        fn cpu_pane_selection_persists_across_project_changes() {
            let project_a = make_project(Some("a"), "~/a");
            let project_b = make_project(Some("b"), "~/b");
            let mut app = make_app(&[project_a, project_b]);
            app.set_focus_to_pane(PaneId::Cpu);
            app.panes.cpu.viewport.set_pos(1);
            app.project_list.set_cursor(1);

            app.sync_selected_project();

            assert_eq!(app.panes.cpu.viewport.pos(), 1);
        }

        #[test]
        fn new_toasts_do_not_steal_focus() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);
            app.set_focus_to_pane(PaneId::Git);

            app.show_timed_toast("Settings", "Updated");
            assert_eq!(app.focused_pane_id(), PaneId::Git);

            let _ = app
                .framework
                .toasts
                .start_task("Startup lints", "Running startup lint jobs...");
            assert_eq!(app.focused_pane_id(), PaneId::Git);
        }

        #[test]
        fn metadata_arrival_populates_selected_tree_project_targets() {
            // Targets pane data comes exclusively from the `cargo metadata`
            // result. A CargoMetadata arrival with an Example target lights up
            // the pane.

            let project = make_project(Some("demo"), "/never-real/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.scan.state.phase = ScanPhase::Complete;
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            app.ensure_detail_cached();
            let example_count = match app.panes.targets.content() {
                TargetsContent::Available(data) => Some(data.examples.len()),
                TargetsContent::Unavailable => None,
            };
            assert_eq!(
                example_count,
                Some(0),
                "pre-metadata: Targets pane is empty"
            );
            assert!(!app.tabbable_panes().contains(&PaneId::Targets));

            let workspace_root = AbsolutePath::from("/never-real/demo");
            let manifest_path = AbsolutePath::from("/never-real/demo/Cargo.toml");
            let example = TargetRecord {
                name:              "tracked_row_paths".to_string(),
                kinds:             vec![TargetKind::Example],
                required_features: vec![],
                src_path:          AbsolutePath::from(
                    "/never-real/demo/examples/tracked_row_paths.rs",
                ),
            };
            let pkg_id = PackageId {
                repr: "demo-id".into(),
            };
            let pkg = PackageRecord {
                name: "demo".into(),
                version: Version::new(0, 1, 0),
                edition: "2021".into(),
                description: ManifestDescription::Unreported,
                license: ManifestLicense::Unreported,
                homepage: ManifestHomepage::Unreported,
                repository: ManifestRepository::Unreported,
                manifest_path,
                targets: vec![example],
                publish: PublishPolicy::Any,
            };
            let mut packages = std::collections::HashMap::new();
            packages.insert(pkg_id, pkg);
            let workspace_metadata = WorkspaceMetadata {
                declared_checkout_root: workspace_root.clone(),
                target_directory: AbsolutePath::from("/never-real/demo/target"),
                packages,
                fingerprint: ManifestFingerprint {
                    manifest:       FileStamp {
                        content_hash: [0_u8; 32],
                    },
                    lockfile:       None,
                    rust_toolchain: None,
                    configs:        std::collections::BTreeMap::new(),
                },
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            };
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .next_generation(&workspace_root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root,
                generation,
                result: Ok(workspace_metadata),
            });
            app.ensure_detail_cached();
            let example_count = match app.panes.targets.content() {
                TargetsContent::Available(data) => Some(data.examples.len()),
                TargetsContent::Unavailable => None,
            };
            assert_eq!(
                example_count,
                Some(1),
                "metadata-arrival populates Targets from PackageRecord.targets"
            );
            assert!(app.tabbable_panes().contains(&PaneId::Targets));
        }

        #[test]
        fn first_non_empty_tree_build_focuses_project_list() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            apply_items(&mut app, &[project]);

            assert_eq!(app.focused_pane_id(), PaneId::ProjectList);
            assert_eq!(app.project_list.cursor(), 0);
        }

        #[test]
        fn initial_disk_roots_groups_nested_projects_under_one_root() {
            let projects: Vec<RootItem> = [
                make_project(Some("bevy"), "~/rust/bevy"),
                make_project(Some("ecs"), "~/rust/bevy/crates/bevy_ecs"),
                make_project(Some("render"), "~/rust/bevy/crates/bevy_render"),
                make_project(Some("hana"), "~/rust/hana"),
                make_project(Some("hana_core"), "~/rust/hana/crates/hana"),
            ]
            .to_vec();

            assert_eq!(
                crate::tui::app::startup::initial_disk_roots(&super::as_entries(projects)).len(),
                2
            );
        }

        #[test]
        fn initial_metadata_roots_collects_every_rust_leaf() {
            // Contrast with `initial_disk_roots`: metadata needs one dispatch per
            // leaf (each Cargo.toml has its own resolved target_directory), not a
            // deduped-by-prefix set.
            let projects: Vec<RootItem> = [
                make_project(Some("bevy"), "~/rust/bevy"),
                make_project(Some("ecs"), "~/rust/bevy/crates/bevy_ecs"),
                make_project(Some("hana"), "~/rust/hana"),
            ]
            .to_vec();

            let roots = startup::initial_metadata_roots(&super::as_entries(projects));
            assert_eq!(roots.len(), 3, "each Rust leaf gets its own metadata root");
        }

        #[test]
        fn initial_metadata_roots_skips_non_rust_leaves() {
            let non_rust = RootItem::NonRust(NonRustProject::new(
                super::test_path("~/notes"),
                ProjectName::Named("notes".into()),
            ));
            let pkg = make_project(Some("pkg"), "~/pkg");
            let roots = startup::initial_metadata_roots(&super::as_entries(vec![non_rust, pkg]));
            assert_eq!(roots.len(), 1, "non-rust leaves are not metadata roots");
        }

        #[test]
        fn overlays_restore_prior_focus() {
            let app_project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[app_project]);
            app.set_focus_to_pane(PaneId::Git);

            app.dispatch_framework_global_action(GlobalAction::OpenSettings);
            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(
                app.framework.overlay(),
                Some(tui_pane::FrameworkOverlayId::Settings)
            );

            app.dispatch_framework_global_action(GlobalAction::Dismiss);
            assert_eq!(app.focused_pane_id(), PaneId::Git);
            assert_eq!(app.framework.overlay(), None);
        }

        #[test]
        fn detail_panes_do_not_remember_selection_until_focused() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(&[project]);

            assert_eq!(
                app.pane_focus_state(PaneId::ProjectList),
                PaneFocusState::Active
            );
            assert_eq!(
                app.pane_focus_state(PaneId::Package),
                PaneFocusState::Inactive
            );
            assert_eq!(app.pane_focus_state(PaneId::Git), PaneFocusState::Inactive);
            assert_eq!(
                app.pane_focus_state(PaneId::Targets),
                PaneFocusState::Inactive
            );
            assert_eq!(
                app.pane_focus_state(PaneId::CiRuns),
                PaneFocusState::Inactive
            );

            app.set_focus_to_pane(PaneId::Package);
            app.set_focus_to_pane(PaneId::ProjectList);
            assert_eq!(
                app.pane_focus_state(PaneId::Package),
                PaneFocusState::Remembered
            );
        }

        #[test]
        fn project_change_resets_project_dependent_panes() {
            let project_a = make_project(Some("a"), "~/a");
            let project_b = make_project(Some("b"), "~/b");
            let mut app = make_app(&[project_a, project_b]);

            app.set_focus_to_pane(PaneId::Package);
            app.set_focus_to_pane(PaneId::Git);
            app.set_focus_to_pane(PaneId::Targets);
            app.set_focus_to_pane(PaneId::CiRuns);
            app.panes.package.viewport.set_pos(3);
            app.panes.git.viewport.set_pos(4);
            app.panes.targets.viewport.set_pos(5);
            app.ci.viewport.set_pos(6);
            app.project_list.set_cursor(1);
            app.sync_selected_project();

            assert_eq!(app.panes.package.viewport.pos(), 0);
            assert_eq!(app.panes.git.viewport.pos(), 0);
            assert_eq!(app.panes.targets.viewport.pos(), 0);
            assert_eq!(app.ci.viewport.pos(), 0);
            assert_eq!(
                app.pane_focus_state(PaneId::Package),
                PaneFocusState::Inactive
            );
            assert_eq!(app.pane_focus_state(PaneId::Git), PaneFocusState::Inactive);
            assert_eq!(
                app.pane_focus_state(PaneId::Targets),
                PaneFocusState::Inactive
            );
            assert_eq!(
                app.pane_focus_state(PaneId::CiRuns),
                PaneFocusState::Inactive
            );
            assert_eq!(
                app.project_list
                    .paths
                    .selected_project
                    .as_ref()
                    .map(crate::project::AbsolutePath::as_path),
                app.project_list.selected_project_path()
            );
        }

        #[test]
        fn apply_config_resets_column_layout_flag() {
            let mut app = make_app(&[make_project(Some("demo"), "~/demo")]);
            let mut cargo_port_config = CargoPortConfig::default();

            assert_eq!(
                app.project_list.cached_fit_widths.lint_column_status(),
                columns::LintColumnStatus::Hidden
            );

            cargo_port_config.lint.enabled = LintIndicator::Enabled;
            app.apply_config(&cargo_port_config);
            assert_eq!(
                app.project_list.cached_fit_widths.lint_column_status(),
                columns::LintColumnStatus::Enabled
            );

            cargo_port_config.lint.enabled = LintIndicator::Disabled;
            app.apply_config(&cargo_port_config);
            assert_eq!(
                app.project_list.cached_fit_widths.lint_column_status(),
                columns::LintColumnStatus::Hidden
            );
        }

        #[test]
        fn zero_byte_update_marks_deleted_child_member() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let workspace_dir = tmp.path().join("hana");
            let member_dir = workspace_dir.join("crates").join("clay-layout");
            std::fs::create_dir_all(&member_dir).expect("create test directory");

            let ws_path = workspace_dir.to_string_lossy().to_string();
            let member_path = member_dir.to_string_lossy().to_string();
            let workspace = make_workspace_project(Some("hana"), &ws_path);
            let member = make_project(Some("clay-layout"), &member_path);

            let root = make_workspace_with_members(
                Some("hana"),
                &ws_path,
                vec![inline_group(vec![make_member(
                    Some("clay-layout"),
                    &member_path,
                )])],
            );

            let mut app = make_app(&[workspace, member]);
            apply_items(&mut app, &[root]);

            std::fs::remove_dir_all(&member_dir).expect("remove test directory");
            app.handle_disk_usage(Path::new(&member_path), 0);
        }

        #[test]
        fn top_level_deleted_project_enters_deleted_state_and_renders_as_deleted() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let project_path = project_dir.to_string_lossy().to_string();
            let project = make_project(Some("demo"), &project_path);
            let mut app = make_app(&[project]);

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows().len(),
                1,
                "top-level project should render"
            );

            std::fs::remove_dir_all(&project_dir).expect("remove test directory");
            app.handle_disk_usage(Path::new(&project_path), 0);

            let abs_path = AbsolutePath::from(project_path.clone());
            assert!(
                app.project_list.is_deleted(&abs_path),
                "top-level project should be deleted"
            );
            assert_eq!(
                (app.project_list
                    .at_path(&abs_path)
                    .expect_found("top-level project should still exist in hierarchy"))
                .visibility,
                Deleted
            );

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows().len(),
                1,
                "deleted top-level project should still render before dismiss"
            );

            app.project_list.set_cursor(0);
            assert!(
                matches!(app.focused_dismiss_target(), FocusedDismissal::Target(_)),
                "deleted top-level project should expose dismiss affordance"
            );

            let item = &app.project_list[0].root_item;
            let row = columns::build_row_cells(ProjectRow {
                prefix:            PREFIX_ROOT_LEAF,
                name:              &item.root_directory_name().into_string(),
                name_presentation: ProjectNamePresentation::Plain,
                git_status:        app.project_list.git_status_for(item.path()).into(),
                lint:              app.lint_cell(&crate::tui::state::Lint::status_for_root(item)),
                disk:              "0.0",
                disk_style:        Style::default(),
                disk_annotation:   ProjectDiskAnnotation::Styled {
                    text:  " [x]",
                    style: Style::default().fg(Color::DarkGray),
                },
                lang_icon:         item.lang_icon(),
                git_origin_sync:   &app.project_list.git_sync(item.path()),
                git_main:          &app.project_list.git_main(item.path()),
                ci:                app
                    .project_list
                    .ci_status_for_root_item_using_lookup(item, &app.ci.status_lookup())
                    .into(),
                lifecycle:         RowLifecycle::Deleted,
                worktree_health:   Normal,
            });
            let widths = crate::tui::columns::ProjectListWidths::new(LintColumnStatus::Enabled);
            let line = columns::row_to_line(&row, &widths);

            let suffix = line
                .spans
                .iter()
                .find(|span| span.content.as_ref() == " [x]")
                .expect("deleted row should render dismiss suffix");
            assert_eq!(suffix.style.fg, Some(Color::DarkGray));
            assert!(
                !suffix.style.add_modifier.contains(Modifier::CROSSED_OUT),
                "dismiss suffix should not be crossed out"
            );

            let crossed_out_non_suffix = line
                .spans
                .iter()
                .filter(|span| {
                    span.content.as_ref() != " [x]"
                        && !span.content.trim().is_empty()
                        && span.content.trim() != "🦀"
                })
                .all(|span| span.style.add_modifier.contains(Modifier::CROSSED_OUT));
            assert!(
                crossed_out_non_suffix,
                "deleted row text should be crossed out"
            );
        }

        #[test]
        fn top_level_deleted_project_can_be_dismissed_and_stops_rendering() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).expect("create test directory");

            let project_path = project_dir.to_string_lossy().to_string();
            let project = make_project(Some("demo"), &project_path);
            let mut app = make_app(&[project]);

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows().len(),
                1,
                "top-level project should render"
            );

            std::fs::remove_dir_all(&project_dir).expect("remove test directory");
            app.handle_disk_usage(Path::new(&project_path), 0);

            let abs_path = AbsolutePath::from(project_path.clone());
            assert!(
                app.project_list.is_deleted(&abs_path),
                "top-level project should be deleted"
            );
            assert_eq!(
                (app.project_list
                    .at_path(&abs_path)
                    .expect_found("top-level project should still exist in hierarchy"))
                .visibility,
                Deleted
            );

            app.project_list
                .lint_at_path_mut(&abs_path)
                .expect("top-level project should have lint state")
                .set_runs(vec![LintRun {
                    run_id:        "dismissed-run".to_string(),
                    started_at:    "2026-03-30T14:22:18-05:00".to_string(),
                    finished_at:   LintRunFinishTime::Recorded(
                        "2026-03-30T14:23:18-05:00".to_string(),
                    ),
                    duration_ms:   LintRunDuration::MeasuredMilliseconds(60_000),
                    status:        LintRunStatus::Passed,
                    commands:      Vec::new(),
                    archive_bytes: 0,
                }]);
            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   abs_path.clone(),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:24:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            assert!(
                app.lint.running_toast_contains_path(abs_path.as_path()),
                "deleted project should have a running lint toast before dismiss"
            );

            app.project_list.set_cursor(0);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted top-level project should be dismissable");
            };
            app.dismiss(target);

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows().len(),
                0,
                "dismissed top-level deleted project should no longer render"
            );
            assert_eq!(
                (app.project_list
                    .at_path(&abs_path)
                    .expect_found("top-level project should remain in hierarchy after dismiss"))
                .visibility,
                Dismissed
            );
            let lint_runs = app
                .project_list
                .lint_at_path(&abs_path)
                .expect("dismissed project lint state remains addressable");
            assert!(
                lint_runs.runs().is_empty(),
                "dismiss should clear in-memory lint runs for the deleted project"
            );
            assert!(
                !app.lint.running_toast_contains_path(abs_path.as_path()),
                "dismiss should clear running lint toast state for the deleted project"
            );
        }
    }
    mod rows {
        use tui_pane::ACTIVITY_SPINNER;

        use super::FocusedDismissal;
        use super::*;
        use crate::config::LintIndicator;
        use crate::constants::CI_PASSED;
        use crate::lint::LintRunPhase;
        use crate::project::PinnedCommit;
        use crate::project::Submodule;
        use crate::project::SubmoduleRepoEnrichment;
        use crate::project::SubmoduleTrackingBranch;
        use crate::project::SubmoduleUrl;
        use crate::tui::columns;
        use crate::tui::columns::LintColumnStatus;
        use crate::tui::panes;
        use crate::tui::project_list::ExpandTarget;

        #[test]
        fn submodule_rows_render_disk_usage() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let root_dir = tmp.path().join("blender");
            let sub_dir = root_dir.join("lib").join("linux_x64");
            std::fs::create_dir_all(&sub_dir).expect("create test directory");

            let root_path = root_dir.to_string_lossy().to_string();
            let sub_path = sub_dir.to_string_lossy().to_string();
            let root = make_project(Some("blender"), &root_path);
            let mut app = make_app(&[root]);

            app.handle_bg_msg(BackgroundMsg::Submodules {
                path:       AbsolutePath::from(root_path.clone()),
                submodules: vec![Submodule {
                    name:          "lib/linux_x64".to_string(),
                    path:          AbsolutePath::from(sub_path.clone()),
                    relative_path: "lib/linux_x64".to_string(),
                    url:           SubmoduleUrl::Unspecified,
                    branch:        SubmoduleTrackingBranch::Unspecified,
                    commit:        PinnedCommit::Absent,
                    project_info:  crate::project::ProjectInfo::default(),
                    git_repo:      SubmoduleRepoEnrichment::NotAttached,
                }],
            });

            app.handle_disk_usage(Path::new(&root_path), 2_000_000);
            app.handle_disk_usage(Path::new(&sub_path), 1_234_567);
            app.ensure_visible_rows_cached();

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root with submodule should expand");
            app.ensure_visible_rows_cached();

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|line| {
                    line.contains("lib/linux_x64 (s)")
                        && (line.contains("1.2 MiB") || line.contains("1.2 Mi"))
                }),
                "submodule row should render its disk usage: {rendered:?}"
            );
        }

        #[test]
        fn visible_rows_workspace_with_worktrees() {
            let member_a = make_member(Some("a"), "~/ws/a");
            let member_b = make_member(Some("b"), "~/ws/b");

            let primary = make_workspace_raw(
                None,
                "~/ws",
                vec![inline_group(vec![member_a.clone(), member_b.clone()])],
                None,
            );
            let linked = make_workspace_raw(
                None,
                "~/ws_feat",
                vec![named_group("crates", vec![member_a, member_b])],
                Some("ws_feat"),
            );
            let root = make_workspace_worktrees_item(primary, vec![linked]);

            let expanded: HashSet<ExpandKey> = [
                ExpandKey::Node(0),
                ExpandKey::Worktree(0, 0),
                ExpandKey::Worktree(0, 1),
                ExpandKey::WorktreeGroup(0, 1, 0),
            ]
            .into();

            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(rows.len(), 8, "expected 8 rows, got: {rows:?}");
            assert!(matches!(rows[0], VisibleRow::Root { node_index: 0 }));
            assert!(matches!(
                rows[1],
                VisibleRow::WorktreeEntry {
                    node_index:     0,
                    worktree_index: 0,
                }
            ));
            assert!(matches!(
                rows[2],
                VisibleRow::WorktreeMember {
                    node_index:     0,
                    worktree_index: 0,
                    group_index:    0,
                    member_index:   0,
                }
            ));
            assert!(matches!(
                rows[4],
                VisibleRow::WorktreeEntry {
                    node_index:     0,
                    worktree_index: 1,
                }
            ));
            assert!(matches!(
                rows[5],
                VisibleRow::WorktreeGroupHeader {
                    node_index:     0,
                    worktree_index: 1,
                    group_index:    0,
                }
            ));
            assert!(matches!(
                rows[7],
                VisibleRow::WorktreeMember {
                    node_index:     0,
                    worktree_index: 1,
                    group_index:    0,
                    member_index:   1,
                }
            ));
        }

        #[test]
        fn running_lint_renders_on_worktree_group_and_entry_rows() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );
            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   test_path("~/ws_feat"),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T16:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });

            let rendered = rendered_root_name_cells(&mut app);
            let frame = ACTIVITY_SPINNER.frame_at(app.animation_started.elapsed());
            let root_row = rendered
                .iter()
                .find(|line| line.contains("ws"))
                .unwrap_or_else(|| panic!("worktree group row should render: {rendered:?}"));
            assert!(
                root_row.contains(frame),
                "worktree group row should render the running lint spinner: {rendered:?}"
            );
            let linked_row = rendered
                .iter()
                .find(|line| line.contains("ws_feat"))
                .unwrap_or_else(|| panic!("linked worktree row should render: {rendered:?}"));
            assert!(
                linked_row.contains(frame),
                "linked worktree row should render the running lint spinner: {rendered:?}"
            );
            assert!(
                app.lint
                    .running_toast_contains_path(test_path("~/ws_feat").as_path())
            );
        }

        #[test]
        fn single_live_worktree_workspace_renders_named_group_header() {
            let primary = make_workspace_raw(
                Some("hana"),
                "~/hana",
                vec![named_group(
                    "demos",
                    vec![
                        make_member(Some("wasm_node_demo"), "~/hana/demos/wasm_node_demo"),
                        make_member(
                            Some("wasm_node_simple"),
                            "~/hana/demos/wasm_node_demo/wasm_nodes/wasm_node_simple",
                        ),
                    ],
                )],
                None,
            );
            let root = make_workspace_worktrees_item(primary, Vec::new());
            let mut app = make_app(&[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            let rendered = rendered_root_name_cells(&mut app);

            assert!(
                rendered.iter().any(|line| line.contains("demos (2)")),
                "single-live worktree workspace should render the named group label: {rendered:?}"
            );
            assert!(
                !rendered.iter().any(|line| line.contains("(0)")),
                "single-live worktree workspace should not render the fallback group label: {rendered:?}"
            );
        }

        /// Fixture for `expand_linked_workspace_worktree_renders_its_members`.
        /// Builds the primary + linked worktree pair separately so the test
        /// body itself stays focused on row-layout assertions.
        fn linked_workspace_worktrees_fixture() -> RootItem {
            let member_a = make_member(Some("a"), "~/ws/a");
            let member_b = make_member(Some("b"), "~/ws/b");

            let primary = make_workspace_raw(
                None,
                "~/ws",
                vec![inline_group(vec![member_a.clone(), member_b.clone()])],
                None,
            );
            let linked = make_workspace_raw(
                None,
                "~/ws_feat",
                vec![named_group("crates", vec![member_a, member_b])],
                Some("ws_feat"),
            );
            make_workspace_worktrees_item(primary, vec![linked])
        }

        #[test]
        fn expand_state_round_trips_through_stable_targets() {
            let mut list = as_entries(vec![linked_workspace_worktrees_fixture()]);
            // The worktree group node, its primary entry (same path as the node), the
            // linked entry, and the linked entry's named group.
            let original: HashSet<ExpandKey> = [
                ExpandKey::Node(0),
                ExpandKey::Worktree(0, 0),
                ExpandKey::Worktree(0, 1),
                ExpandKey::WorktreeGroup(0, 1, 0),
            ]
            .into();
            list.expanded = tui_pane::ExpansionModel::from_open_keys(original.clone());

            // The primary `Node` and `Worktree(0, 0)` share `~/ws`; the variant tag
            // keeps them distinct rather than collapsing to a single target.
            let targets = list.export_expanded();
            assert_eq!(targets.len(), 4, "got: {targets:?}");

            // A restart drops the positional keys; re-applying the stable targets to a
            // freshly built (identical) tree restores exactly the same keys.
            let mut rebuilt = as_entries(vec![linked_workspace_worktrees_fixture()]);
            rebuilt.apply_expanded(&targets);
            assert_eq!(
                rebuilt
                    .expanded
                    .open_keys()
                    .cloned()
                    .collect::<HashSet<_>>(),
                original
            );
        }

        #[test]
        fn expand_state_apply_skips_targets_no_longer_in_the_tree() {
            // A target whose path is gone (project removed since the last run) is
            // silently dropped, and the surviving target still applies.
            let mut list = as_entries(vec![linked_workspace_worktrees_fixture()]);
            list.expanded = tui_pane::ExpansionModel::from_open_keys([ExpandKey::Node(0)]);
            let mut targets = list.export_expanded();
            targets.push(ExpandTarget::Root(AbsolutePath::from("/nonexistent/gone")));

            let mut rebuilt = as_entries(vec![linked_workspace_worktrees_fixture()]);
            rebuilt.apply_expanded(&targets);
            assert_eq!(
                rebuilt
                    .expanded
                    .open_keys()
                    .cloned()
                    .collect::<HashSet<_>>(),
                [ExpandKey::Node(0)].into()
            );
        }

        #[test]
        fn expand_linked_workspace_worktree_renders_its_members() {
            let mut app = make_app(&[linked_workspace_worktrees_fixture()]);

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[VisibleRow::Root { node_index: 0 }],
                "workspace worktree group should start collapsed"
            );

            assert!(app.expand(), "root workspace worktree group should expand");
            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                ],
                "expanding the root should show primary and linked worktree rows"
            );

            app.project_list.set_cursor(2);
            assert!(app.expand(), "linked workspace worktree row should expand");
            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                    VisibleRow::WorktreeGroupHeader {
                        node_index:     0,
                        worktree_index: 1,
                        group_index:    0,
                    },
                ],
                "expanding the linked workspace worktree should show its member group"
            );

            app.project_list.set_cursor(3);
            assert!(app.expand(), "linked workspace member group should expand");
            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                    VisibleRow::WorktreeGroupHeader {
                        node_index:     0,
                        worktree_index: 1,
                        group_index:    0,
                    },
                    VisibleRow::WorktreeMember {
                        node_index:     0,
                        worktree_index: 1,
                        group_index:    0,
                        member_index:   0,
                    },
                    VisibleRow::WorktreeMember {
                        node_index:     0,
                        worktree_index: 1,
                        group_index:    0,
                        member_index:   1,
                    },
                ],
                "expanding the linked workspace group should render its members"
            );
        }

        #[test]
        fn visible_rows_non_workspace_worktrees() {
            let build_root = || {
                make_package_worktrees_item(
                    make_package_raw(Some("app"), "~/app", None),
                    vec![make_package_raw(
                        Some("app"),
                        "~/app_feat",
                        Some("app_feat"),
                    )],
                )
            };

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(vec![build_root()]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(rows.len(), 3, "got: {rows:?}");
            assert!(matches!(rows[0], VisibleRow::Root { .. }));
            assert!(matches!(rows[1], VisibleRow::WorktreeEntry { .. }));
            assert!(matches!(rows[2], VisibleRow::WorktreeEntry { .. }));

            let expanded2: HashSet<ExpandKey> =
                [ExpandKey::Node(0), ExpandKey::Worktree(0, 0)].into();
            let rows2 = super::as_entries(vec![build_root()]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded2.iter().cloned()),
                true,
            );
            assert_eq!(rows2.len(), 3, "no extra rows for non-workspace worktree");
        }

        #[test]
        fn package_worktree_entries_sort_alphabetically() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("zeta"), "~/zeta", None),
                vec![
                    make_package_raw(Some("alpha"), "~/alpha", Some("alpha")),
                    make_package_raw(Some("middle"), "~/middle", Some("middle")),
                ],
            );

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(
                rows,
                vec![
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 2,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                ]
            );
        }

        #[test]
        fn workspace_worktree_entries_sort_alphabetically() {
            let root = make_workspace_worktrees_item(
                make_workspace_raw(Some("zeta"), "~/zeta", Vec::new(), None),
                vec![
                    make_workspace_raw(Some("alpha"), "~/alpha", Vec::new(), Some("alpha")),
                    make_workspace_raw(Some("middle"), "~/middle", Vec::new(), Some("middle")),
                ],
            );

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(
                rows,
                vec![
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 2,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                ]
            );
        }

        #[test]
        fn primary_worktree_entry_renders_marker_with_three_visible_checkouts() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("zeta"), "~/zeta", None),
                vec![
                    make_package_raw(Some("alpha"), "~/alpha", Some("alpha")),
                    make_package_raw(Some("middle"), "~/middle", Some("middle")),
                ],
            );
            let mut app = make_app(&[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            let rendered = rendered_root_name_cells(&mut app);

            assert!(
                rendered.iter().any(|line| line.contains("zeta (p)")),
                "primary worktree entry should render the marker: {rendered:?}"
            );
            assert!(
                rendered
                    .iter()
                    .all(|line| { !line.contains("alpha (p)") && !line.contains("middle (p)") }),
                "linked worktree entries should not render the marker: {rendered:?}"
            );
        }

        #[test]
        fn primary_worktree_entry_omits_marker_with_two_visible_checkouts() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), "~/app", None),
                vec![make_package_raw(
                    Some("app_feat"),
                    "~/app_feat",
                    Some("app_feat"),
                )],
            );
            let mut app = make_app(&[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            let rendered = rendered_root_name_cells(&mut app);

            assert!(
                rendered.iter().all(|line| !line.contains("(p)")),
                "two-checkout groups should not render the marker: {rendered:?}"
            );
        }

        #[test]
        fn primary_worktree_entry_omits_marker_when_deleted_rows_leave_one_visible_checkout() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), "~/app", None),
                vec![make_package_raw(
                    Some("old_app"),
                    "~/old_app",
                    Some("old_app"),
                )],
            );
            let mut app = make_app(&[root]);
            (app.project_list
                .at_path_mut(test_path("~/old_app").as_path())
                .expect_found("linked worktree should exist"))
            .visibility = Deleted;
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            let rendered = rendered_root_name_cells(&mut app);

            assert!(
                rendered.iter().any(|line| line.contains("old_app")),
                "deleted linked worktree should still render until dismissed: {rendered:?}"
            );
            assert!(
                rendered.iter().all(|line| !line.contains("(p)")),
                "single visible checkout plus a deleted row should not render the marker: {rendered:?}"
            );
        }

        #[test]
        fn worktree_section_collapses_when_one_dismissed() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), "~/app", None),
                vec![make_package_raw(
                    Some("app"),
                    "~/app_feat",
                    Some("app_feat"),
                )],
            );

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();

            let items = vec![root.clone()];
            let rows = super::as_entries(items).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );
            assert_eq!(rows.len(), 3, "root + 2 worktree entries");

            let mut items = vec![root];
            let linked_path = match &items[0] {
                RootItem::Worktrees(group) => group.linked[0].path().to_path_buf(),
                _ => unreachable!("expected package worktrees"),
            };
            items[0]
                .at_path_mut(&linked_path)
                .expect("linked worktree should exist")
                .visibility = Dismissed;
            let rows = super::as_entries(items).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );
            assert_eq!(
                rows.len(),
                1,
                "only the root should remain when one worktree is left"
            );
            assert_eq!(rows, vec![VisibleRow::Root { node_index: 0 }]);
        }

        #[test]
        fn dismissing_deleted_linked_worktree_promotes_primary_back_to_root() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("app");
            let linked_dir = tmp.path().join("app_feat");
            std::fs::create_dir_all(&primary_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), &primary_path, None),
                vec![make_package_raw(
                    Some("app"),
                    &linked_path,
                    Some("app_feat"),
                )],
            );
            let mut app = make_app(&[root]);

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root worktree group should expand");
            app.ensure_visible_rows_cached();
            assert_eq!(app.visible_rows().len(), 3, "root + 2 worktree entries");

            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            app.handle_disk_usage(Path::new(&linked_path), 0);

            let linked_abs = AbsolutePath::from(linked_path.clone());
            assert!(
                app.project_list.is_deleted(&linked_abs),
                "linked worktree should be deleted"
            );

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows().len(),
                3,
                "deleted worktree should still render until dismissed"
            );

            app.project_list.set_cursor(2);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted linked worktree should be dismissable");
            };
            app.dismiss(target);

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[VisibleRow::Root { node_index: 0 }],
                "dismissing the deleted worktree should collapse the group to the root row"
            );
            assert_eq!(
                match &app.project_list[0].root_item {
                    RootItem::Worktrees(wtg) if matches!(&wtg.primary, RustProject::Package(_)) => {
                        assert_eq!(wtg.live_entry_count(), 1);
                        usize::from(wtg.renders_as_group())
                    },
                    RootItem::Rust(_) | RootItem::NonRust(_) | RootItem::Worktrees(_) => 0,
                },
                0,
                "the remaining primary should no longer render as a worktree group"
            );
            assert_eq!(
                app.project_list.selected_project_path(),
                Some(Path::new(&primary_path)),
                "selection should move back to the surviving top-level project"
            );
            assert_eq!(
                (app.project_list
                    .at_path(&linked_abs)
                    .expect_found("linked worktree should remain in the hierarchy"))
                .visibility,
                Dismissed
            );
        }

        #[test]
        fn dismissing_deleted_linked_workspace_worktree_promotes_primary_back_to_root() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("ws");
            let linked_dir = tmp.path().join("ws_feat");
            std::fs::create_dir_all(&primary_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let root = make_workspace_worktrees_item(
                make_workspace_raw(Some("ws"), &primary_path, Vec::new(), None),
                vec![make_workspace_raw(
                    Some("ws"),
                    &linked_path,
                    Vec::new(),
                    Some("ws_feat"),
                )],
            );
            let mut app = make_app(&[root]);

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root worktree group should expand");
            app.ensure_visible_rows_cached();
            assert_eq!(app.visible_rows().len(), 3, "root + 2 worktree entries");

            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  AbsolutePath::from(linked_path.clone()),
                    bytes: 0,
                },
            );

            let linked_abs = AbsolutePath::from(linked_path);
            assert!(
                app.project_list.is_deleted(&linked_abs),
                "linked workspace should be deleted"
            );
            assert_eq!(
                app.visible_rows().len(),
                3,
                "deleted linked workspace should still render until dismissed"
            );

            app.project_list.set_cursor(2);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted linked workspace should be dismissable");
            };
            app.dismiss(target);
            app.ensure_visible_rows_cached();

            assert_eq!(
                app.visible_rows(),
                &[VisibleRow::Root { node_index: 0 }],
                "dismissing the deleted workspace worktree should collapse to the root row"
            );
            assert_eq!(
                match &app.project_list[0].root_item {
                    RootItem::Worktrees(wtg)
                        if matches!(&wtg.primary, RustProject::Workspace(_)) =>
                    {
                        assert_eq!(wtg.live_entry_count(), 1);
                        usize::from(wtg.renders_as_group())
                    },
                    RootItem::Rust(_) | RootItem::NonRust(_) | RootItem::Worktrees(_) => 0,
                },
                0,
                "the remaining primary should no longer render as a worktree group"
            );
        }

        #[test]
        fn dismissing_deleted_linked_workspace_worktree_keeps_primary_member_rows_rendered() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_style_fix");
            std::fs::create_dir_all(&primary_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let primary = make_workspace_raw(
                Some("bevy_brp"),
                &primary_path,
                vec![inline_group(vec![make_member(
                    Some("bevy_brp"),
                    &format!("{primary_path}/crates/bevy_brp"),
                )])],
                None,
            );
            let linked = make_workspace_raw(
                Some("bevy_brp"),
                &linked_path,
                Vec::new(),
                Some("bevy_brp_style_fix"),
            );
            let root = make_workspace_worktrees_item(primary, vec![linked]);
            let mut app = make_app(&[root]);

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root worktree group should expand");
            app.ensure_visible_rows_cached();

            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  AbsolutePath::from(linked_path),
                    bytes: 0,
                },
            );

            app.project_list.set_cursor(2);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted linked workspace should be dismissable");
            };
            app.dismiss(target);

            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::Member {
                        node_index:   0,
                        group_index:  0,
                        member_index: 0,
                    },
                ],
                "expanded root should keep rendering the surviving primary workspace members"
            );

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|line| line.contains("bevy_brp")),
                "member row should render its name instead of blank output: {rendered:?}"
            );
        }

        #[test]
        fn dismissing_deleted_linked_workspace_worktree_preserves_primary_member_disk_sizes() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_style_fix");
            let member_dir = primary_dir.join("crates").join("bevy_brp");
            std::fs::create_dir_all(&member_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let member_path = member_dir.to_string_lossy().to_string();
            let primary = make_workspace_raw(
                Some("bevy_brp"),
                &primary_path,
                vec![inline_group(vec![make_member(
                    Some("bevy_brp"),
                    &member_path,
                )])],
                None,
            );
            let linked = make_workspace_raw(
                Some("bevy_brp"),
                &linked_path,
                Vec::new(),
                Some("bevy_brp_style_fix"),
            );
            let root = make_workspace_worktrees_item(primary, vec![linked]);
            let mut app = make_app(&[root]);

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root worktree group should expand");
            app.handle_disk_usage(Path::new(&primary_path), 2_000_000);
            app.handle_disk_usage(Path::new(&member_path), 1_234_567);
            assert_eq!(
                match app.project_list.at_path(Path::new(&member_path)) {
                    Found(info) => info.disk.total(),
                    UnknownPath | StaleRoute => None,
                },
                Some(1_234_567)
            );
            app.ensure_visible_rows_cached();

            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  AbsolutePath::from(linked_path),
                    bytes: 0,
                },
            );

            app.project_list.set_cursor(2);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted linked workspace should be dismissable");
            };
            app.dismiss(target);
            app.ensure_visible_rows_cached();

            assert_eq!(
                match app.project_list.at_path(Path::new(&member_path)) {
                    Found(info) => info.disk.total(),
                    UnknownPath | StaleRoute => None,
                },
                Some(1_234_567),
                "member disk usage should remain stored after dismiss"
            );

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered
                    .iter()
                    .any(|line| line.contains("1.2 MiB") || line.contains("1.2 Mi")),
                "surviving member row should keep its disk usage after dismiss: {rendered:?}"
            );
        }

        #[test]
        fn deleted_linked_workspace_children_render_crossed_out_before_dismiss() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_test");
            std::fs::create_dir_all(&primary_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let primary = make_workspace_raw(
                Some("bevy_brp"),
                &primary_path,
                vec![inline_group(vec![make_member(
                    Some("bevy_brp_extras"),
                    &format!("{primary_path}/bevy_brp_extras"),
                )])],
                None,
            );
            let linked = make_workspace_raw(
                Some("bevy_brp"),
                &linked_path,
                vec![inline_group(vec![make_member(
                    Some("bevy_brp_extras"),
                    &format!("{linked_path}/bevy_brp_extras"),
                )])],
                Some("bevy_brp_test"),
            );
            let root = make_workspace_worktrees_item(primary, vec![linked]);
            let mut app = make_app(&[root]);

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root worktree group should expand");
            app.ensure_visible_rows_cached();
            app.project_list.set_cursor(2);
            assert!(app.expand(), "linked worktree row should expand");
            app.ensure_visible_rows_cached();

            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  AbsolutePath::from(linked_path.clone()),
                    bytes: 0,
                },
            );

            assert!(
                app.project_list.is_deleted(Path::new(&linked_path)),
                "linked workspace should be marked deleted"
            );
            assert!(
                matches!(app.visible_rows()[3], VisibleRow::WorktreeMember { .. }),
                "expanded linked workspace member row should still be visible before dismiss"
            );

            let (buffer, widths) = render_tree_buffer(&mut app);
            assert!(
                row_has_crossed_out_content(&buffer, &widths, 2),
                "deleted linked workspace row should be crossed out"
            );
            assert!(
                row_has_crossed_out_content(&buffer, &widths, 3),
                "deleted linked workspace member row should inherit crossed-out styling"
            );
        }

        #[test]
        fn dismissing_deleted_linked_workspace_member_dismisses_whole_worktree() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_test");
            std::fs::create_dir_all(&primary_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let primary = make_workspace_raw(
                Some("bevy_brp"),
                &primary_path,
                vec![inline_group(vec![make_member(
                    Some("bevy_brp_extras"),
                    &format!("{primary_path}/bevy_brp_extras"),
                )])],
                None,
            );
            let linked = make_workspace_raw(
                Some("bevy_brp"),
                &linked_path,
                vec![inline_group(vec![make_member(
                    Some("bevy_brp_extras"),
                    &format!("{linked_path}/bevy_brp_extras"),
                )])],
                Some("bevy_brp_test"),
            );
            let root = make_workspace_worktrees_item(primary, vec![linked]);
            let mut app = make_app(&[root]);

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root worktree group should expand");
            app.ensure_visible_rows_cached();
            app.project_list.set_cursor(2);
            assert!(app.expand(), "linked worktree row should expand");
            app.ensure_visible_rows_cached();

            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  AbsolutePath::from(linked_path.clone()),
                    bytes: 0,
                },
            );

            app.project_list.set_cursor(3);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted linked workspace member should dismiss its worktree");
            };
            match &target {
                DismissTarget::DeletedProject(path) => assert_eq!(path, Path::new(&linked_path)),
                DismissTarget::Toast(_) => panic!("expected deleted project target"),
            }
            app.dismiss(target);
            app.ensure_visible_rows_cached();

            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::Member {
                        node_index:   0,
                        group_index:  0,
                        member_index: 0,
                    },
                ],
                "dismissing a deleted linked workspace member should dismiss the whole linked worktree"
            );
        }

        #[test]
        fn mixed_visible_and_deleted_worktree_group_stays_visible() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), "~/app", None),
                vec![make_package_raw(
                    Some("app"),
                    "~/app_feat",
                    Some("app_feat"),
                )],
            );
            let mut items = vec![root];
            items[0]
                .at_path_mut(test_path("~/app_feat").as_path())
                .expect("linked worktree should exist")
                .visibility = Deleted;

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(items.clone()).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(items[0].visibility(), crate::project::Visibility::Visible);
            assert_eq!(rows.len(), 3, "deleted linked worktree should still render");
        }

        #[test]
        fn all_deleted_worktree_group_derives_deleted_visibility() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), "~/app", None),
                vec![make_package_raw(
                    Some("app"),
                    "~/app_feat",
                    Some("app_feat"),
                )],
            );
            let mut items = vec![root];
            items[0]
                .at_path_mut(test_path("~/app").as_path())
                .expect("primary worktree should exist")
                .visibility = Deleted;
            items[0]
                .at_path_mut(test_path("~/app_feat").as_path())
                .expect("linked worktree should exist")
                .visibility = Deleted;

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(items.clone()).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(items[0].visibility(), Deleted);
            assert_eq!(
                rows.len(),
                3,
                "deleted worktrees should still render until dismissed"
            );
        }

        #[test]
        fn all_dismissed_worktree_group_is_hidden() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("app"), "~/app", None),
                vec![make_package_raw(
                    Some("app"),
                    "~/app_feat",
                    Some("app_feat"),
                )],
            );
            let mut items = vec![root];
            items[0]
                .at_path_mut(test_path("~/app").as_path())
                .expect("primary worktree should exist")
                .visibility = Dismissed;
            items[0]
                .at_path_mut(test_path("~/app_feat").as_path())
                .expect("linked worktree should exist")
                .visibility = Dismissed;

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(items.clone()).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(items[0].visibility(), Dismissed);
            assert!(
                rows.is_empty(),
                "all-dismissed worktree groups should not render"
            );
        }

        fn assert_worktree_fit_widths_use_display_name(
            item: RootItem,
            primary_label: &str,
            linked_label: &str,
        ) {
            let root_label = resolved_root_label(&item);
            let entries = super::as_entries(vec![item]);
            let widths = panes::compute_project_list_widths(
                &entries,
                &crate::tui::app::ManifestMetadataStates::default(),
                std::slice::from_ref(&root_label),
                LintColumnStatus::Enabled,
                0,
            );
            let root_width =
                columns::display_width(PREFIX_ROOT_COLLAPSED) + columns::display_width(&root_label);
            let primary_entry_width = columns::display_width(PREFIX_WORKTREE_FLAT)
                + columns::display_width(primary_label);
            let linked_entry_width =
                columns::display_width(PREFIX_WORKTREE_FLAT) + columns::display_width(linked_label);

            assert_eq!(
                widths.get(COL_NAME),
                crate::tui::panes::name_width_with_gutter(
                    panes::PROJECT_LIST_LEFT_PADDING
                        + root_width.max(primary_entry_width).max(linked_entry_width)
                ),
                "fit widths should use rendered worktree labels, not the absolute primary worktree path"
            );
        }

        #[test]
        fn worktree_fit_widths_use_display_name_for_primary_entry() {
            assert_worktree_fit_widths_use_display_name(
                make_workspace_worktrees_item(
                    make_workspace_raw(
                        Some("obsidian_knife"),
                        "/tmp/really/long/path/to/obsidian_knife",
                        Vec::new(),
                        None,
                    ),
                    vec![make_workspace_raw(
                        Some("obsidian_knife"),
                        "/tmp/really/long/path/to/obsidian_knife_test",
                        Vec::new(),
                        Some("obsidian_knife_test"),
                    )],
                ),
                "obsidian_knife",
                "obsidian_knife_test",
            );
            assert_worktree_fit_widths_use_display_name(
                make_package_worktrees_item(
                    make_package_raw(
                        Some("cargo-port"),
                        "/tmp/really/long/path/to/cargo-port",
                        None,
                    ),
                    vec![make_package_raw(
                        Some("cargo-port"),
                        "/tmp/really/long/path/to/cargo-port_test",
                        Some("cargo-port_test"),
                    )],
                ),
                "cargo-port",
                "cargo-port_test",
            );
        }

        #[test]
        fn worktree_fit_widths_include_primary_marker_when_visible() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("zeta"), "~/zeta", None),
                vec![
                    make_package_raw(Some("alpha"), "~/alpha", Some("alpha")),
                    make_package_raw(Some("middle"), "~/middle", Some("middle")),
                ],
            );
            let root_label = resolved_root_label(&root);
            let entries = super::as_entries(vec![root]);
            let widths = panes::compute_project_list_widths(
                &entries,
                &crate::tui::app::ManifestMetadataStates::default(),
                std::slice::from_ref(&root_label),
                LintColumnStatus::Enabled,
                0,
            );
            let root_width =
                columns::display_width(PREFIX_ROOT_COLLAPSED) + columns::display_width(&root_label);
            let primary_entry_width =
                columns::display_width(PREFIX_WORKTREE_FLAT) + columns::display_width("zeta (p)");

            assert_eq!(
                widths.get(COL_NAME),
                crate::tui::panes::name_width_with_gutter(
                    panes::PROJECT_LIST_LEFT_PADDING + root_width.max(primary_entry_width),
                ),
                "fit widths should include the rendered primary marker"
            );
        }

        #[test]
        fn root_rows_disambiguate_same_directory_leaves_with_parent_suffix() {
            let mut app = make_app(&[
                make_project(Some("cargo-port"), "/tmp/rust/cargo-port"),
                make_project(Some("cargo-port"), "/tmp/archive/cargo-port"),
            ]);

            let names = rendered_root_name_cells(&mut app);

            assert!(
                names.iter().any(|name| name.contains("cargo-port [rust]")),
                "colliding dir-leaf roots should disambiguate by parent path: {names:?}"
            );
            assert!(
                names
                    .iter()
                    .any(|name| name.contains("cargo-port [archive]")),
                "colliding dir-leaf roots should disambiguate by parent path: {names:?}"
            );
            assert_ne!(
                names[0], names[1],
                "colliding roots should render distinctly"
            );
        }

        #[test]
        fn root_rows_extend_dir_suffix_until_same_leaf_dirs_become_unique() {
            let mut app = make_app(&[
                make_package_worktrees_item(
                    make_package_raw(Some("cargo-port"), "/tmp/rust/cargo-port", None),
                    vec![make_package_raw(
                        Some("cargo-port"),
                        "/tmp/rust/cargo-port_test",
                        Some("cargo-port_test"),
                    )],
                ),
                make_project(Some("cargo-port"), "/tmp/archive/cargo-port"),
            ]);

            let names = rendered_root_name_cells(&mut app);

            assert!(
                names.iter().any(|name| name.contains("cargo-port [rust]")),
                "root label should prepend parents until the suffix becomes unique: {names:?}"
            );
            assert!(
                names
                    .iter()
                    .any(|name| name.contains("cargo-port [archive]")),
                "root label should prepend parents until the suffix becomes unique: {names:?}"
            );
            assert!(
                names.iter().any(|name| name.contains(WORKTREE)),
                "worktree root should still render its badge after disambiguation: {names:?}"
            );
            assert_ne!(
                names[0], names[1],
                "same-name same-leaf roots should render distinctly"
            );
        }

        #[test]
        fn visible_rows_workspace_no_worktrees() {
            let root = make_workspace_with_members(
                None,
                "~/ws",
                vec![inline_group(vec![
                    make_member(Some("a"), "~/ws/a"),
                    make_member(Some("b"), "~/ws/b"),
                ])],
            );

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(rows.len(), 3, "got: {rows:?}");
            assert!(matches!(rows[0], VisibleRow::Root { .. }));
            assert!(matches!(
                rows[1],
                VisibleRow::Member {
                    member_index: 0,
                    ..
                }
            ));
            assert!(matches!(
                rows[2],
                VisibleRow::Member {
                    member_index: 1,
                    ..
                }
            ));
        }

        #[test]
        fn visible_rows_include_vendored_children() {
            let ws = Workspace {
                path: test_path("~/ws"),
                groups: vec![inline_group(vec![make_member(
                    Some("member"),
                    "~/ws/member",
                )])],
                rust: RustInfo {
                    vendored: vec![super::make_vendored(Some("vendored"), "~/ws/vendor/helper")],
                    ..RustInfo::default()
                },
                ..Workspace::default()
            };
            let root = RootItem::Rust(RustProject::Workspace(ws));

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(rows.len(), 3, "got: {rows:?}");
            assert!(matches!(rows[0], VisibleRow::Root { .. }));
            assert!(matches!(rows[1], VisibleRow::Member { .. }));
            assert!(matches!(
                rows[2],
                VisibleRow::Vendored {
                    node_index:     0,
                    vendored_index: 0,
                }
            ));
        }

        #[test]
        fn visible_rows_include_member_vendored_children_when_member_expanded() {
            let ws = Workspace {
                path: test_path("~/ws"),
                groups: vec![inline_group(vec![make_package_with_vendored(
                    Some("member"),
                    "~/ws/member",
                    vec![super::make_vendored(Some("vendored"), "~/ws/vendor/helper")],
                )])],
                ..Workspace::default()
            };
            let root = RootItem::Rust(RustProject::Workspace(ws));

            let expanded: HashSet<ExpandKey> = [ExpandKey::Node(0)].into();
            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(rows.len(), 2, "got: {rows:?}");
            assert!(matches!(rows[0], VisibleRow::Root { .. }));
            assert!(matches!(rows[1], VisibleRow::Member { .. }));
            assert!(
                !rows
                    .iter()
                    .any(|row| matches!(row, VisibleRow::MemberVendored { .. })),
                "collapsed member should hide vendored children: {rows:?}"
            );

            let ws = Workspace {
                path: test_path("~/ws"),
                groups: vec![inline_group(vec![make_package_with_vendored(
                    Some("member"),
                    "~/ws/member",
                    vec![super::make_vendored(Some("vendored"), "~/ws/vendor/helper")],
                )])],
                ..Workspace::default()
            };
            let root = RootItem::Rust(RustProject::Workspace(ws));
            let expanded: HashSet<ExpandKey> =
                [ExpandKey::Node(0), ExpandKey::Member(0, 0, 0)].into();
            let rows = super::as_entries(vec![root]).compute_visible_rows(
                &tui_pane::ExpansionModel::from_open_keys(expanded.iter().cloned()),
                true,
            );

            assert_eq!(rows.len(), 3, "got: {rows:?}");
            assert!(matches!(rows[0], VisibleRow::Root { .. }));
            assert!(matches!(rows[1], VisibleRow::Member { .. }));
            assert!(matches!(
                rows[2],
                VisibleRow::MemberVendored {
                    node_index:     0,
                    group_index:    0,
                    member_index:   0,
                    vendored_index: 0,
                }
            ));
        }

        #[test]
        fn member_vendored_rows_render_two_space_indents_and_markers() {
            let member = make_package_with_vendored(
                Some("member"),
                "~/ws/member",
                vec![super::make_vendored(Some("helper"), "~/ws/vendor/helper")],
            );
            let root =
                make_workspace_with_members(Some("ws"), "~/ws", vec![inline_group(vec![member])]);
            let mut app = make_app(&[make_workspace_project(Some("ws"), "~/ws")]);
            apply_items(&mut app, std::slice::from_ref(&root));

            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.project_list.recompute_visibility(true);
            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|line| line.starts_with(" └─▶ member")),
                "member with hidden vendored children should render a collapsed marker: {rendered:?}"
            );
            assert!(
                !rendered.iter().any(|line| line.contains("helper (v)")),
                "collapsed member should hide vendored child rows: {rendered:?}"
            );

            app.project_list
                .expanded
                .expand(ExpandKey::Member(0, 0, 0), 0);
            app.project_list.recompute_visibility(true);
            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|line| line.starts_with(" └─▼ member")),
                "expanded member should render an expanded marker: {rendered:?}"
            );
            assert!(
                rendered
                    .iter()
                    .any(|line| line.starts_with("   └── helper (v)")),
                "vendored child should render two spaces deeper with an extended row marker: {rendered:?}"
            );
        }

        #[test]
        fn member_vendored_rows_render_box_drawing_continuations() {
            let first = make_package_with_vendored(
                Some("fake_widgets"),
                "~/ws/fake_widgets",
                vec![super::make_vendored(
                    Some("clay-layout"),
                    "~/ws/fake_widgets/vendor/clay-layout",
                )],
            );
            let second = make_package_raw(Some("bevy_lagrange"), "~/ws/bevy_lagrange", None);
            let third = make_package_raw(Some("fairy_dust"), "~/ws/fairy_dust", None);
            let root = make_workspace_with_members(
                Some("bevy_hana"),
                "~/ws",
                vec![inline_group(vec![first, second, third])],
            );
            let mut app = make_app(&[make_workspace_project(Some("bevy_hana"), "~/ws")]);
            apply_items(&mut app, std::slice::from_ref(&root));

            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.project_list
                .expanded
                .expand(ExpandKey::Member(0, 0, 0), 0);
            app.project_list.recompute_visibility(true);

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered
                    .iter()
                    .any(|line| line.starts_with(" ├─▼ fake_widgets")),
                "expanded member should render as a non-final branch: {rendered:?}"
            );
            assert!(
                rendered
                    .iter()
                    .any(|line| line.starts_with(" │ └── clay-layout (v)")),
                "vendored child should carry the ancestor continuation: {rendered:?}"
            );
            assert!(
                rendered
                    .iter()
                    .any(|line| line.starts_with(" ├── bevy_lagrange")),
                "middle member should extend the branch through the sibling marker slot: {rendered:?}"
            );
            assert!(
                rendered
                    .iter()
                    .any(|line| line.starts_with(" └── fairy_dust")),
                "final member should extend the branch through the sibling marker slot: {rendered:?}"
            );
        }

        #[test]
        fn vendored_rows_do_not_render_parent_ci_status() {
            let vendored_path = "~/ws/vendor/helper";
            let member = make_package_with_vendored(
                Some("member"),
                "~/ws/member",
                vec![super::make_vendored(Some("helper"), vendored_path)],
            );
            let root =
                make_workspace_with_members(Some("ws"), "~/ws", vec![inline_group(vec![member])]);
            let mut app = make_app(&[make_workspace_project(Some("ws"), "~/ws")]);
            apply_items(&mut app, std::slice::from_ref(&root));

            set_loaded_ci(
                &mut app,
                root.path(),
                vec![make_ci_run(1, CiStatus::Passed)],
                false,
                1,
            );

            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.project_list
                .expanded
                .expand(ExpandKey::Member(0, 0, 0), 0);
            app.project_list.recompute_visibility(true);

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered
                    .iter()
                    .any(|line| line.contains("ws") && line.contains(CI_PASSED)),
                "root row should still render CI status: {rendered:?}"
            );
            let vendored_row = rendered
                .iter()
                .find(|line| line.contains("helper (v)"))
                .unwrap_or_else(|| panic!("vendored row should render: {rendered:?}"));
            assert!(
                !vendored_row.contains(CI_PASSED),
                "vendored row should not inherit parent CI status: {vendored_row}"
            );
        }
    }
    mod state {
        use std::collections::BTreeMap;
        use std::collections::HashMap;
        use std::path::Path;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        use cargo_metadata::PackageId;
        use cargo_metadata::TargetKind;
        use cargo_metadata::semver::Version;
        use tempfile::TempDir;

        use super::*;
        use crate::config;
        use crate::config::LintIndicator;
        use crate::constants::IN_SYNC;
        use crate::constants::NO_REMOTE_SYNC;
        use crate::http::RepositoryDescription;
        use crate::lint::CachedLintStatus;
        use crate::lint::LintRun;
        use crate::lint::LintRunDuration;
        use crate::lint::LintRunFinishTime;
        use crate::lint::LintRunPhase;
        use crate::lint::LintRunStatus;
        use crate::project::AbsolutePath;
        use crate::project::AheadBehind;
        use crate::project::CachedWorkspaceMetadata;
        use crate::project::CheckoutBisect;
        use crate::project::CommitDate;
        use crate::project::Comparison;
        use crate::project::CratesIoRelease;
        use crate::project::FINGERPRINT_CAPTURES;
        use crate::project::FileStamp;
        use crate::project::FirstCommit;
        use crate::project::GitHubDescription;
        use crate::project::GithubRunCount;
        use crate::project::HeadState;
        use crate::project::ManifestDescription;
        use crate::project::ManifestFingerprint;
        use crate::project::ManifestHomepage;
        use crate::project::ManifestLicense;
        use crate::project::ManifestRepository;
        use crate::project::Package;
        use crate::project::PackageRecord;
        use crate::project::PriorPullRequestData;
        use crate::project::ProjectCiInfoAccess;
        use crate::project::ProjectLanguageScan;
        use crate::project::ProjectName;
        use crate::project::ProjectPrData;
        use crate::project::ProjectPrInfo;
        use crate::project::PublishPolicy;
        use crate::project::PublishStatus;
        use crate::project::PullRequestCompleteness;
        use crate::project::PullRequestGoneReason;
        use crate::project::PullRequestHeadRepository;
        use crate::project::PullRequestInfo;
        use crate::project::PullRequestState;
        use crate::project::RemoteList;
        use crate::project::ResolvedBranch;
        use crate::project::RootItem;
        use crate::project::RustProject;
        use crate::project::TargetSizeMeasurement;
        use crate::project::TrackedRef;
        use crate::project::WorkspaceMetadata;
        use crate::project::WorktreeGroup;
        use crate::project::WorktreeStatus;
        use crate::scan::CargoMetadataError;
        use crate::tui::app::ConfirmAction;
        use crate::tui::app::ConfirmationModalState;
        use crate::tui::app::ConfirmationReadiness;
        use crate::tui::app::ProjectMetadataState;
        use crate::tui::app::phase_state::Denominator;
        use crate::tui::app::phase_state::FailureReason;
        use crate::tui::app::phase_state::PhaseLifecycle;
        use crate::tui::app::target_index::CleanSelection;
        use crate::tui::constants::STARTUP_ROW_MIN_VISIBLE;
        use crate::tui::keymap::CiRunsAction;
        use crate::tui::keymap::LintsAction;
        use crate::tui::panes;
        use crate::tui::panes::PackageContent;
        use crate::tui::state::CiApplicability;
        use crate::tui::state::CiDisplay;
        use crate::tui::state::StartupNetworkReadiness;
        use crate::tui::terminal::CleanMsg;
        fn test_pull_request_info(number: u32, title: &str) -> PullRequestInfo {
            test_pull_request_info_with_state(number, title, PullRequestState::Ready)
        }

        fn test_pull_request_info_with_state(
            number: u32,
            title: &str,
            state: PullRequestState,
        ) -> PullRequestInfo {
            PullRequestInfo {
                number,
                title: title.to_string(),
                url: format!("https://github.com/natepiano/cargo-port/pull/{number}"),
                state,
                head: "feat/open-prs".to_string(),
                head_repository: PullRequestHeadRepository::Known(crate::project::OwnerRepo::new(
                    "natepiano",
                    "cargo-port",
                )),
                base: "main".to_string(),
            }
        }

        fn test_pr_info(open: Vec<PullRequestInfo>) -> ProjectPrInfo {
            ProjectPrInfo {
                open,
                default_branch: "main".to_string(),
                fetched_at: "2026-05-27T20:51:11Z".to_string(),
                completeness: PullRequestCompleteness::Complete,
                viewer_login: "natepiano".to_string(),
                owner_repo: crate::project::OwnerRepo::new("natepiano", "cargo-port"),
            }
        }

        fn test_pr_data(open: Vec<PullRequestInfo>) -> ProjectPrData {
            ProjectPrData::Loaded(test_pr_info(open))
        }

        #[test]
        fn lint_runtime_waits_for_scan_completion() {
            let project = make_project(Some("demo"), "~/demo");
            let abs_path = test_path("~/demo");
            let mut app = make_app(&[project]);

            assert!(app.lint_runtime_projects().is_empty());

            app.scan.state.phase = ScanPhase::Complete;
            let projects = app.lint_runtime_projects();
            assert_eq!(projects.len(), 1);
            assert_eq!(projects[0].abs_path, abs_path);
            assert_eq!(
                projects[0].project_label,
                crate::project::home_relative_path(&abs_path)
            );
        }

        #[test]
        fn workspace_members_show_parent_owner_ci_without_storing_member_state() {
            let workspace = make_workspace_project(Some("ws"), "~/ws");
            let member = make_project(Some("core"), "~/ws/core");
            let root = make_workspace_with_members(
                Some("ws"),
                "~/ws",
                vec![inline_group(vec![make_member(Some("core"), "~/ws/core")])],
            );

            let mut app = make_app(&[workspace, member]);
            apply_items(&mut app, &[root]);

            app.insert_ci_runs(
                test_path("~/ws").as_path(),
                vec![make_ci_run(1, CiStatus::Passed)],
                GithubRunCount::Known(0),
            );

            assert_eq!(
                app.project_list
                    .ci_status_using_lookup(test_path("~/ws").as_path(), &app.ci.status_lookup()),
                Some(CiStatus::Passed)
            );
            assert!(matches!(
                app.project_list.ci_data_for(test_path("~/ws").as_path()),
                Some(crate::project::ProjectCiData::Loaded(_))
            ));
            assert_eq!(
                app.project_list.ci_status_using_lookup(
                    test_path("~/ws/core").as_path(),
                    &app.ci.status_lookup()
                ),
                Some(CiStatus::Passed)
            );
            assert!(matches!(
                app.project_list
                    .ci_info_for(test_path("~/ws/core").as_path()),
                ProjectCiInfoAccess::Loaded(_)
            ));
            // Member resolves to the same entry-level ci_data as the workspace root.
            assert!(matches!(
                app.project_list
                    .ci_data_for(test_path("~/ws/core").as_path()),
                Some(crate::project::ProjectCiData::Loaded(_))
            ));
        }

        #[test]
        fn workspace_member_ci_toggle_branch_and_mode_match_workspace_root() {
            let workspace = make_workspace_project(Some("ws"), "~/ws");
            let member = make_project(Some("core"), "~/ws/core");
            let root = make_workspace_with_members(
                Some("ws"),
                "~/ws",
                vec![inline_group(vec![make_member(Some("core"), "~/ws/core")])],
            );
            let mut app = make_app(&[workspace, member]);
            apply_items(&mut app, &[root]);

            apply_git_info(
                &mut app,
                test_path("~/ws").as_path(),
                make_git_info(Some("https://github.com/natepiano/ws")),
            );
            app.insert_ci_runs(
                test_path("~/ws").as_path(),
                vec![
                    CiRun {
                        branch: "main".to_string(),
                        ..make_ci_run(1, CiStatus::Passed)
                    },
                    CiRun {
                        branch: "feature".to_string(),
                        ..make_ci_run(2, CiStatus::Failed)
                    },
                ],
                GithubRunCount::Known(0),
            );

            let ws = test_path("~/ws");
            let core = test_path("~/ws/core");

            // The member resolves its CI branch and toggle to the workspace root,
            // so the all/branch filter is offered on the member just like on the
            // parent, and the default branch-only view filters the shared runs to
            // the workspace branch.
            assert!(app.ci_toggle_available_for(ws.as_path()));
            assert!(app.ci_toggle_available_for(core.as_path()));
            assert_eq!(
                app.project_list.current_branch_for(core.as_path()),
                Some("main")
            );
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(core.as_path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["main"]
            );

            // Toggling on the member writes the owner's mode, so the workspace
            // root sees All too — the toggle state is shared, not per-row.
            app.set_ci_display_mode_for(core.as_path(), CiRunDisplayMode::All);
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(ws.as_path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["main", "feature"]
            );
        }

        #[test]
        fn vendored_crate_ci_toggle_and_branch_resolve_to_checkout_root() {
            let vendored_path = "~/app/vendor/helper";
            let member = make_package_with_vendored(
                Some("member"),
                "~/app/crates/member",
                vec![super::make_vendored(Some("helper"), vendored_path)],
            );
            let root_item = RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                Some("app"),
                "~/app",
                vec![inline_group(vec![member])],
                None,
            )));
            let mut app = make_app(&[make_workspace_project(Some("app"), "~/app")]);
            apply_items(&mut app, &[root_item]);

            apply_git_info(
                &mut app,
                test_path("~/app").as_path(),
                make_git_info(Some("https://github.com/natepiano/app")),
            );
            app.insert_ci_runs(
                test_path("~/app").as_path(),
                vec![
                    CiRun {
                        branch: "main".to_string(),
                        ..make_ci_run(1, CiStatus::Passed)
                    },
                    CiRun {
                        branch: "feature".to_string(),
                        ..make_ci_run(2, CiStatus::Failed)
                    },
                ],
                GithubRunCount::Known(0),
            );

            let helper = test_path(vendored_path);

            // A vendored crate is not a lint owner, but it still lives inside the
            // workspace checkout — so its CI branch and toggle resolve to the
            // workspace root just like a member's.
            assert!(app.ci_toggle_available_for(helper.as_path()));
            assert_eq!(
                app.project_list.current_branch_for(helper.as_path()),
                Some("main")
            );
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(helper.as_path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["main"]
            );
        }

        #[test]
        fn pull_request_disappearance_pushes_deleted_toast() {
            let project = make_project(Some("cargo-port"), "~/cargo-port");
            let path = test_path("~/cargo-port");
            let mut app = make_app(&[project]);
            apply_git_info(
                &mut app,
                path.as_path(),
                make_git_info(Some("https://github.com/natepiano/cargo-port")),
            );
            let repo = crate::project::OwnerRepo::new("natepiano", "cargo-port");

            apply_bg_msg(
                &mut app,
                BackgroundMsg::PullRequests {
                    repo: repo.clone(),
                    data: test_pr_data(vec![test_pull_request_info(1, "test: exercise PR toast")]),
                },
            );
            assert!(
                app.framework
                    .toasts
                    .active_now()
                    .iter()
                    .all(|toast| !toast.title().starts_with("Pull request")),
                "initial PR load should not announce deletion"
            );
            apply_bg_msg(
                &mut app,
                BackgroundMsg::PullRequests {
                    repo: repo.clone(),
                    data: ProjectPrData::Loading(PriorPullRequestData::LastKnown(test_pr_info(
                        vec![test_pull_request_info(1, "test: exercise PR toast")],
                    ))),
                },
            );
            assert!(
                app.framework
                    .toasts
                    .active_now()
                    .iter()
                    .all(|toast| !toast.title().starts_with("Pull request")),
                "loading refresh should preserve the old PR without announcing deletion"
            );

            apply_bg_msg(
                &mut app,
                BackgroundMsg::PullRequests {
                    repo: repo.clone(),
                    data: test_pr_data(Vec::new()),
                },
            );

            apply_bg_msg(
                &mut app,
                BackgroundMsg::PullRequestDisappeared {
                    repo,
                    pull_request: test_pull_request_info(1, "test: exercise PR toast"),
                    reason: PullRequestGoneReason::Merged {
                        base: "main".to_string(),
                    },
                },
            );

            let toast = app
                .framework
                .toasts
                .active_now()
                .into_iter()
                .find(|toast| toast.title() == "Pull request merged")
                .expect("merged PR toast should be visible");
            assert!(toast.body().contains("natepiano/cargo-port"));
            assert!(toast.body().contains("#1 test: exercise PR toast"));
            assert!(toast.body().contains("merged into main"));
        }

        #[test]
        fn open_pull_request_count_does_not_change_project_list_label() {
            let project = make_project(Some("cargo-port"), "~/cargo-port");
            let path = test_path("~/cargo-port");
            let mut app = make_app(&[project]);
            apply_git_info(
                &mut app,
                path.as_path(),
                make_git_info(Some("https://github.com/natepiano/cargo-port")),
            );
            apply_bg_msg(
                &mut app,
                BackgroundMsg::PullRequests {
                    repo: crate::project::OwnerRepo::new("natepiano", "cargo-port"),
                    data: test_pr_data(vec![test_pull_request_info(
                        5,
                        "feat: poll PR check state",
                    )]),
                },
            );

            let labels = app
                .project_list
                .resolved_root_labels(bool::from(app.config.include_non_rust()));

            assert_eq!(labels, vec!["cargo-port"]);
        }

        #[test]
        fn pull_request_checks_finished_pushes_toast() {
            let project = make_project(Some("cargo-port"), "~/cargo-port");
            let path = test_path("~/cargo-port");
            let mut app = make_app(&[project]);
            apply_git_info(
                &mut app,
                path.as_path(),
                make_git_info(Some("https://github.com/natepiano/cargo-port")),
            );
            let repo = crate::project::OwnerRepo::new("natepiano", "cargo-port");
            app.net.github.insert_pr_check_poll(repo.clone(), 7);

            apply_bg_msg(
                &mut app,
                BackgroundMsg::PullRequests {
                    repo,
                    data: test_pr_data(vec![test_pull_request_info_with_state(
                        7,
                        "test: exercise PR check marker",
                        PullRequestState::Ready,
                    )]),
                },
            );

            let toast = app
                .framework
                .toasts
                .active_now()
                .into_iter()
                .find(|toast| toast.title() == "Pull request checks finished")
                .expect("checks-finished toast should be visible");
            assert!(toast.body().contains("#7 test: exercise PR check marker"));
            assert!(toast.body().contains("is ready"));
        }

        #[test]
        fn active_pull_request_check_poll_keeps_animation_tick_live() {
            let project = make_project(Some("cargo-port"), "~/cargo-port");
            let mut app = make_app(&[project]);
            app.scan.state.phase = ScanPhase::Complete;

            assert_eq!(app.animation_timeout(), Duration::from_secs(1));

            app.net
                .github
                .insert_pr_check_poll(crate::project::OwnerRepo::new("natepiano", "cargo-port"), 7);

            assert_eq!(app.animation_timeout(), Duration::from_millis(80));
        }

        #[test]
        fn static_single_line_toast_uses_countdown_deadline() {
            let project = make_project(Some("cargo-port"), "~/cargo-port");
            let mut app = make_app(&[project]);
            app.scan.state.phase = ScanPhase::Complete;

            app.show_timed_toast("Settings", "Updated");

            let timeout = app.animation_timeout();
            assert!(timeout > Duration::ZERO);
            assert!(timeout < Duration::from_secs(1));
        }

        #[test]
        fn ci_fetch_on_member_targets_workspace_owner_path() {
            let workspace = make_workspace_project(Some("ws"), "~/ws");
            let member = make_project(Some("core"), "~/ws/core");
            let root = make_workspace_with_members(
                Some("ws"),
                "~/ws",
                vec![inline_group(vec![make_member(Some("core"), "~/ws/core")])],
            );

            let mut app = make_app(&[workspace, member.clone()]);
            apply_items(&mut app, &[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.ensure_visible_rows_cached();
            app.project_list
                .select_project_in_tree(member.path(), false);

            apply_git_info(
                &mut app,
                test_path("~/ws").as_path(),
                make_git_info(Some("https://github.com/natepiano/demo")),
            );

            panes::handle_ci_runs_key(
                &mut app,
                &crossterm::event::KeyEvent::new(
                    KeyCode::Char('f'),
                    crossterm::event::KeyModifiers::NONE,
                ),
            );
            assert_eq!(
                app.inflight
                    .pending_ci_fetch_ref()
                    .as_ref()
                    .map(|fetch| fetch.project_path.clone()),
                Some(test_path("~/ws").display().to_string())
            );
        }

        #[test]
        fn linked_worktree_shares_github_metadata_with_primary_after_repo_meta_fetch() {
            // Regression: a linked worktree on a branch without an upstream
            // never fires its own GitHub fetch, so the About field would stay
            // empty even after the primary's fetch landed. `github_info` lives
            // on `GitRepo` (per ProjectEntry) so all checkouts of the same repo
            // see the same description.
            let primary_ws = make_workspace_raw(Some("ws"), "~/ws", vec![], None);
            let linked_ws =
                make_workspace_raw(Some("ws_feat"), "~/ws_feat", vec![], Some("ws_feat"));
            let root = make_workspace_worktrees_item(primary_ws, vec![linked_ws]);
            let primary_path = test_path("~/ws");
            let linked_path = test_path("~/ws_feat");

            let mut app = make_app(&[make_workspace_project(Some("ws"), "~/ws")]);
            apply_items(&mut app, &[root]);

            app.project_list.handle_repo_meta(
                primary_path.as_path(),
                42,
                RepositoryDescription::Text("a great repo".to_string()),
            );

            let read_description = |p: &Path| {
                app.project_list
                    .entry_containing(p)
                    .and_then(|entry| entry.git_repo.as_ref())
                    .and_then(|repo| repo.github_info.as_ref())
                    .and_then(|gh| match &gh.description {
                        GitHubDescription::NotProvided => None,
                        GitHubDescription::Text(text) => Some(text.as_str()),
                    })
            };

            assert_eq!(
                read_description(primary_path.as_path()),
                Some("a great repo"),
            );
            assert_eq!(
                read_description(linked_path.as_path()),
                Some("a great repo"),
                "linked worktree should see the primary's fetched description",
            );
        }

        #[test]
        fn worktree_group_shares_ci_data_across_primary_and_linked() {
            let member = make_project(Some("core"), "~/ws/core");

            let primary_ws = make_workspace_raw(
                Some("ws"),
                "~/ws",
                vec![inline_group(vec![make_member(Some("core"), "~/ws/core")])],
                None,
            );
            let linked_ws = make_workspace_raw(
                Some("ws_feat"),
                "~/ws_feat",
                vec![inline_group(vec![make_member(
                    Some("feat_core"),
                    "~/ws_feat/core",
                )])],
                Some("ws_feat"),
            );
            let root = make_workspace_worktrees_item(primary_ws, vec![linked_ws]);
            let root_path = test_path("~/ws");
            let feature_path = test_path("~/ws_feat");

            let mut app = make_app(&[make_workspace_project(Some("ws"), "~/ws"), member.clone()]);
            apply_items(&mut app, &[root]);

            set_loaded_ci(
                &mut app,
                root_path.as_path(),
                vec![make_ci_run(3, CiStatus::Passed)],
                false,
                0,
            );

            // Linked worktree resolves to the same per-repo ci_data slot.
            assert!(matches!(
                app.project_list.ci_data_for(feature_path.as_path()),
                Some(crate::project::ProjectCiData::Loaded(_))
            ));
            // Member inside the workspace also shares the entry-level ci_data.
            assert!(matches!(
                app.project_list.ci_info_for(member.path()),
                ProjectCiInfoAccess::Loaded(_)
            ));
        }

        #[test]
        fn ci_for_prefers_runs_matching_local_branch() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("acme".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Named(
                                "origin/main".to_string(),
                            ),
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![
                    CiRun {
                        branch: "main".to_string(),
                        ..make_ci_run(9, CiStatus::Passed)
                    },
                    CiRun {
                        branch: "feat/demo".to_string(),
                        ..make_ci_run(8, CiStatus::Failed)
                    },
                ],
                false,
                0,
            );

            assert_eq!(
                app.project_list
                    .ci_status_using_lookup(project.path(), &app.ci.status_lookup()),
                Some(CiStatus::Failed)
            );
        }

        #[test]
        fn ci_for_default_branch_prefers_matching_branch_runs() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("main".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("acme".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Named(
                                "origin/main".to_string(),
                            ),
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![
                    CiRun {
                        branch: "release".to_string(),
                        ..make_ci_run(9, CiStatus::Failed)
                    },
                    CiRun {
                        branch: "main".to_string(),
                        ..make_ci_run(8, CiStatus::Passed)
                    },
                ],
                false,
                0,
            );

            assert_eq!(
                app.project_list
                    .ci_status_using_lookup(project.path(), &app.ci.status_lookup()),
                Some(CiStatus::Passed)
            );
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(project.path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["main"]
            );
        }

        #[test]
        fn ci_toggle_switches_non_default_branch_between_branch_only_and_all_runs() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("acme".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Named(
                                "origin/main".to_string(),
                            ),
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![
                    CiRun {
                        branch: "main".to_string(),
                        ..make_ci_run(9, CiStatus::Passed)
                    },
                    CiRun {
                        branch: "feat/demo".to_string(),
                        ..make_ci_run(8, CiStatus::Failed)
                    },
                ],
                false,
                0,
            );

            assert_eq!(
                app.project_list
                    .ci_status_using_lookup(project.path(), &app.ci.status_lookup()),
                Some(CiStatus::Failed)
            );
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(project.path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["feat/demo"]
            );

            app.set_ci_display_mode_for(project.path(), CiRunDisplayMode::All);

            assert_eq!(
                app.project_list
                    .ci_status_using_lookup(project.path(), &app.ci.status_lookup()),
                Some(CiStatus::Passed)
            );
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(project.path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["main", "feat/demo"]
            );
        }

        #[test]
        fn startup_lint_history_completes_when_loaded_from_disk() {
            let project_a = make_project(Some("a"), "~/a");
            let project_b = make_project(Some("b"), "~/b");
            let mut app = make_app(&[project_a.clone(), project_b.clone()]);
            app.scan.state.phase = ScanPhase::Complete;

            app.initialize_startup_phase_tracker();

            // The "Lint history" row is seeded with every Rust project whose history
            // will be read from disk — it tracks the load, never live lint runs.
            let expected = app
                .startup
                .lint_phase
                .expected
                .keys()
                .expect("lint expected");
            assert_eq!(expected.len(), 2);
            assert!(expected.contains(project_a.path().as_path()));
            assert!(expected.contains(project_b.path().as_path()));
            assert!(app.startup.lint_phase.complete_at().is_none());

            // The single off-thread history-load batch marks every project seen and
            // completes the row.
            app.handle_bg_msg(BackgroundMsg::LintHistoryLoaded {
                entries: vec![
                    (project_a.path().to_path_buf().into(), Vec::new()),
                    (project_b.path().to_path_buf().into(), Vec::new()),
                ],
            });

            assert!(app.startup.lint_phase.complete_at().is_some());
            app.prune_toasts();
        }

        #[test]
        fn startup_git_expected_uses_top_level_git_directories() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let non_rust_dir = tmp.path().join(".claude");
            let workspace_dir = tmp.path().join("bevy");
            let primary_dir = tmp.path().join("cargo-port");
            let linked_dir = tmp.path().join("cargo-port_feat");
            let member_dir = workspace_dir.join("crates").join("core");

            std::fs::create_dir_all(non_rust_dir.join(".git")).expect("create test directory");
            std::fs::create_dir_all(workspace_dir.join(".git")).expect("create test directory");
            std::fs::create_dir_all(primary_dir.join(".git")).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");
            std::fs::create_dir_all(&member_dir).expect("create test directory");

            let non_rust = RootItem::NonRust(NonRustProject::new(
                AbsolutePath::from(non_rust_dir.clone()),
                ProjectName::Named(".claude".to_string()),
            ));
            let workspace = RootItem::Rust(RustProject::Workspace(Workspace {
                path: AbsolutePath::from(workspace_dir.clone()),
                name: Some("bevy".to_string()).into(),
                groups: vec![inline_group(vec![Package {
                    path: AbsolutePath::from(member_dir),
                    name: PackageDeclaredName::Named("core".to_string()),
                    ..Package::default()
                }])],
                ..Workspace::default()
            }));
            let primary = Package {
                path: AbsolutePath::from(primary_dir.clone()),
                name: PackageDeclaredName::Named("cargo-port".to_string()),
                worktree_status: WorktreeStatus::Primary {
                    root: AbsolutePath::from(primary_dir.clone()),
                },
                ..Package::default()
            };
            let linked = Package {
                path: AbsolutePath::from(linked_dir),
                name: PackageDeclaredName::Named("cargo-port_feat".to_string()),
                worktree_status: WorktreeStatus::Linked {
                    primary: AbsolutePath::from(primary_dir.clone()),
                },
                ..Package::default()
            };
            let worktrees = RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ));

            let mut app = make_app(&[]);
            apply_items(&mut app, &[non_rust, workspace, worktrees]);
            app.scan.state.phase = ScanPhase::Complete;

            app.initialize_startup_phase_tracker();

            assert_eq!(
                app.startup.git.expected.keys(),
                Some(&HashSet::from([
                    AbsolutePath::from(non_rust_dir.join(".git")),
                    AbsolutePath::from(workspace_dir.join(".git")),
                    AbsolutePath::from(primary_dir.join(".git")),
                ]))
            );
        }

        #[test]
        fn startup_git_seen_marks_owner_git_directory_for_member_updates() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let workspace_dir = tmp.path().join("bevy");
            let member_dir = workspace_dir.join("crates").join("core");
            std::fs::create_dir_all(workspace_dir.join(".git")).expect("create test directory");
            std::fs::create_dir_all(&member_dir).expect("create test directory");

            let workspace = RootItem::Rust(RustProject::Workspace(Workspace {
                path: AbsolutePath::from(workspace_dir.clone()),
                name: Some("bevy".to_string()).into(),
                groups: vec![inline_group(vec![Package {
                    path: AbsolutePath::from(member_dir.clone()),
                    name: PackageDeclaredName::Named("core".to_string()),
                    ..Package::default()
                }])],
                ..Workspace::default()
            }));

            let mut app = make_app(&[]);
            apply_items(&mut app, &[workspace]);
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            apply_git_info(&mut app, member_dir.as_path(), make_git_info(None));

            assert!(
                app.startup
                    .git
                    .seen
                    .contains(workspace_dir.join(".git").as_path())
            );
        }

        #[test]
        fn lint_toast_reuses_existing_on_restart() {
            let temp_dir = tempfile::tempdir().expect("tempdir");
            let project_dir = temp_dir.path().join("a");
            std::fs::create_dir_all(&project_dir).expect("project dir");
            std::fs::write(
                project_dir.join("Cargo.toml"),
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .expect("cargo toml");
            let project = item_from_project_dir(&project_dir);
            let project_path = project.path().clone();
            let mut app = make_app(&[project]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            app.config.current_mut().lint.include =
                vec![project_path.to_string_lossy().to_string()];
            app.scan.state.phase = ScanPhase::Complete;

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path.clone(),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            let first_toast = app.lint.running_toast_id();
            assert!(first_toast.is_some());

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path.clone(),
                status: LintStatus::Passed(parse_ts("2026-03-30T14:23:18-05:00")),
                origin: LintRunOrigin::Normal,
            });
            assert_eq!(app.lint.running_toast_id(), first_toast);

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path,
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:24:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            assert_eq!(app.lint.running_toast_id(), first_toast);
        }

        #[test]
        fn lint_toast_prunes_entries_that_are_not_running_in_project_state() {
            let project = make_project(Some("a"), "~/a");
            let mut app = make_app(std::slice::from_ref(&project));
            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   test_path("~/a"),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            assert!(
                app.lint
                    .running_toast_contains_path(test_path("~/a").as_path())
            );

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   test_path("~/a"),
                status: LintStatus::NoLog,
                origin: LintRunOrigin::Normal,
            });

            assert!(app.lint.running_toast_is_empty());
            assert_eq!(lint_toast_running_items(&app), [] as [String; 0]);
        }

        #[test]
        fn startup_catch_up_batch_titles_running_toast_distinctly() {
            let project = make_project(Some("a"), "~/a");
            let mut app = make_app(std::slice::from_ref(&project));

            // The runtime marks startup catch-up runs explicitly, so the first
            // catch-up running status creates the distinct catch-up toast.
            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   test_path("~/a"),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::CatchUp,
            });

            let titles: Vec<String> = app
                .framework
                .toasts
                .active_now()
                .iter()
                .map(|toast| toast.title().to_string())
                .collect();
            assert!(
                titles.iter().any(|title| title == "Catch-up lints"),
                "the catch-up batch titles the running toast distinctly: {titles:?}"
            );
            assert!(
                !titles.iter().any(|title| title == "Lints"),
                "no separate plain Lints toast is created for the catch-up batch: {titles:?}"
            );
        }

        #[test]
        fn normal_lints_do_not_append_to_active_catch_up_lint_toast() {
            let catch_up = make_project(Some("a"), "~/a");
            let normal = make_project(Some("b"), "~/b");
            let mut app = make_app(&[catch_up, normal]);

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   test_path("~/a"),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::CatchUp,
            });
            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   test_path("~/b"),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:19-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });

            let titles: Vec<String> = app
                .framework
                .toasts
                .active_now()
                .iter()
                .map(|toast| toast.title().to_string())
                .collect();
            assert!(
                titles.iter().any(|title| title == "Catch-up lints"),
                "catch-up run should keep its own toast: {titles:?}"
            );
            assert!(
                titles.iter().any(|title| title == "Lints"),
                "normal run should create its own toast: {titles:?}"
            );
            assert!(
                app.lint
                    .catch_up_running_toast_contains_path(test_path("~/a").as_path())
            );
            assert!(
                app.lint
                    .normal_running_toast_contains_path(test_path("~/b").as_path())
            );
            assert!(
                !app.lint
                    .catch_up_running_toast_contains_path(test_path("~/b").as_path())
            );
        }

        #[test]
        fn startup_lint_status_does_not_overwrite_live_running_lint() {
            let project = make_project(Some("a"), "~/a");
            let project_path = project.path().clone();
            let mut app = make_app(&[project]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            app.scan.state.phase = ScanPhase::Complete;

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path.clone(),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            let first_toast = app.lint.running_toast_id();

            app.handle_bg_msg(BackgroundMsg::LintStartupStatus {
                path:   project_path.clone(),
                status: CachedLintStatus::NoLog,
            });

            assert!(matches!(
                crate::tui::state::Lint::status_for_root(&app.project_list[0].root_item),
                LintStatus::Running(..)
            ));
            assert_eq!(app.lint.running_toast_id(), first_toast);
            assert!(app.lint.running_toast_contains_path(project_path.as_path()));
        }

        #[test]
        fn lint_history_load_does_not_overwrite_live_running_lint() {
            let project = make_project(Some("a"), "~/a");
            let project_path = project.path().clone();
            let mut app = make_app(&[project]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            app.scan.state.phase = ScanPhase::Complete;

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path.clone(),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            let first_toast = app.lint.running_toast_id();

            app.handle_bg_msg(BackgroundMsg::LintHistoryLoaded {
                entries: vec![(
                    project_path.clone(),
                    vec![LintRun {
                        run_id:        "previous".to_string(),
                        started_at:    "2026-03-30T13:22:18-05:00".to_string(),
                        finished_at:   LintRunFinishTime::Recorded(
                            "2026-03-30T13:23:18-05:00".to_string(),
                        ),
                        duration_ms:   LintRunDuration::MeasuredMilliseconds(60_000),
                        status:        LintRunStatus::Passed,
                        commands:      Vec::new(),
                        archive_bytes: 0,
                    }],
                )],
            });

            assert!(matches!(
                crate::tui::state::Lint::status_for_root(&app.project_list[0].root_item),
                LintStatus::Running(..)
            ));
            assert_eq!(app.lint.running_toast_id(), first_toast);
            assert!(app.lint.running_toast_contains_path(project_path.as_path()));
        }

        #[test]
        fn live_lint_status_updates_project_model_and_detail_cache() {
            let project = make_project(Some("a"), "~/a");
            let project_path = project.path().clone();
            let mut app = make_app(&[project]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            app.scan.state.phase = ScanPhase::Complete;
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            assert!(matches!(
                &package.lint_display,
                crate::tui::state::LintDisplay::NoRuns
            ));
            let generation_before = app.scan.generation();

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path.clone(),
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });

            assert!(
                app.scan.generation() > generation_before,
                "live lint status must invalidate cached detail panes"
            );
            assert!(matches!(
                crate::tui::state::Lint::status_for_root(&app.project_list[0].root_item),
                LintStatus::Running(..)
            ));
            assert!(app.lint.running_toast_contains_path(project_path.as_path()));

            app.ensure_detail_cached();
            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            let display = package.lint_display.clone();
            assert!(
                matches!(
                    display,
                    crate::tui::state::LintDisplay::Runs {
                        count:  0,
                        status: LintStatus::Running(..),
                    }
                ),
                "{display:?}"
            );
        }

        #[test]
        fn lint_runtime_projects_uses_workspace_root_not_members() {
            let workspace = make_workspace_project(Some("hana"), "~/rust/hana");
            let member_a = make_project(Some("hana_core"), "~/rust/hana/crates/hana_core");
            let member_b = make_project(Some("hana_ui"), "~/rust/hana/crates/hana_ui");
            let root = make_workspace_with_members(
                Some("hana"),
                "~/rust/hana",
                vec![inline_group(vec![
                    make_member(Some("hana_core"), "~/rust/hana/crates/hana_core"),
                    make_member(Some("hana_ui"), "~/rust/hana/crates/hana_ui"),
                ])],
            );

            let mut app = make_app(&[workspace, member_a, member_b]);
            apply_items(&mut app, &[root]);
            app.scan.state.phase = ScanPhase::Complete;

            let projects = app.lint_runtime_projects();
            assert_eq!(projects.len(), 1);
            assert_eq!(projects[0].abs_path, test_path("~/rust/hana"));
            assert_eq!(
                projects[0].project_label,
                crate::project::home_relative_path(test_path("~/rust/hana").as_path())
            );
        }

        #[test]
        fn lint_runtime_projects_deduplicates_primary_worktree_path() {
            let root_item = make_package_worktrees_item(
                make_package_raw(Some("ws"), "~/ws", None),
                vec![make_package_raw(
                    Some("ws_feat"),
                    "~/ws_feat",
                    Some("ws_feat"),
                )],
            );
            let feature_item = make_project(Some("ws_feat"), "~/ws_feat");

            let mut app = make_app(&[make_project(Some("ws"), "~/ws"), feature_item]);
            apply_items(&mut app, &[root_item]);
            app.scan.state.phase = ScanPhase::Complete;

            let projects = app.lint_runtime_projects();
            assert_eq!(projects.len(), 2);
            assert_eq!(projects[0].abs_path, test_path("~/ws"));
            assert_eq!(projects[1].abs_path, test_path("~/ws_feat"));
            assert_eq!(
                projects[0].project_label,
                crate::project::home_relative_path(test_path("~/ws").as_path())
            );
            assert_eq!(
                projects[1].project_label,
                crate::project::home_relative_path(test_path("~/ws_feat").as_path())
            );
        }

        #[test]
        fn vendored_path_dependency_becomes_ci_owner() {
            let root_item = {
                let pkg = Package {
                    path: test_path("~/app"),
                    name: PackageDeclaredName::Named("app".to_string()),
                    rust: RustInfo {
                        vendored: vec![super::make_vendored(Some("helper"), "~/app/vendor/helper")],
                        ..RustInfo::default()
                    },
                    ..Package::default()
                };
                RootItem::Rust(RustProject::Package(pkg))
            };
            let vendored = make_project(Some("helper"), "~/app/vendor/helper");

            let mut app = make_app(&[make_project(Some("app"), "~/app"), vendored.clone()]);
            apply_items(&mut app, &[root_item]);

            assert!(app.project_list.is_vendored_path(vendored.path()));
            assert!(
                app.project_list.entry_containing(vendored.path()).is_some(),
                "vendored path should resolve to an owning ProjectEntry"
            );
        }

        #[test]
        fn member_vendored_path_receives_project_info_updates() {
            let vendored_path = test_path("~/app/vendor/helper");
            let member = make_package_with_vendored(
                Some("member"),
                "~/app/crates/member",
                vec![super::make_vendored(Some("helper"), "~/app/vendor/helper")],
            );
            let root_item = RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                Some("app"),
                "~/app",
                vec![inline_group(vec![member])],
                None,
            )));
            let mut app = make_app(&[make_workspace_project(Some("app"), "~/app")]);
            apply_items(&mut app, &[root_item]);

            app.handle_disk_usage(vendored_path.as_path(), 4097);
            app.project_list.handle_language_stats_batch(vec![(
                vendored_path.clone(),
                crate::project::LanguageStats {
                    entries: vec![crate::project::LangEntry {
                        language: "Rust".to_string(),
                        files:    1,
                        code:     7,
                        comments: 0,
                        blanks:   0,
                        children: Vec::new(),
                    }],
                },
            )]);
            app.project_list.handle_crates_io_version_msg(
                vendored_path.as_path(),
                CratesIoRelease {
                    version:    "0.4.0".to_string(),
                    prerelease: None,
                    downloads:  3_208,
                },
            );

            let vendored = app
                .project_list
                .vendored_at_path(vendored_path.as_path())
                .expect("member-owned vendored package should be addressable by path");
            assert_eq!(vendored.project_info.disk.total(), Some(4097));
            assert!(
                matches!(&vendored.project_info.language_stats, ProjectLanguageScan::Collected(stats) if stats.entries.len() == 1)
            );
            assert_eq!(
                vendored.crates_io,
                crate::project::CratesIoReleaseState::Released(crate::project::CratesIoRelease {
                    version:    "0.4.0".to_string(),
                    prerelease: None,
                    downloads:  3_208,
                })
            );
        }

        #[test]
        fn project_refresh_preserves_crates_io_version() {
            let path = test_path("~/demo");
            let mut app = make_app(&[make_project(Some("demo"), "~/demo")]);

            app.project_list.handle_crates_io_version_msg(
                path.as_path(),
                CratesIoRelease {
                    version:    "0.20.2".to_string(),
                    prerelease: Some("0.21.0-rc.2".to_string()),
                    downloads:  663,
                },
            );

            // A filesystem-triggered refresh re-scans the project. The fresh item has
            // no crates.io data (it is never persisted), so the refresh handler must
            // transfer the prior values rather than re-fetch from crates.io.
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ProjectRefreshed {
                    item: make_project(Some("demo"), "~/demo"),
                },
            );

            let rust_info = app
                .project_list
                .rust_info_at_path(path.as_path())
                .expect("package should remain addressable after refresh");
            assert_eq!(
                rust_info.crates_io,
                crate::project::CratesIoReleaseState::Released(crate::project::CratesIoRelease {
                    version:    "0.20.2".to_string(),
                    prerelease: Some("0.21.0-rc.2".to_string()),
                    downloads:  663,
                })
            );
        }

        #[test]
        fn member_vendored_path_receives_cargo_metadata_fields() {
            let workspace_path = test_path("~/app");
            let vendored_path = test_path("~/app/vendor/helper");
            let member = make_package_with_vendored(
                Some("member"),
                "~/app/crates/member",
                vec![super::make_vendored(Some("helper"), "~/app/vendor/helper")],
            );
            let root_item = RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                Some("app"),
                "~/app",
                vec![inline_group(vec![member])],
                None,
            )));
            let mut app = make_app(&[make_workspace_project(Some("app"), "~/app")]);
            apply_items(&mut app, &[root_item]);

            let record_id = PackageId {
                repr: "helper-id".into(),
            };
            let record = PackageRecord {
                name:          "helper".into(),
                version:       Version::new(0, 4, 0),
                edition:       "2024".into(),
                description:   ManifestDescription::Unreported,
                license:       ManifestLicense::Unreported,
                homepage:      ManifestHomepage::Unreported,
                repository:    ManifestRepository::Unreported,
                manifest_path: AbsolutePath::from(vendored_path.as_path().join("Cargo.toml")),
                targets:       vec![crate::project::TargetRecord {
                    name:              "helper".into(),
                    kinds:             vec![TargetKind::Lib],
                    required_features: vec![],
                    src_path:          AbsolutePath::from(
                        vendored_path.as_path().join("src").join("lib.rs"),
                    ),
                }],
                publish:       PublishPolicy::Never,
            };
            let mut packages = HashMap::new();
            packages.insert(record_id, record);
            let workspace_metadata = WorkspaceMetadata {
                declared_checkout_root: workspace_path,
                target_directory: test_path("~/app/target"),
                packages,
                fingerprint: fake_fingerprint(),
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            };

            app.project_list
                .apply_cargo_fields_from_workspace_metadata(&workspace_metadata);

            let cargo = &app
                .project_list
                .vendored_at_path(vendored_path.as_path())
                .expect("member-owned vendored package should receive cargo metadata")
                .cargo;
            assert!(
                cargo
                    .types()
                    .contains(&crate::project::ProjectType::Library)
            );
            assert_eq!(cargo.publish_status(), PublishStatus::NotPublishable);
        }

        #[test]
        fn git_status_suppresses_sync_for_untracked_and_ignored() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));

            let base_info = || -> (CheckoutInfo, RepoInfo) {
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::NotExtracted,
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Named(
                                "origin/main".to_string(),
                            ),
                            ahead_behind: crate::project::Comparison::Counted(
                                crate::project::AheadBehind {
                                    ahead:  2,
                                    behind: 0,
                                },
                            ),
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                )
            };

            apply_git_info(&mut app, project.path(), base_info());

            apply_git_info(&mut app, project.path(), {
                let mut info = base_info();
                info.0.status = GitStatus::Untracked;
                info
            });
            assert_eq!(app.project_list.git_sync(project.path()), "");

            apply_git_info(&mut app, project.path(), {
                let mut info = base_info();
                info.0.status = GitStatus::Ignored;
                info
            });
            assert_eq!(app.project_list.git_sync(project.path()), "");
        }

        fn repo_with_published_main() -> RepoInfo {
            RepoInfo {
                remotes:           RemoteList::Listed(vec![RemoteInfo {
                    name:         "origin".to_string(),
                    url:          RemoteFetchUrl::Normalized(
                        "https://github.com/acme/demo".to_string(),
                    ),
                    owner:        RemoteOwnerName::NotExtracted,
                    repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                    tracked_ref:  crate::project::TrackedRef::Named("origin/main".to_string()),
                    ahead_behind: crate::project::Comparison::Counted(
                        crate::project::AheadBehind {
                            ahead:  1,
                            behind: 0,
                        },
                    ),
                    kind:         RemoteKind::Clone,
                    push:         crate::project::PushState::Enabled {
                        push_url: String::new(),
                    },
                }]),
                workflows:         WorkflowPresence::Present,
                first_commit:      FirstCommit::AwaitingProbe,
                last_fetched:      None,
                default_branch:    ResolvedBranch::Named("main".to_string()),
                local_main_branch: ResolvedBranch::Named("main".to_string()),
            }
        }

        #[test]
        fn background_git_info_updates_rendered_git_status() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.scan.state.phase = ScanPhase::Complete;

            apply_bg_msg(
                &mut app,
                BackgroundMsg::RepoInfo {
                    path: project.path().to_path_buf().into(),
                    info: repo_with_published_main(),
                },
            );
            apply_bg_msg(
                &mut app,
                BackgroundMsg::CheckoutInfo {
                    path: project.path().to_path_buf().into(),
                    info: CheckoutInfo {
                        status:               GitStatus::Modified,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                },
            );
            assert_eq!(
                app.project_list.git_status_for(project.path()),
                Some(GitStatus::Modified)
            );

            apply_bg_msg(
                &mut app,
                BackgroundMsg::RepoInfo {
                    path: project.path().to_path_buf().into(),
                    info: repo_with_published_main(),
                },
            );
            apply_bg_msg(
                &mut app,
                BackgroundMsg::CheckoutInfo {
                    path: project.path().to_path_buf().into(),
                    info: CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                },
            );
            assert_eq!(
                app.project_list.git_status_for(project.path()),
                Some(GitStatus::Clean)
            );
        }

        #[test]
        fn git_sync_shows_ascii_fill_for_local_only_branch() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));

            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::Counted(AheadBehind {
                            ahead:  3,
                            behind: 0,
                        }),
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Untracked,
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Unrecognized,
                            owner:        RemoteOwnerName::NotExtracted,
                            repo:         RemoteRepositoryName::NotExtracted,
                            tracked_ref:  crate::project::TrackedRef::Untracked,
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::NotFound,
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );

            assert_eq!(app.project_list.git_sync(project.path()), NO_REMOTE_SYNC);
        }

        #[test]
        fn git_sync_shows_ascii_fill_for_branch_without_upstream() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));

            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feature/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::Counted(AheadBehind {
                            ahead:  2,
                            behind: 1,
                        }),
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Untracked,
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/natepiano/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("natepiano".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Untracked,
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );

            assert_eq!(app.project_list.git_sync(project.path()), NO_REMOTE_SYNC);
        }

        #[test]
        fn ci_pane_shows_all_runs_for_unpublished_branch_without_toggle() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.scan.state.phase = ScanPhase::Complete;
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("enh/various".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Untracked,
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/natepiano/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("natepiano".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Untracked,
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![CiRun {
                    branch: "main".to_string(),
                    ..make_ci_run(9, CiStatus::Passed)
                }],
                false,
                0,
            );

            // Unpublished branch (no upstream, not the default): the all/branch
            // toggle doesn't apply, so the pane shows every run unfiltered.
            assert!(!app.ci_toggle_available_for(project.path()));
            assert_eq!(
                app.project_list
                    .ci_runs_for_ci_pane(project.path(), &app.ci)
                    .iter()
                    .map(|run| run.branch.as_str())
                    .collect::<Vec<_>>(),
                vec!["main"]
            );

            let ci_data = panes::build_ci_data(&app);
            assert!(ci_data.mode_label.is_none());
            assert_eq!(ci_data.runs.len(), 1);
        }

        #[test]
        fn unreadable_upstream_or_default_branch_hides_parent_ci() {
            let cases = [
                (
                    HeadState::Branch("feature-x".into()),
                    TrackedRef::Unreadable,
                    ResolvedBranch::Named("main".into()),
                    CiApplicability::UnreadableEvidence,
                ),
                (
                    HeadState::Branch("feature-x".into()),
                    TrackedRef::Untracked,
                    ResolvedBranch::Unreadable,
                    CiApplicability::UnreadableEvidence,
                ),
                (
                    HeadState::Unreadable,
                    TrackedRef::Untracked,
                    ResolvedBranch::Named("main".into()),
                    CiApplicability::UnreadableEvidence,
                ),
                (
                    HeadState::Detached {
                        short_sha: "12345678".into(),
                    },
                    TrackedRef::Untracked,
                    ResolvedBranch::Named("main".into()),
                    CiApplicability::Applies,
                ),
            ];
            for (head, upstream, default_branch, expected) in cases {
                let project = make_project(Some("demo"), "~/demo");
                let mut app = make_app(std::slice::from_ref(&project));
                app.scan.state.phase = ScanPhase::Complete;
                app.project_list.set_cursor(0);
                app.sync_selected_project();
                let (mut checkout, mut repo) =
                    make_git_info(Some("https://github.com/natepiano/demo"));
                checkout.head = head;
                checkout.primary_tracked_ref = upstream;
                repo.default_branch = default_branch;
                apply_git_info(&mut app, project.path(), (checkout, repo));
                set_loaded_ci(
                    &mut app,
                    project.path(),
                    vec![CiRun {
                        branch: "feature-x".into(),
                        ..make_ci_run(57, CiStatus::Passed)
                    }],
                    false,
                    1,
                );
                assert_eq!(app.project_list.ci_applicability(project.path()), expected);
                let status = app
                    .project_list
                    .ci_status_using_lookup(project.path(), &app.ci.status_lookup());
                app.ensure_detail_cached();
                let PackageContent::Selected(package_data) = app.panes.package.content() else {
                    panic!("package content");
                };
                let display = package_data.ci_display;
                match expected {
                    CiApplicability::UnreadableEvidence => {
                        assert!(status.is_none());
                        assert!(
                            !app.project_list
                                .ci_toggle_available_for_inner(project.path())
                        );
                        assert_eq!(display, CiDisplay::Unreadable);
                    },
                    CiApplicability::Applies => {
                        assert!(status.is_some());
                        assert!(matches!(display, CiDisplay::Runs { .. }));
                    },
                    CiApplicability::Unpublished => {
                        panic!("fixture expects confirmed or unreadable evidence")
                    },
                }
            }
        }

        #[test]
        fn package_details_show_unpublished_branch_for_ci_when_branch_has_no_upstream() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.scan.state.phase = ScanPhase::Complete;
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("enh/various".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Untracked,
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/natepiano/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("natepiano".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Untracked,
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![CiRun {
                    branch: "main".to_string(),
                    ..make_ci_run(57, CiStatus::Passed)
                }],
                false,
                1,
            );
            app.ensure_detail_cached();

            let PackageContent::Selected(package_data) = app.panes.package.content() else {
                panic!("package pane should have rendered test content");
            };
            let display = package_data.ci_display;

            assert_eq!(display, crate::tui::state::CiDisplay::UnpublishedBranch);
        }

        #[test]
        fn git_main_shows_synced_for_non_main_branch_in_sync_with_main() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));

            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("feat/demo".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::Counted(AheadBehind {
                            ahead:  0,
                            behind: 0,
                        }),
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::NotExtracted,
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Named(
                                "origin/main".to_string(),
                            ),
                            ahead_behind: crate::project::Comparison::Counted(
                                crate::project::AheadBehind {
                                    ahead:  0,
                                    behind: 0,
                                },
                            ),
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );

            assert_eq!(app.project_list.git_main(project.path()), IN_SYNC);
        }

        #[test]
        fn git_first_commit_arriving_before_git_info_is_preserved() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            apply_bg_msg(
                &mut app,
                BackgroundMsg::GitFirstCommit {
                    path:         test_path("~/demo"),
                    first_commit: CommitDate::At("2026-03-12T21:18:54-04:00".to_string()),
                },
            );
            let (checkout, repo) = make_git_info(Some("https://github.com/natepiano/demo"));
            apply_bg_msg(
                &mut app,
                BackgroundMsg::RepoInfo {
                    path: test_path("~/demo"),
                    info: repo,
                },
            );
            apply_bg_msg(
                &mut app,
                BackgroundMsg::CheckoutInfo {
                    path: test_path("~/demo"),
                    info: checkout,
                },
            );

            app.ensure_detail_cached();

            assert_eq!(
                app.project_list
                    .repo_info_for(test_path("~/demo").as_path())
                    .map(|repo| &repo.first_commit),
                Some(&crate::project::FirstCommit::Probed(
                    crate::project::CommitDate::At("2026-03-12T21:18:54-04:00".into())
                ))
            );
            assert!(
                app.panes.git.content().is_some_and(|g| matches!(
                    g.inception,
                    crate::project::FirstCommit::Probed(crate::project::CommitDate::At(_))
                )),
                "detail panel should show Incept once git info arrives"
            );
        }

        #[test]
        fn git_info_invalidates_selected_git_pane_cache() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            assert_eq!(
                app.panes
                    .git
                    .content()
                    .and_then(|data| data.remotes.listed().first())
                    .and_then(|row| row.full_url.as_deref()),
                None
            );

            apply_git_info(
                &mut app,
                test_path("~/demo").as_path(),
                make_git_info(Some("https://github.com/natepiano/demo")),
            );
            app.ensure_detail_cached();

            assert_eq!(
                app.panes
                    .git
                    .content()
                    .and_then(|data| data.remotes.listed().first())
                    .and_then(|row| row.full_url.as_deref()),
                Some("https://github.com/natepiano/demo")
            );
        }

        #[test]
        fn ensure_detail_cached_short_circuits_when_nothing_changed() {
            let project_a = make_project(Some("alpha"), "~/alpha");
            let project_b = make_project(Some("beta"), "~/beta");
            let mut app = make_app(&[project_a, project_b]);
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            // Seed the cache.
            app.ensure_detail_cached();
            let after_seed = app.panes.pane_data.detail_build_count();
            assert!(after_seed >= 1, "first call must build");

            // Unchanged selection and generation — must NOT rebuild.
            app.ensure_detail_cached();
            app.ensure_detail_cached();
            assert_eq!(
                app.panes.pane_data.detail_build_count(),
                after_seed,
                "idle frames must not rebuild the detail set"
            );

            // Bumping the data generation invalidates the stamp → must rebuild.
            app.scan.bump_generation();
            app.ensure_detail_cached();
            let after_generation_bump = app.panes.pane_data.detail_build_count();
            assert_eq!(
                after_generation_bump,
                after_seed + 1,
                "generation bump must trigger exactly one rebuild"
            );

            // Changing the selected row invalidates the stamp → must rebuild.
            app.project_list.set_cursor(1);
            app.sync_selected_project();
            app.ensure_detail_cached();
            assert_eq!(
                app.panes.pane_data.detail_build_count(),
                after_generation_bump + 1,
                "selection change must trigger exactly one rebuild"
            );

            // Same selection, same generation, twice more — still no rebuild.
            app.ensure_detail_cached();
            app.ensure_detail_cached();
            assert_eq!(
                app.panes.pane_data.detail_build_count(),
                after_generation_bump + 1,
                "further idle frames must not rebuild"
            );
        }

        #[test]
        fn worktree_summary_or_compute_caches_until_tree_mutation() {
            // Two distinct call sites for the *same* group root must hit the
            // cache on the second call — the closure must not run twice.
            let mut app = make_app(&[make_project(Some("demo"), "~/demo")]);
            let group_root = test_path("~/demo");
            let counter = std::sync::atomic::AtomicUsize::new(0);

            let _ = app
                .panes
                .git
                .worktree_summary_or_compute(group_root.as_path(), || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Vec::new()
                });
            let _ = app
                .panes
                .git
                .worktree_summary_or_compute(group_root.as_path(), || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Vec::new()
                });
            assert_eq!(
                counter.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "second lookup must hit the cache, not recompute"
            );

            // A `TreeMutation` guard going out of scope must invalidate the
            // cache via its `Drop` impl, regardless of whether any actual
            // mutation methods were called. This is the type-level guarantee
            // the guard exists to provide.
            {
                let _guard = app.mutate_tree();
                // Drop here.
            }

            let _ = app
                .panes
                .git
                .worktree_summary_or_compute(group_root.as_path(), || {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Vec::new()
                });
            assert_eq!(
                counter.load(std::sync::atomic::Ordering::SeqCst),
                2,
                "after TreeMutation drops, the next lookup must recompute"
            );
        }

        #[test]
        fn background_message_for_unselected_path_does_not_invalidate_detail() {
            let project_a = make_project(Some("alpha"), "~/alpha");
            let project_b = make_project(Some("beta"), "~/beta");
            let mut app = make_app(&[project_a, project_b]);
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();
            let baseline = app.panes.pane_data.detail_build_count();

            // A disk-usage message for a *different* project must not bump the
            // detail-cache key. Watchers fire dozens of these per second; if they
            // each invalidate, the cache reduces to a no-op (the original
            // regression).
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  test_path("~/beta"),
                    bytes: 1024,
                },
            );
            app.ensure_detail_cached();
            assert_eq!(
                app.panes.pane_data.detail_build_count(),
                baseline,
                "unrelated background messages must not invalidate the detail cache"
            );

            // A message for the *selected* path must still invalidate.
            apply_bg_msg(
                &mut app,
                BackgroundMsg::DiskUsage {
                    path:  test_path("~/alpha"),
                    bytes: 2048,
                },
            );
            app.ensure_detail_cached();
            assert_eq!(
                app.panes.pane_data.detail_build_count(),
                baseline + 1,
                "messages affecting the selected path must rebuild exactly once"
            );
        }

        #[test]
        fn lint_rollups_distinguish_root_from_primary_worktree() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            app.project_list
                .lint_at_path_mut(&test_path("~/ws"))
                .unwrap()
                .set_status(LintStatus::Passed(parse_ts("2026-03-30T14:22:18-05:00")));
            app.project_list
                .lint_at_path_mut(&test_path("~/ws_feat"))
                .unwrap()
                .set_status(LintStatus::Failed(parse_ts("2026-03-30T15:22:18-05:00")));

            let root_status = app.project_list.first().unwrap().lint_rollup_status();
            assert!(matches!(root_status, LintStatus::Failed(_)));

            let RootItem::Worktrees(g) = &app.project_list.first().unwrap().root_item else {
                panic!("expected Worktrees");
            };
            assert!(matches!(
                g.lint_status_for_worktree(0),
                LintStatus::Passed(_)
            ));
            assert!(matches!(
                g.lint_status_for_worktree(1),
                LintStatus::Failed(_)
            ));
        }

        #[test]
        fn lint_rollup_prefers_running_root_over_member_history() {
            let root = make_workspace_with_members(
                None,
                "~/ws",
                vec![inline_group(vec![make_member(Some("a"), "~/ws/a")])],
            );

            let mut app = make_app(&[make_workspace_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            app.project_list
                .lint_at_path_mut(&test_path("~/ws"))
                .unwrap()
                .set_status(LintStatus::Running(
                    parse_ts("2026-03-30T16:22:18-05:00"),
                    LintRunPhase::Executing,
                ));

            let root_status = app.project_list.first().unwrap().lint_rollup_status();
            assert!(matches!(root_status, LintStatus::Running(..)));
        }

        #[test]
        fn lint_rollup_prefers_running_worktree_over_failed_root_history() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            app.project_list
                .lint_at_path_mut(&test_path("~/ws"))
                .unwrap()
                .set_status(LintStatus::Failed(parse_ts("2026-03-30T15:22:18-05:00")));
            app.project_list
                .lint_at_path_mut(&test_path("~/ws_feat"))
                .unwrap()
                .set_status(LintStatus::Running(
                    parse_ts("2026-03-30T16:22:18-05:00"),
                    LintRunPhase::Executing,
                ));

            let root_status = app.project_list.first().unwrap().lint_rollup_status();
            assert!(matches!(root_status, LintStatus::Running(..)));

            let RootItem::Worktrees(g) = &app.project_list.first().unwrap().root_item else {
                panic!("expected Worktrees");
            };
            assert!(matches!(
                g.lint_status_for_worktree(1),
                LintStatus::Running(..)
            ));
        }

        #[test]
        fn worktree_group_detail_lint_rollup_ignores_deleted_worktrees() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            let primary_path = test_path("~/ws");
            let linked_path = test_path("~/ws_feat");
            (app.project_list
                .at_path_mut(linked_path.as_path())
                .expect_found("linked worktree should exist"))
            .visibility = Deleted;

            let make_lint_run = |run_id: &str, status| LintRun {
                run_id: run_id.to_string(),
                started_at: "2026-03-30T16:12:18-05:00".to_string(),
                finished_at: LintRunFinishTime::Recorded("2026-03-30T16:13:18-05:00".to_string()),
                duration_ms: LintRunDuration::MeasuredMilliseconds(60_000),
                status,
                commands: Vec::new(),
                archive_bytes: 0,
            };
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_runs(vec![make_lint_run("primary", LintRunStatus::Passed)]);
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_status(LintStatus::Passed(parse_ts("2026-03-30T14:22:18-05:00")));
            app.project_list
                .lint_at_path_mut(&linked_path)
                .unwrap()
                .set_runs(vec![make_lint_run("linked", LintRunStatus::Failed)]);
            app.project_list
                .lint_at_path_mut(&linked_path)
                .unwrap()
                .set_status(LintStatus::Failed(parse_ts("2026-03-30T15:22:18-05:00")));

            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            let display = package.lint_display.clone();
            assert!(
                matches!(
                    display,
                    crate::tui::state::LintDisplay::Runs {
                        count:  1,
                        status: LintStatus::Passed(_),
                    }
                ),
                "{display:?}"
            );
        }

        #[test]
        fn worktree_group_lints_pane_aggregates_every_checkout_newest_first() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            let primary_path = test_path("~/ws");
            let linked_path = test_path("~/ws_feat");

            let run = |run_id: &str, started_at: &str| LintRun {
                run_id:        run_id.to_string(),
                started_at:    started_at.to_string(),
                finished_at:   LintRunFinishTime::NotRecorded,
                duration_ms:   LintRunDuration::NotRecorded,
                status:        LintRunStatus::Passed,
                commands:      Vec::new(),
                archive_bytes: 0,
            };
            // Primary has one (older) run; the linked checkout has two newer ones.
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_runs(vec![run("primary-1", "2026-03-30T10:00:00-04:00")]);
            app.project_list
                .lint_at_path_mut(&linked_path)
                .unwrap()
                .set_runs(vec![
                    run("linked-2", "2026-03-30T12:00:00-04:00"),
                    run("linked-1", "2026-03-30T11:00:00-04:00"),
                ]);

            // Select the group parent (header) row.
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            let data = panes::build_lints_data(&app);

            // Every checkout's runs are merged, newest-first across checkouts.
            let ids: Vec<&str> = data.runs.iter().map(|r| r.run_id.as_str()).collect();
            assert_eq!(ids, vec!["linked-2", "linked-1", "primary-1"]);

            // Both checkouts are owners; each run resolves to the checkout it came
            // from, so its logs open against the right cache directory.
            assert_eq!(data.owner_paths.len(), 2);
            assert_eq!(data.owner_path_for_run(0), Some(&linked_path));
            assert_eq!(data.owner_path_for_run(1), Some(&linked_path));
            assert_eq!(data.owner_path_for_run(2), Some(&primary_path));
        }

        #[test]
        fn worktree_group_lints_pane_reindexes_when_a_new_run_lands() {
            // The owner index is not maintained incrementally — every new run bumps
            // the generation, which invalidates the detail cache and rebuilds the
            // whole merged list. This test drives that real refresh chain and
            // checks the rebuilt list re-sorts and the owner index follows.
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            let primary_path = test_path("~/ws");
            let linked_path = test_path("~/ws_feat");

            let run = |run_id: &str, started_at: &str| LintRun {
                run_id:        run_id.to_string(),
                started_at:    started_at.to_string(),
                finished_at:   LintRunFinishTime::NotRecorded,
                duration_ms:   LintRunDuration::NotRecorded,
                status:        LintRunStatus::Passed,
                commands:      Vec::new(),
                archive_bytes: 0,
            };
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_runs(vec![run("primary-1", "2026-03-30T10:00:00-04:00")]);
            app.project_list
                .lint_at_path_mut(&linked_path)
                .unwrap()
                .set_runs(vec![run("linked-1", "2026-03-30T11:00:00-04:00")]);

            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let before: Vec<&str> = app
                .lint
                .content()
                .unwrap()
                .runs
                .iter()
                .map(|r| r.run_id.as_str())
                .collect();
            assert_eq!(before, vec!["linked-1", "primary-1"]);

            // A newer run lands on the primary checkout (the loader replaces the
            // whole history per path). Bumping the generation invalidates the cache.
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_runs(vec![
                    run("primary-2", "2026-03-30T12:00:00-04:00"),
                    run("primary-1", "2026-03-30T10:00:00-04:00"),
                ]);
            app.scan.bump_generation();
            app.ensure_detail_cached();

            let data = app.lint.content().unwrap();
            let ids: Vec<&str> = data.runs.iter().map(|r| r.run_id.as_str()).collect();
            // Rebuilt newest-first, and the owner index realigns with the new order.
            assert_eq!(ids, vec!["primary-2", "linked-1", "primary-1"]);
            assert_eq!(data.owner_path_for_run(0), Some(&primary_path));
            assert_eq!(data.owner_path_for_run(1), Some(&linked_path));
            assert_eq!(data.owner_path_for_run(2), Some(&primary_path));
        }

        #[test]
        fn clear_history_on_group_parent_clears_every_checkout() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            let primary_path = test_path("~/ws");
            let linked_path = test_path("~/ws_feat");

            let run = |run_id: &str, started_at: &str| LintRun {
                run_id:        run_id.to_string(),
                started_at:    started_at.to_string(),
                finished_at:   LintRunFinishTime::NotRecorded,
                duration_ms:   LintRunDuration::NotRecorded,
                status:        LintRunStatus::Passed,
                commands:      Vec::new(),
                archive_bytes: 0,
            };
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_runs(vec![run("primary-1", "2026-03-30T10:00:00-04:00")]);
            app.project_list
                .lint_at_path_mut(&linked_path)
                .unwrap()
                .set_runs(vec![run("linked-1", "2026-03-30T11:00:00-04:00")]);

            // Select the group parent (header) row, where the pane aggregates every
            // checkout's history.
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            panes::dispatch_lints_action(LintsAction::ClearHistory, &mut app);

            // Both checkouts' histories are gone — not just the primary's — so the
            // rebuilt aggregate is empty instead of re-showing the linked runs.
            assert_eq!(
                app.project_list
                    .lint_at_path_mut(&primary_path)
                    .unwrap()
                    .runs(),
                []
            );
            assert_eq!(
                app.project_list
                    .lint_at_path_mut(&linked_path)
                    .unwrap()
                    .runs(),
                []
            );
            assert_eq!(panes::build_lints_data(&app).runs, [] as [LintRun; 0]);
        }

        #[test]
        fn clear_history_toasts_run_count_and_freed_bytes_across_group() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            let primary_path = test_path("~/ws");
            let linked_path = test_path("~/ws_feat");

            let run = |run_id: &str, started_at: &str, archive_bytes: u64| LintRun {
                run_id: run_id.to_string(),
                started_at: started_at.to_string(),
                finished_at: LintRunFinishTime::NotRecorded,
                duration_ms: LintRunDuration::NotRecorded,
                status: LintRunStatus::Passed,
                commands: Vec::new(),
                archive_bytes,
            };
            // Two runs on the primary checkout, one on the linked checkout: three runs
            // totalling 3072 bytes (3.0 KiB) across the aggregate.
            app.project_list
                .lint_at_path_mut(&primary_path)
                .unwrap()
                .set_runs(vec![
                    run("primary-2", "2026-03-30T12:00:00-04:00", 1024),
                    run("primary-1", "2026-03-30T10:00:00-04:00", 1024),
                ]);
            app.project_list
                .lint_at_path_mut(&linked_path)
                .unwrap()
                .set_runs(vec![run("linked-1", "2026-03-30T11:00:00-04:00", 1024)]);

            app.project_list.set_cursor(0);
            app.sync_selected_project();

            panes::dispatch_lints_action(LintsAction::ClearHistory, &mut app);

            let toast = app
                .framework
                .toasts
                .active()
                .last()
                .expect("clearing lint history emits a toast");
            assert_eq!(toast.title(), "Lint history cleared");
            assert_eq!(toast.body_text(), "3 runs, 3.0 KiB freed");
        }

        #[test]
        fn clear_ci_cache_toasts_removed_run_count() {
            // Point the app cache root at a tempdir so the real on-disk CI cache is
            // untouched and `remove_dir_all` lands on the success branch (where the
            // run count is reported).
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.cache.root = tmp.path().to_string_lossy().into_owned();
            config::set_active_config(&cargo_port_config);

            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            apply_git_info(
                &mut app,
                project.path(),
                (
                    CheckoutInfo {
                        status:               GitStatus::Clean,
                        head:                 HeadState::Branch("main".to_string()),
                        last_commit:          CommitDate::NoCommits,
                        ahead_behind_local:   Comparison::NotCompared,
                        ahead_behind_primary: Comparison::NotCompared,
                        primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
                        bisect:               CheckoutBisect::Inactive,
                    },
                    RepoInfo {
                        remotes:           RemoteList::Listed(vec![RemoteInfo {
                            name:         "origin".to_string(),
                            url:          RemoteFetchUrl::Normalized(
                                "https://github.com/acme/demo".to_string(),
                            ),
                            owner:        RemoteOwnerName::Extracted("acme".to_string()),
                            repo:         RemoteRepositoryName::Extracted("demo".to_string()),
                            tracked_ref:  crate::project::TrackedRef::Named(
                                "origin/main".to_string(),
                            ),
                            ahead_behind: crate::project::Comparison::NotCompared,
                            kind:         RemoteKind::Clone,
                            push:         crate::project::PushState::Enabled {
                                push_url: String::new(),
                            },
                        }]),
                        workflows:         WorkflowPresence::Present,
                        first_commit:      FirstCommit::AwaitingProbe,
                        last_fetched:      None,
                        default_branch:    ResolvedBranch::Named("main".to_string()),
                        local_main_branch: ResolvedBranch::Named("main".to_string()),
                    },
                ),
            );
            set_loaded_ci(
                &mut app,
                project.path(),
                vec![
                    make_ci_run(9, CiStatus::Passed),
                    make_ci_run(8, CiStatus::Failed),
                ],
                false,
                2,
            );
            // The repo's cache dir must exist for the clear to reach the success path.
            std::fs::create_dir_all(scan::ci_cache_dir_pub("acme", "demo").as_path())
                .expect("create CI cache directory");

            app.project_list.set_cursor(0);
            app.sync_selected_project();

            panes::dispatch_ci_runs_action(CiRunsAction::ClearCache, &mut app);

            let toast = app
                .framework
                .toasts
                .active()
                .last()
                .expect("clearing CI cache emits a toast");
            assert_eq!(toast.title(), "CI cache cleared");
            assert_eq!(toast.body_text(), "acme/demo: 2 runs");

            config::set_active_config(&CargoPortConfig::default());
        }

        #[test]
        fn worktree_group_detail_lint_rollup_rebuilds_when_linked_worktree_finishes() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            app.project_list.set_cursor(0);
            app.sync_selected_project();

            let linked_path = test_path("~/ws_feat");
            let linked_lints = app.project_list.lint_at_path_mut(&linked_path).unwrap();
            linked_lints.set_runs(vec![LintRun {
                run_id:        "previous".to_string(),
                started_at:    "2026-03-30T16:12:18-05:00".to_string(),
                finished_at:   LintRunFinishTime::Recorded("2026-03-30T16:13:18-05:00".to_string()),
                duration_ms:   LintRunDuration::MeasuredMilliseconds(60_000),
                status:        LintRunStatus::Passed,
                commands:      Vec::new(),
                archive_bytes: 0,
            }]);
            linked_lints.set_status(LintStatus::Running(
                parse_ts("2026-03-30T16:22:18-05:00"),
                LintRunPhase::Executing,
            ));
            app.scan.bump_generation();
            app.ensure_detail_cached();
            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            let running_display = package.lint_display.clone();
            assert!(
                matches!(
                    running_display,
                    crate::tui::state::LintDisplay::Runs {
                        status: LintStatus::Running(..),
                        ..
                    }
                ),
                "{running_display:?}"
            );

            apply_bg_msg(
                &mut app,
                BackgroundMsg::LintStatus {
                    path:   linked_path,
                    status: LintStatus::Passed(parse_ts("2026-03-30T16:23:18-05:00")),
                    origin: LintRunOrigin::Normal,
                },
            );
            app.ensure_detail_cached();
            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            let finished_display = package.lint_display.clone();

            assert!(
                !matches!(
                    finished_display,
                    crate::tui::state::LintDisplay::Runs {
                        status: LintStatus::Running(..),
                        ..
                    }
                ),
                "{finished_display:?}"
            );
        }

        // ── CI fetch pipeline tests ───────────────────────────────────────────

        #[test]
        fn sync_does_not_mark_exhausted_when_no_new_runs() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let path = project.path().display().to_string();

            set_loaded_ci(
                &mut app,
                project.path(),
                vec![make_ci_run(5, CiStatus::Passed)],
                false,
                10,
            );

            // Sync returns the same run — no new runs found.
            app.handle_ci_fetch_complete(
                &path,
                CiFetchResult::Loaded {
                    runs:         vec![make_ci_run(5, CiStatus::Passed)],
                    github_total: 10,
                },
                CiFetchKind::Sync,
            );

            let state = loaded_ci(&app, project.path());
            assert_eq!(
                state.ci_pagination,
                CiPagination::HasMore,
                "Sync should not mark exhausted when no new runs found"
            );
        }

        #[test]
        fn fetch_older_marks_exhausted_when_no_new_runs() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let path = project.path().display().to_string();

            set_loaded_ci(
                &mut app,
                project.path(),
                vec![make_ci_run(5, CiStatus::Passed)],
                false,
                10,
            );

            // `CiFetchKind::Older` returns the same run — no new runs found.
            app.handle_ci_fetch_complete(
                &path,
                CiFetchResult::Loaded {
                    runs:         vec![make_ci_run(5, CiStatus::Passed)],
                    github_total: 10,
                },
                CiFetchKind::Older,
            );

            let state = loaded_ci(&app, project.path());
            assert_eq!(
                state.ci_pagination,
                CiPagination::Exhausted,
                "CiFetchKind::Older should mark exhausted when no new runs found"
            );
        }

        #[test]
        fn cache_only_preserves_github_total() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let path = project.path().display().to_string();

            set_loaded_ci(
                &mut app,
                project.path(),
                vec![make_ci_run(5, CiStatus::Passed)],
                false,
                57,
            );

            // CacheOnly (network failed) should preserve the previous github_total.
            app.handle_ci_fetch_complete(
                &path,
                CiFetchResult::CacheOnly(vec![make_ci_run(5, CiStatus::Passed)]),
                CiFetchKind::Sync,
            );

            let state = loaded_ci(&app, project.path());
            assert_eq!(
                state.github_total,
                crate::project::GithubRunCount::Known(57),
                "CacheOnly should preserve previous github_total"
            );
        }

        #[test]
        fn sync_clears_exhaustion_when_new_runs_found() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let path = project.path().display().to_string();

            set_loaded_ci(
                &mut app,
                project.path(),
                vec![make_ci_run(5, CiStatus::Passed)],
                true,
                10,
            );

            // Sync finds a new run — should clear exhaustion.
            app.handle_ci_fetch_complete(
                &path,
                CiFetchResult::Loaded {
                    runs:         vec![
                        make_ci_run(6, CiStatus::Passed),
                        make_ci_run(5, CiStatus::Passed),
                    ],
                    github_total: 11,
                },
                CiFetchKind::Sync,
            );

            let state = loaded_ci(&app, project.path());
            assert_eq!(
                state.ci_pagination,
                CiPagination::HasMore,
                "Sync should clear exhaustion when new runs found"
            );
            assert_eq!(state.runs.len(), 2);
        }

        #[test]
        fn fetch_more_uses_sync_when_no_cached_runs() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            apply_git_info(
                &mut app,
                project.path(),
                make_git_info(Some("https://github.com/natepiano/demo")),
            );

            // Empty CI state — no cached runs.
            set_loaded_ci(&mut app, project.path(), Vec::new(), false, 57);

            app.project_list
                .select_project_in_tree(project.path(), false);

            panes::handle_ci_runs_key(
                &mut app,
                &crossterm::event::KeyEvent::new(
                    KeyCode::Char('f'),
                    crossterm::event::KeyModifiers::NONE,
                ),
            );

            let fetch = app
                .inflight
                .pending_ci_fetch_ref()
                .expect("fetch should be set");
            assert!(
                matches!(fetch.ci_fetch_kind, CiFetchKind::Sync),
                "should use Sync when no cached runs exist"
            );
        }

        // ── Cargo metadata phase + arrival handling ─────────────────────────

        fn fake_fingerprint() -> ManifestFingerprint {
            // The handler's accept path does not read the fingerprint: the
            // metadata worker checks for manifest drift before it sends.
            ManifestFingerprint {
                manifest:       FileStamp {
                    content_hash: [0_u8; 32],
                },
                lockfile:       None,
                rust_toolchain: None,
                configs:        BTreeMap::new(),
            }
        }

        fn fake_metadata(workspace_root: &AbsolutePath) -> WorkspaceMetadata {
            WorkspaceMetadata {
                declared_checkout_root:   workspace_root.clone(),
                target_directory:         AbsolutePath::from(
                    workspace_root.as_path().join("target"),
                ),
                packages:                 HashMap::new(),
                fingerprint:              fake_fingerprint(),
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            }
        }

        fn complete_metadata(app: &mut App, workspace_root: &AbsolutePath) {
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store lock")
                .next_generation(workspace_root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation,
                result: Ok(fake_metadata(workspace_root)),
            });
        }

        fn lint_toast_running_items(app: &App) -> Vec<String> {
            app.framework
                .toasts
                .active_now()
                .iter()
                .find(|toast| toast.title() == "Lints")
                .map_or_default(|toast| {
                    toast
                        .tracked_items()
                        .iter()
                        .filter(|item| {
                            matches!(item.lifecycle, tui_pane::TrackedItemLifecycle::Running)
                        })
                        .map(|item| item.label.clone())
                        .collect::<Vec<_>>()
                })
        }

        #[test]
        fn initialize_startup_phase_seeds_metadata_expected() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let project_b = make_project(Some("b"), "~/never-real/b");
            let mut app = make_app(&[project_a.clone(), project_b.clone()]);
            app.scan.state.phase = ScanPhase::Complete;

            app.initialize_startup_phase_tracker();

            let expected = app
                .startup
                .metadata
                .expected
                .keys()
                .expect("metadata expected set is seeded at startup");
            assert_eq!(
                expected.len(),
                2,
                "one expected entry per Rust leaf, matching crate::tui::app::startup::initial_metadata_roots"
            );
            assert!(expected.contains(project_a.path()));
            assert!(expected.contains(project_b.path()));
        }

        /// Happy path: a successful arrival at the current generation inserts
        /// the metadata into the store and advances `metadata.seen`.
        #[test]
        fn successful_metadata_arrival_advances_phase() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store lock")
                .next_generation(&workspace_root);

            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation,
                result: Ok(fake_metadata(&workspace_root)),
            });

            assert!(
                app.startup.metadata.seen.contains(&workspace_root),
                "metadata.seen records the arrived workspace"
            );
            assert!(
                matches!(
                    app.scan
                        .metadata_store_handle()
                        .lock()
                        .expect("store lock")
                        .get(&workspace_root),
                    CachedWorkspaceMetadata::Cached(_)
                ),
                "successful metadata was upserted into the store"
            );
            assert!(
                app.startup.metadata.complete_at().is_some(),
                "with only one expected root, the phase completes on arrival"
            );
        }

        #[test]
        fn matching_metadata_arrival_makes_clean_confirmation_ready() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));

            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            app.open_verifying_clean_confirmation_for_test(workspace_root.clone());
            complete_metadata(&mut app, &workspace_root);

            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    action: ConfirmAction::Clean(primary),
                    readiness: ConfirmationReadiness::Ready,
                } if primary == &workspace_root
            ));
        }

        #[test]
        fn matching_metadata_arrival_makes_clean_group_confirmation_ready() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            let primary = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            let linked = AbsolutePath::from("/tmp/cargo-port-clean-group-linked");
            app.open_verifying_confirmation_for_test(
                ConfirmAction::CleanGroup {
                    primary: primary.clone(),
                    linked:  vec![linked.clone()],
                },
                primary.clone(),
            );

            complete_metadata(&mut app, &primary);

            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    action: ConfirmAction::CleanGroup {
                        primary: action_primary,
                        linked: action_linked,
                    },
                    readiness: ConfirmationReadiness::Ready,
                } if action_primary == &primary && action_linked == &vec![linked]
            ));
        }

        #[test]
        fn matching_metadata_arrival_cannot_ready_an_unrelated_action() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            app.open_verifying_confirmation_for_test(
                ConfirmAction::PauseAllLints,
                workspace_root.clone(),
            );

            complete_metadata(&mut app, &workspace_root);

            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    action: ConfirmAction::PauseAllLints,
                    readiness: ConfirmationReadiness::VerifyingCleanMetadata(primary),
                } if primary == &workspace_root
            ));
        }

        #[test]
        fn metadata_arrivals_cannot_mutate_another_confirmation() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            let other_workspace = AbsolutePath::from("/tmp/cargo-port-other-workspace");

            let mut app = make_app(std::slice::from_ref(&project_a));
            app.open_verifying_clean_confirmation_for_test(workspace_root.clone());
            let stale_generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store lock")
                .next_generation(&workspace_root);
            let _current_generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store lock")
                .next_generation(&workspace_root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation:     stale_generation,
                result:         Ok(fake_metadata(&workspace_root)),
            });
            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    readiness: ConfirmationReadiness::VerifyingCleanMetadata(primary),
                    ..
                } if primary == &workspace_root
            ));

            complete_metadata(&mut app, &other_workspace);
            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    readiness: ConfirmationReadiness::VerifyingCleanMetadata(primary),
                    ..
                } if primary == &workspace_root
            ));

            app.dismiss_confirmation();
            complete_metadata(&mut app, &workspace_root);
            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Closed
            ));

            app.open_verifying_clean_confirmation_for_test(workspace_root.clone());
            app.open_ready_confirmation_for_test(ConfirmAction::PauseAllLints);
            complete_metadata(&mut app, &workspace_root);
            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    action:    ConfirmAction::PauseAllLints,
                    readiness: ConfirmationReadiness::Ready,
                }
            ));
        }

        /// Race guard: an arrival stamped with a generation older than the
        /// current one is dropped. `metadata.seen` must not advance and the
        /// store must not upsert.
        #[test]
        fn stale_generation_metadata_arrival_is_dropped() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            let store = app.scan.metadata_store_handle();
            let stale_gen = store
                .lock()
                .expect("store")
                .next_generation(&workspace_root);
            // A later dispatch bumps the generation; the stale arrival below
            // should be rejected.
            let _ = store
                .lock()
                .expect("store")
                .next_generation(&workspace_root);

            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation:     stale_gen,
                result:         Ok(fake_metadata(&workspace_root)),
            });

            assert!(
                !app.startup.metadata.seen.contains(&workspace_root),
                "stale-generation arrival does not advance metadata.seen"
            );
            assert!(
                matches!(
                    app.scan
                        .metadata_store_handle()
                        .lock()
                        .expect("store")
                        .get(&workspace_root),
                    CachedWorkspaceMetadata::NotCached
                ),
                "stale-generation arrival does not upsert"
            );
        }

        fn orphan_manifest_fixture() -> TempDir {
            let scratch = tempfile::tempdir().expect("orphan manifest root");
            std::fs::create_dir(scratch.path().join("src")).expect("source directory");
            std::fs::write(scratch.path().join("src/lib.rs"), "pub fn demo() {}\n")
                .expect("source file");
            std::fs::write(
                scratch.path().join("Cargo.toml"),
                "[package]\nname = \"orphan\"\nversion.workspace = true\nedition = \"2024\"\n",
            )
            .expect("orphan manifest");
            scratch
        }

        fn orphan_manifest_failure(path: &Path) -> String {
            let error = cargo_metadata::MetadataCommand::new()
                .manifest_path(path.join("Cargo.toml"))
                .no_deps()
                .other_options(vec!["--offline".into()])
                .exec()
                .expect_err("Cargo rejects workspace inheritance");
            match CargoMetadataError::from(error) {
                CargoMetadataError::ManifestRejected { first_line } => first_line,
                other => panic!("expected rejected manifest, got {other:?}"),
            }
        }

        #[test]
        fn manifest_metadata_apply_reads_no_fingerprint() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "discovered orphan");
            let root = project.path().clone();
            let mut app = make_app(&[project]);
            FINGERPRINT_CAPTURES.with(|captures| captures.set(0));

            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected {
                    first_line: "error: orphaned workspace member".into(),
                }),
            );
            deliver_manifest_metadata(&mut app, &root, Ok(fake_metadata(&root)));

            assert_eq!(
                FINGERPRINT_CAPTURES.with(std::cell::Cell::get),
                0,
                "the apply on the frame reads no manifest input from the disk"
            );
            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::Available
            );
        }

        fn deliver_manifest_metadata(
            app: &mut App,
            workspace_root: &AbsolutePath,
            result: Result<WorkspaceMetadata, CargoMetadataError>,
        ) {
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .next_generation(workspace_root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation,
                result,
            });
        }

        fn manifest_row_text(app: &mut App) -> String {
            app.ensure_visible_rows_cached();
            app.ensure_fit_widths_cached();
            let holder = super::TestRenderCtxHolder {
                ci_status_lookup: app.ci.status_lookup(),
            };
            let ctx = super::build_project_list_render_ctx_for_test(app, &holder);
            let items = crate::tui::panes::render_tree_items(
                &ctx,
                &app.panes.project_list,
                &app.panes.project_list.viewport,
                &app.project_list.cached_fit_widths,
            );
            let area = ratatui::layout::Rect::new(0, 0, 320, 8);
            let mut buffer = ratatui::buffer::Buffer::empty(area);
            ratatui::widgets::Widget::render(ratatui::widgets::List::new(items), area, &mut buffer);
            buffer
                .content
                .iter()
                .map(ratatui::buffer::Cell::symbol)
                .collect()
        }

        #[test]
        fn orphan_manifest_metadata_error_is_on_its_row_without_toast() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "discovered orphan");
            let root = project.path().clone();
            let error = orphan_manifest_failure(scratch.path());
            let mut app = make_app(&[project]);
            let toasts_before = app.framework.toasts.active_now().len();
            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected {
                    first_line: error.clone(),
                }),
            );

            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::Failed {
                    first_error_line: error,
                }
            );
            let rendered = manifest_row_text(&mut app);
            assert!(
                rendered.contains(" !"),
                "manifest error must be on its row: {rendered}"
            );
            assert_eq!(
                rendered.matches(" !").count(),
                1,
                "one diagnostic on the project row"
            );
            assert_eq!(
                app.framework.toasts.active_now().len(),
                toasts_before,
                "no error toast"
            );
            assert!(
                app.startup.metadata.seen.contains(&root),
                "failure completes metadata accounting"
            );
        }

        #[test]
        fn metadata_io_failure_keeps_toast_without_row_error() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "discovered project");
            let root = project.path().clone();
            let mut app = make_app(&[project]);
            for message in [
                "failed to start cargo metadata: permission denied",
                "`cargo metadata` exited with an error: error: toolchain is not installed",
            ] {
                let toasts_before = app.framework.toasts.active_now().len();
                deliver_manifest_metadata(
                    &mut app,
                    &root,
                    Err(CargoMetadataError::Other(message.into())),
                );
                assert_eq!(
                    app.framework.toasts.active_now().len(),
                    toasts_before + 1,
                    "operational failure retains its error toast"
                );
                assert!(
                    app.framework
                        .toasts
                        .active_now()
                        .iter()
                        .any(|toast| toast.body() == message)
                );
                assert_eq!(
                    app.scan.manifest_metadata.for_project(&root),
                    &ProjectMetadataState::NotLoaded
                );
                assert!(!manifest_row_text(&mut app).contains(message));
                assert!(
                    app.startup.metadata.seen.contains(&root),
                    "failure still finishes accounting"
                );
            }
        }

        #[test]
        fn non_rust_rescan_drops_retained_cargo_error() {
            let scratch = orphan_manifest_fixture();
            std::fs::create_dir(scratch.path().join(".git")).expect("Git directory");
            let project = discover_project_for_test(scratch.path(), "Rust project");
            let root = project.path().clone();
            let mut config = CargoPortConfig::default();
            config.tui.include_non_rust = NonRustInclusion::Include;
            let mut app = make_app_with_config(&[project], &config);
            let error = "error: orphaned workspace member";
            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected {
                    first_line: error.into(),
                }),
            );
            assert!(
                manifest_row_text(&mut app).contains(" !"),
                "retained Rust failure"
            );
            std::fs::remove_file(root.join("Cargo.toml")).expect("remove manifest");
            app.prepare_rescan();
            app.handle_bg_msg(BackgroundMsg::ScanResult {
                projects:     vec![RootItem::NonRust(NonRustProject::new(
                    root.clone(),
                    ProjectName::Named("a".into()),
                ))],
                disk_entries: Vec::new(),
            });
            assert!(app.scan.is_complete());
            assert!(
                !app.project_list.is_rust_at_path(&root),
                "replacement is non-Rust"
            );
            assert!(
                !manifest_row_text(&mut app).contains(" !"),
                "no inherited Cargo error"
            );
            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::NotLoaded
            );
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .next_generation(&root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: root.clone(),
                generation,
                result: Err(CargoMetadataError::ManifestRejected {
                    first_line: error.into(),
                }),
            });
            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::NotLoaded,
                "a late Rust reply cannot recreate state on the non-Rust replacement"
            );
        }

        #[test]
        fn completed_scan_drops_absent_manifest_state() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "Rust project");
            let root = project.path().clone();
            let mut app = make_app(&[project]);
            app.scan
                .manifest_metadata
                .record_failure(&root, "error: rejected manifest");
            app.prepare_rescan();
            assert!(
                !app.scan.is_complete(),
                "scan is in progress before its supplied result"
            );
            assert!(app.project_list.is_empty(), "rescan clears the old rows");
            app.handle_bg_msg(BackgroundMsg::ScanResult {
                projects:     Vec::new(),
                disk_entries: Vec::new(),
            });
            assert!(app.scan.is_complete());
            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::NotLoaded
            );
        }

        #[test]
        fn orphan_manifest_metadata_error_survives_completed_rescan_without_toast() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "discovered orphan");
            let root = project.path().clone();
            let error = orphan_manifest_failure(scratch.path());
            let mut app = make_app(&[project]);
            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected {
                    first_line: error.clone(),
                }),
            );
            app.prepare_rescan();
            assert!(
                !app.scan.is_complete(),
                "scan is in progress before its supplied result"
            );
            assert!(app.project_list.is_empty(), "rescan clears the old rows");
            app.handle_bg_msg(BackgroundMsg::ScanResult {
                projects:     vec![discover_project_for_test(
                    scratch.path(),
                    "rediscovered orphan",
                )],
                disk_entries: Vec::new(),
            });
            assert!(app.scan.is_complete(), "rescan completed");
            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::Failed {
                    first_error_line: error.clone(),
                }
            );
            assert!(
                manifest_row_text(&mut app).contains(" !"),
                "replacement row retains its diagnostic before a new reply"
            );
            let toasts_before = app.framework.toasts.active_now().len();
            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected { first_line: error }),
            );
            assert_eq!(manifest_row_text(&mut app).matches(" !").count(), 1);
            assert_eq!(
                app.framework.toasts.active_now().len(),
                toasts_before,
                "repeat failure adds no toast"
            );
        }

        #[test]
        fn orphan_manifest_metadata_error_clears_after_manifest_is_fixed() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "discovered orphan");
            let root = project.path().clone();
            let error = orphan_manifest_failure(scratch.path());
            let mut app = make_app(&[project]);
            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected { first_line: error }),
            );
            assert!(
                manifest_row_text(&mut app).contains(" !"),
                "rejected state before the fix"
            );

            std::fs::write(
                root.join("Cargo.toml"),
                "[package]\nname = \"orphan\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            )
            .expect("fixed manifest");
            cargo_metadata::MetadataCommand::new()
                .manifest_path(root.join("Cargo.toml"))
                .no_deps()
                .other_options(vec!["--offline".into()])
                .exec()
                .expect("Cargo accepts the fixed manifest");
            let mut metadata = fake_metadata(&root);
            metadata.fingerprint = ManifestFingerprint::capture(&root).expect("fixed fingerprint");
            deliver_manifest_metadata(&mut app, &root, Ok(metadata));
            let rendered = manifest_row_text(&mut app);
            assert!(
                rendered.contains(
                    root.file_name()
                        .expect("project directory name")
                        .to_str()
                        .expect("UTF-8 test path")
                )
            );
            assert!(
                !rendered.contains(" !"),
                "accepted metadata clears the diagnostic"
            );
            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::Available
            );
        }

        #[test]
        fn stale_manifest_metadata_failure_does_not_mark_fixed_manifest() {
            let scratch = orphan_manifest_fixture();
            let project = discover_project_for_test(scratch.path(), "discovered orphan");
            let root = project.path().clone();
            let mut app = make_app(&[project]);
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .next_generation(&root);
            std::fs::write(
                root.join("Cargo.toml"),
                "[package]\nname = \"orphan\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            )
            .expect("fixed manifest");

            // The worker saw the fix after the run and reports the change.
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: root.clone(),
                generation,
                result: Err(CargoMetadataError::ManifestChanged),
            });

            assert_eq!(
                app.scan.manifest_metadata.for_project(&root),
                &ProjectMetadataState::NotLoaded
            );
            assert!(!manifest_row_text(&mut app).contains("outdated manifest rejection"));
            assert!(
                !app.startup.metadata.seen.contains(&root),
                "a fresh reply must finish accounting"
            );
        }

        #[test]
        fn manifest_metadata_error_is_not_repeated_on_expanded_worktree_group() {
            let scratch = orphan_manifest_fixture();
            let linked = tempfile::tempdir().expect("linked checkout");
            let root = AbsolutePath::from(scratch.path());
            let mut app = make_app(&[make_package_worktrees_item(
                Package {
                    path: root.clone(),
                    name: PackageDeclaredName::Named("orphan".into()),
                    worktree_status: WorktreeStatus::Primary { root: root.clone() },
                    ..Package::default()
                },
                vec![Package {
                    path: AbsolutePath::from(linked.path()),
                    name: PackageDeclaredName::Named("linked".into()),
                    worktree_status: WorktreeStatus::Linked {
                        primary: root.clone(),
                    },
                    ..Package::default()
                }],
            )]);
            let error = "error: orphaned workspace member";
            deliver_manifest_metadata(
                &mut app,
                &root,
                Err(CargoMetadataError::ManifestRejected {
                    first_line: error.into(),
                }),
            );
            app.project_list.expanded.collapse(ExpandKey::Node(0), 0);
            app.project_list
                .recompute_visibility(bool::from(app.config.include_non_rust()));
            assert_eq!(
                manifest_row_text(&mut app).matches(" !").count(),
                1,
                "collapsed group shows its manifest failure"
            );
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.project_list
                .recompute_visibility(bool::from(app.config.include_non_rust()));
            assert_eq!(
                manifest_row_text(&mut app).matches(" !").count(),
                1,
                "expanded group shows the failure only on the checkout"
            );
        }

        /// A failed arrival stays on its row and still ticks the phase forward
        /// so startup does not wedge on a permanent failure.
        #[test]
        fn failed_metadata_arrival_surfaces_row_error() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .next_generation(&workspace_root);

            let toasts_before = app.framework.toasts.active_now().len();
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation,
                result: Err(CargoMetadataError::ManifestRejected {
                    first_line: "could not read Cargo.toml".into(),
                }),
            });

            assert_eq!(
                app.framework.toasts.active_now().len(),
                toasts_before,
                "failure adds no toast"
            );
            assert_eq!(
                app.scan.manifest_metadata.for_project(&workspace_root),
                &ProjectMetadataState::Failed {
                    first_error_line: "could not read Cargo.toml".into(),
                }
            );
            let rendered = manifest_row_text(&mut app);
            assert!(rendered.contains(" !"));
            assert!(
                !rendered.contains("[91m"),
                "Cargo color codes are not row text"
            );
            assert!(
                !rendered.contains("additional Cargo context"),
                "only the first error line is shown"
            );
            assert!(
                app.startup.metadata.seen.contains(&workspace_root),
                "failure still ticks the phase forward so startup doesn't wedge"
            );
        }

        /// `WorkspaceMissing` (workspace deleted between dispatch and run, e.g. after
        /// the user removes a worktree) must NOT raise a user-facing toast — it's a
        /// stale-refresh race, not a real failure or a row diagnostic.
        #[test]
        fn cargo_metadata_workspace_missing_does_not_raise_toast() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let workspace_root = AbsolutePath::from(tmp.path().join("deleted_workspace"));
            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: workspace_root.clone(),
                name: PackageDeclaredName::Named("ghost".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);
            app.startup
                .metadata
                .reset_with_expected(std::iter::once(workspace_root.clone()).collect());

            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .next_generation(&workspace_root);

            let toasts_before = app.framework.toasts.active_now().len();
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation,
                result: Err(CargoMetadataError::WorkspaceMissing),
            });

            assert_eq!(
                app.framework.toasts.active_now().len(),
                toasts_before,
                "WorkspaceMissing must not add any toast"
            );
            assert!(
                app.startup.metadata.seen.contains(&workspace_root),
                "WorkspaceMissing must still tick the phase forward"
            );
            assert_eq!(
                app.scan.manifest_metadata.for_project(&workspace_root),
                &ProjectMetadataState::NotLoaded
            );
        }

        /// `start_clean` must prefer the workspace's resolved `target_directory`
        /// (from the metadata store) over the default `<project>/target` — that
        /// is the whole point of Step 2. Exercises three scenarios on a real
        /// tempdir to catch regressions in both the metadata lookup and the
        /// filesystem existence check.
        #[test]
        fn start_clean_prefers_resolved_target_dir_over_hardcoded_literal() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_path = AbsolutePath::from(tmp.path().join("proj"));
            let custom_target = AbsolutePath::from(tmp.path().join("out-of-tree-target"));
            std::fs::create_dir_all(project_path.as_path()).expect("create test directory");
            std::fs::create_dir_all(custom_target.as_path()).expect("create test directory");

            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);

            // Inject metadata pointing the project at the out-of-tree target.
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .upsert(WorkspaceMetadata {
                    declared_checkout_root:   project_path.clone(),
                    target_directory:         custom_target,
                    packages:                 HashMap::new(),
                    fingerprint:              fake_fingerprint(),
                    out_of_tree_target_bytes: TargetSizeMeasurement::AwaitingExternalWalk,
                });

            assert!(
                app.start_clean(&project_path),
                "out-of-tree target dir exists → clean is queued (would have missed with join(\"target\"))"
            );
            assert!(
                app.inflight
                    .clean()
                    .running
                    .contains_key(project_path.as_path())
            );
        }

        #[test]
        fn start_clean_reports_already_clean_when_resolved_target_is_missing() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_path = AbsolutePath::from(tmp.path().join("proj"));
            let custom_target = AbsolutePath::from(tmp.path().join("out-of-tree-target"));
            std::fs::create_dir_all(project_path.as_path()).expect("create test directory");
            // Also create the default `<project>/target` — this must NOT make the
            // check pass, because the *resolved* target sits elsewhere and doesn't
            // exist on disk.
            std::fs::create_dir_all(project_path.as_path().join("target"))
                .expect("create test directory");

            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .upsert(WorkspaceMetadata {
                    declared_checkout_root:   project_path.clone(),
                    target_directory:         custom_target,
                    packages:                 HashMap::new(),
                    fingerprint:              fake_fingerprint(),
                    out_of_tree_target_bytes: TargetSizeMeasurement::AwaitingExternalWalk,
                });

            assert!(
                !app.start_clean(&project_path),
                "resolved target doesn't exist → already clean; in-tree target/ decoy must not trip it"
            );
            assert!(app.inflight.clean().is_empty());
        }

        #[test]
        fn start_clean_falls_back_to_literal_target_when_no_metadata_yet() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_path = AbsolutePath::from(tmp.path().join("proj"));
            std::fs::create_dir_all(project_path.as_path().join("target"))
                .expect("create test directory");

            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);

            assert!(
                app.start_clean(&project_path),
                "no metadata → falls back to <project>/target, which exists → clean queued"
            );
            assert!(
                app.inflight
                    .clean()
                    .running
                    .contains_key(project_path.as_path())
            );
        }

        #[test]
        fn disk_usage_update_does_not_finish_running_clean() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_path = AbsolutePath::from(tmp.path().join("proj"));
            std::fs::create_dir_all(project_path.as_path().join("target"))
                .expect("create test directory");

            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);

            assert!(app.start_clean(&project_path));
            app.handle_disk_usage(project_path.as_path(), 0);

            assert!(
                app.inflight
                    .clean()
                    .running
                    .contains_key(project_path.as_path()),
                "disk usage can update before cargo clean exits, so it must not clear the running clean"
            );
        }

        #[test]
        fn clean_finished_message_finishes_running_clean() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let project_path = AbsolutePath::from(tmp.path().join("proj"));
            std::fs::create_dir_all(project_path.as_path().join("target"))
                .expect("create test directory");

            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);

            assert!(app.start_clean(&project_path));
            app.background
                .clean_sender()
                .send(CleanMsg::Finished(project_path.clone()))
                .expect("send clean finish");
            app.poll_background();

            assert!(
                !app.inflight
                    .clean()
                    .running
                    .contains_key(project_path.as_path()),
                "cargo clean process exit should clear the running clean"
            );
        }

        /// The metadata phase gates startup readiness: with disk, git, repo
        /// phases all resolved but metadata still pending, startup must not be
        /// marked complete. Once metadata arrives, the startup phase can close.
        #[test]
        fn startup_ready_waits_on_metadata_phase() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");

            // Force every phase except metadata complete (empty denominators
            // complete immediately) so only metadata gates startup readiness.
            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.maybe_complete_startup_disk(now, scan_started);
            app.maybe_complete_startup_git(now, scan_started);
            app.maybe_complete_startup_repo(now, scan_started);

            assert!(
                app.startup.disk.complete_at().is_some()
                    && app.startup.git.complete_at().is_some()
                    && app.startup.repo.complete_at().is_some(),
                "disk/git/repo phases are now complete"
            );
            assert!(
                app.startup.metadata.complete_at().is_none(),
                "metadata still pending"
            );
            app.maybe_complete_startup_ready(now, scan_started);
            assert!(
                app.startup.is_collecting(),
                "startup doesn't complete while metadata is still pending"
            );

            // Dispatch the metadata arrival → phase completes → startup ready.
            let workspace_root = AbsolutePath::from(project_a.path().as_path().to_path_buf());
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("store")
                .next_generation(&workspace_root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: workspace_root.clone(),
                generation,
                result: Ok(fake_metadata(&workspace_root)),
            });

            assert!(
                app.startup.metadata.complete_at().is_some(),
                "metadata phase completes after the arrival"
            );
            // Every phase has resolved, but the panel holds each row visible until
            // its minimum-visible floor elapses; advance past it and re-check.
            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                !app.startup.is_collecting(),
                "startup is ready once every phase has resolved and the floor elapses"
            );
        }

        /// The languages row starts with project-root completion tokens, can add
        /// counted work tokens, and marks `seen` as final stats batches apply. The
        /// test-count row stays keyed on project roots.
        #[test]
        fn startup_languages_and_tests_rows_track_their_batches() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let root = project_a.path().clone();
            assert!(
                app.startup
                    .languages
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains(root.as_path())),
                "languages denominator is seeded from the project roots at scan start"
            );
            assert!(
                app.startup
                    .tests
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains(root.as_path())),
                "tests denominator is seeded from the project roots at scan start"
            );
            assert!(app.startup.languages.seen.is_empty());
            assert!(app.startup.tests.seen.is_empty());

            app.handle_bg_msg(BackgroundMsg::LanguageStatsProgressPlan { units: 1 });
            assert_eq!(
                app.startup.languages.work_expected, 1,
                "language progress plans add counted work tokens to the row denominator"
            );

            app.handle_bg_msg(BackgroundMsg::LanguageStatsBatch {
                entries: vec![(
                    root.clone(),
                    crate::project::LanguageStats { entries: vec![] },
                )],
            });
            assert_eq!(
                app.startup.languages.work_seen, 1,
                "language stats batches mark counted work tokens seen"
            );
            app.handle_bg_msg(BackgroundMsg::TestCountsBatch {
                entries: vec![(root.clone(), crate::project::TestCounts::default())],
            });

            assert!(
                app.startup.languages.seen.contains(root.as_path()),
                "a language-stats batch marks its project root seen on the languages row"
            );
            assert!(
                app.startup.tests.seen.contains(root.as_path()),
                "a test-counts batch marks its project root seen on the tests row"
            );
        }

        /// The crates.io row seeds its denominator upfront and holds the panel open
        /// until every seeded fetch reports complete.
        #[test]
        fn startup_crates_io_row_gates_until_fetches_complete() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");

            // Isolate crates.io: force every other row to an empty (immediately
            // complete) denominator, and seed crates.io with one expected crate.
            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected =
                Denominator::Stable(HashSet::from(["serde".to_string()]));
            app.startup.crates_io.stamp_first_seen(now);
            app.maybe_log_startup_phase_completions();

            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                app.startup.is_collecting(),
                "panel stays open while a crates.io fetch is still pending"
            );

            app.handle_bg_msg(BackgroundMsg::CratesIoFetchComplete {
                name: "serde".to_string(),
            });
            assert!(
                app.startup.crates_io.seen.contains("serde"),
                "a crates.io fetch-complete marks the crate seen on the row"
            );

            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                !app.startup.is_collecting(),
                "panel closes once the crates.io row finishes and the floor elapses"
            );
        }

        /// Regression for startup completing before the startup crates.io plan had
        /// been installed: zero-lint completion can fire immediately after startup
        /// begins, but the planned crates.io denominator must already be present.
        #[test]
        fn startup_plan_installs_crates_io_before_zero_lint_completion_can_close() {
            let project_a = make_project(Some("demo"), "~/never-real/demo");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            assert!(
                app.startup
                    .crates_io
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains("demo")),
                "startup plan seeds the crates.io row before completion checks can run"
            );

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.startup.details_declared.expected = Denominator::Stable(HashSet::new());
            app.handle_bg_msg(BackgroundMsg::LintStartupStatus {
                path:   project_a.path().clone(),
                status: CachedLintStatus::NoLog,
            });
            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);

            assert!(
                app.startup.is_collecting(),
                "zero-lint completion cannot close Startup while planned crates.io work is pending"
            );

            app.handle_bg_msg(BackgroundMsg::CratesIoFetchComplete {
                name: "demo".to_string(),
            });
            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                !app.startup.is_collecting(),
                "Startup can close after the planned crates.io fetch completes"
            );
        }

        #[test]
        fn startup_readiness_waits_for_project_detail_declarations() {
            let project_a = make_project(Some("demo"), "~/never-real/demo");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            let detail_path = AbsolutePath::from(project_a.path().as_path().to_path_buf());

            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.startup.details_declared.expected =
                Denominator::Stable(HashSet::from([detail_path.clone()]));
            app.startup.details_declared.lifecycle.reopen();
            app.maybe_log_startup_phase_completions();
            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);

            assert!(
                app.startup.is_collecting(),
                "Startup cannot close before planned detail workers declare follow-up work"
            );

            app.handle_bg_msg(BackgroundMsg::ProjectDetailsDeclared { path: detail_path });
            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                !app.startup.is_collecting(),
                "Startup can close after detail declarations are complete"
            );
        }

        /// A repo fetch queued after the GitHub row already completed reopens the
        /// row, so the panel waits for the late fetch instead of closing early.
        #[test]
        fn startup_late_repo_fetch_reopens_github_row() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");

            // Git terminal + empty repo set → the GitHub row completes.
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.maybe_complete_startup_git(now, scan_started);
            app.maybe_complete_startup_repo(now, scan_started);
            assert!(
                app.startup.repo.complete_at().is_some(),
                "GitHub row completes when git is terminal and no repos are queued"
            );

            // A repo fetch queued after that completion reopens the row.
            let repo = crate::project::OwnerRepo::new("natepiano", "cargo-port");
            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo: repo.clone() });
            assert!(
                app.startup.repo.complete_at().is_none(),
                "a late repo fetch reopens the completed GitHub row"
            );
            assert!(
                app.startup
                    .repo
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains(&repo)),
                "the late repo joins the GitHub denominator"
            );

            // Completing it marks it seen and re-completes the row.
            app.handle_bg_msg(BackgroundMsg::RepoFetchComplete { repo: repo.clone() });
            assert!(
                app.startup.repo.seen.contains(&repo) && app.startup.repo.complete_at().is_some(),
                "completing the late fetch marks it seen and re-completes the row"
            );
        }

        /// A re-fetch of an already-seen repo un-marks it and reopens the GitHub row,
        /// so the panel cannot close while the live tracker still contains that repo.
        #[test]
        fn startup_repo_refetch_reopens_completed_github_row() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            let repo = crate::project::OwnerRepo::new("pcwalton", "glTF-IBL-Sampler");

            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.maybe_complete_startup_git(now, scan_started);
            app.startup.repo.expected = Denominator::Stable(HashSet::from([repo.clone()]));
            app.startup.repo.seen.insert(repo.clone());
            app.maybe_complete_startup_repo(now, scan_started);
            assert!(
                app.startup.repo.complete_at().is_some(),
                "the seeded repo row starts complete"
            );

            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo: repo.clone() });
            assert!(
                !app.startup.repo.seen.contains(&repo),
                "a queued re-fetch un-marks the repo"
            );
            assert!(
                app.startup.repo.complete_at().is_none(),
                "a queued re-fetch reopens the completed GitHub row"
            );
        }

        /// A crates.io fetch queued while the startup panel is open joins the
        /// denominator, and a re-fetch of an already-seen name un-marks it — so
        /// the row cannot read done while any registered fetch is in flight.
        #[test]
        fn startup_late_crates_io_fetch_reopens_row() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            // Seed one expected crate and complete it — the row is done.
            app.startup.crates_io.expected =
                Denominator::Stable(HashSet::from(["serde".to_string()]));
            app.startup
                .crates_io
                .stamp_first_seen(std::time::Instant::now());
            app.handle_bg_msg(BackgroundMsg::CratesIoFetchComplete {
                name: "serde".to_string(),
            });
            assert!(
                app.startup.crates_io.complete_at().is_some(),
                "row completes once the seeded fetch reports"
            );

            // A re-fetch of the same name un-marks it and reopens the row.
            app.handle_bg_msg(BackgroundMsg::CratesIoFetchQueued {
                name: "serde".to_string(),
            });
            assert!(
                !app.startup.crates_io.seen.contains("serde"),
                "a queued re-fetch un-marks the name"
            );
            assert!(
                app.startup.crates_io.complete_at().is_none(),
                "a queued re-fetch reopens the completed row"
            );

            // A fetch for a name outside the plan joins the denominator.
            app.handle_bg_msg(BackgroundMsg::CratesIoFetchQueued {
                name: "tokio".to_string(),
            });
            assert!(
                app.startup
                    .crates_io
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains("tokio")),
                "a late fetch joins the crates.io denominator"
            );

            // Completing both re-completes the row.
            app.handle_bg_msg(BackgroundMsg::CratesIoFetchComplete {
                name: "serde".to_string(),
            });
            app.handle_bg_msg(BackgroundMsg::CratesIoFetchComplete {
                name: "tokio".to_string(),
            });
            assert!(
                app.startup.crates_io.complete_at().is_some(),
                "completing the late fetches re-completes the row"
            );
        }

        // ── network-toast stage (startup-owned vs steady state) ────────────

        /// The network-toast stage is a three-state machine: it starts `StartupOwned`,
        /// `begin_steady_state_network_toasts` installs the slots, and
        /// `set_network_toasts_startup_owned` removes them again (the rescan path).
        #[test]
        fn network_toast_stage_round_trips_startup_owned_and_steady() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));

            assert!(
                app.net.network_toasts().is_none(),
                "construction starts in the startup-owned stage — no standalone slot"
            );
            begin_steady_state_network_toasts_for_test(&mut app);
            assert!(
                app.net.network_toasts().is_some(),
                "entering steady state installs the standalone-toast slots"
            );
            app.net.set_network_toasts_startup_owned();
            assert!(
                app.net.network_toasts().is_none(),
                "returning to startup-owned discards the slots"
            );
        }

        /// While the startup panel owns the network rows the stage is `StartupOwned`:
        /// a queued crates.io fetch is still tracked in flight (the panel's detail row
        /// reads it), but no standalone-toast slot exists, so the "Fetching crates.io
        /// info" toast cannot be created.
        #[test]
        fn startup_owned_stage_suppresses_crates_io_standalone_toast() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            assert!(
                app.net.network_toasts().is_none(),
                "the open startup panel owns the network rows — no standalone slot exists"
            );

            app.handle_bg_msg(BackgroundMsg::CratesIoFetchQueued {
                name: "serde".to_string(),
            });

            assert!(
                app.net.crates_io_running().running.contains_key("serde"),
                "the queued fetch is still tracked in flight for the panel's detail row"
            );
            assert!(
                app.net.network_toasts().is_none(),
                "no standalone crates.io toast slot is created while the panel owns the row"
            );
        }

        /// While the startup panel owns the network rows, a queued GitHub fetch is
        /// tracked for the panel detail line but cannot create the standalone
        /// "Retrieving GitHub repo details" toast.
        #[test]
        fn startup_owned_stage_suppresses_github_standalone_toast() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            assert!(
                app.net.network_toasts().is_none(),
                "the open startup panel owns the network rows"
            );

            let repo = crate::project::OwnerRepo::new("pcwalton", "glTF-IBL-Sampler");
            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo: repo.clone() });

            assert!(
                app.net.github_running().running.contains_key(&repo),
                "the queued fetch is tracked in flight for the panel's detail row"
            );
            assert!(
                app.net.network_toasts().is_none(),
                "no standalone GitHub toast slot is created while startup owns the row"
            );
        }

        /// Even if row bookkeeping regresses and every visible startup row looks
        /// gate-satisfied, startup readiness is not constructible while a
        /// startup-owned GitHub tracker still has running work.
        #[test]
        fn startup_readiness_waits_for_running_github_tracker() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            let repo = crate::project::OwnerRepo::new("pcwalton", "glTF-IBL-Sampler");

            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.maybe_log_startup_phase_completions();
            app.net
                .github_running_mut()
                .insert(repo, std::time::Instant::now());

            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                app.startup.is_collecting(),
                "startup cannot close while startup-owned GitHub work is still running"
            );
            assert!(
                app.net.network_toasts().is_none(),
                "the failed handoff does not install standalone network-toast slots"
            );
        }

        /// The spawn→queue window: a repo-fetch worker is registered in
        /// `repo_fetch_in_flight` at spawn but only reaches the `github_running`
        /// tracker once it sends `RepoFetchQueued`. Startup must not hand off to
        /// steady state in that window, or the queue message lands after the panel
        /// closes and leaks a standalone "Retrieving GitHub repo details" toast.
        #[test]
        fn startup_readiness_waits_for_spawned_but_unqueued_repo_fetch() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            let repo = crate::project::OwnerRepo::new("pcwalton", "glTF-IBL-Sampler");

            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());

            // The worker thread is spawned (registered in flight) but has not yet sent
            // `RepoFetchQueued`, so the `github_running` tracker stays empty — the row
            // and the network gate would both read drained without this guard. In the
            // real flow `RepoInfo` registers the fetch before the `CheckoutInfo` that
            // marks git terminal, so the row never completes first; clear the row's
            // init-time completion to model that ordering.
            app.net.github.repo_fetch_in_flight_mut().insert(repo);
            app.startup.repo.lifecycle.reopen();
            app.maybe_log_startup_phase_completions();

            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                app.startup.is_collecting(),
                "startup cannot close while a repo fetch is spawned but not yet queued"
            );
            assert!(
                app.net.network_toasts().is_none(),
                "the panel keeps owning the network rows until the spawned fetch drains"
            );
        }

        /// The reported leak: a crates.io fetch processed before the scan completes
        /// must not pop a standalone toast, and initializing the startup tracker must
        /// seed the row from that already-running startup-owned tracker.
        #[test]
        fn crates_io_fetch_before_startup_panel_is_suppressed() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            // No `initialize_startup_phase_tracker`: the scan has not completed.

            assert!(
                app.net.network_toasts().is_none(),
                "the network-toast stage starts `StartupOwned` before any panel exists"
            );

            app.handle_bg_msg(BackgroundMsg::CratesIoFetchQueued {
                name: "serde".to_string(),
            });

            assert!(
                app.net.crates_io_running().running.contains_key("serde"),
                "the fetch is tracked in flight even before the panel opens"
            );
            assert!(
                app.net.network_toasts().is_none(),
                "a fetch processed before the panel exists cannot leak a standalone toast"
            );

            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();
            assert!(
                app.startup
                    .crates_io
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains("serde")),
                "startup initialization preserves the pre-panel crates.io obligation"
            );
        }

        /// Same pre-panel leak guard for GitHub: a repo queued before the Startup
        /// panel exists is owned by the startup network stage and seeds the GitHub row
        /// when the tracker initializes.
        #[test]
        fn github_fetch_before_startup_panel_seeds_startup_row() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            let repo = crate::project::OwnerRepo::new("pcwalton", "glTF-IBL-Sampler");

            assert!(
                app.net.network_toasts().is_none(),
                "the network-toast stage starts `StartupOwned` before any panel exists"
            );

            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo: repo.clone() });

            assert!(
                app.net.github_running().running.contains_key(&repo),
                "the fetch is tracked in flight before the panel opens"
            );
            assert!(
                app.net.network_toasts().is_none(),
                "a pre-panel GitHub fetch cannot create a standalone toast"
            );

            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();
            assert!(
                app.startup
                    .repo
                    .expected
                    .keys()
                    .is_some_and(|expected| expected.contains(&repo)),
                "startup initialization preserves the pre-panel GitHub obligation"
            );
        }

        /// When startup completes, the panel hands the network rows back: the stage
        /// flips to `SteadyState`, installing the toast slots. A crates.io fetch
        /// queued afterward then creates its standalone toast.
        #[test]
        fn startup_completion_enters_steady_state_and_emits_crates_io_toast() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");

            // Force every row to an empty (immediately complete) denominator so the
            // panel can close once the minimum-visible floor elapses.
            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.maybe_log_startup_phase_completions();

            assert!(
                app.net.network_toasts().is_none(),
                "the panel still owns the rows until it closes"
            );

            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                !app.startup.is_collecting(),
                "the panel closes once every row is complete past its floor"
            );
            assert!(
                app.net
                    .network_toasts()
                    .is_some_and(|toasts| toasts.crates_io.is_none()),
                "panel close enters steady state with empty slots — no fetch has run yet"
            );
            let startup_toast = app
                .framework
                .toasts
                .active_now()
                .into_iter()
                .find(|toast| toast.title() == "Startup")
                .expect("Startup countdown toast should still be visible");
            assert_eq!(
                startup_toast.linger(),
                tui_pane::ToastLingerState::Live,
                "Startup countdown must not use task linger fade"
            );
            assert!(
                matches!(
                    startup_toast.countdown(),
                    tui_pane::ToastCountdownState::CountingDown { .. }
                ),
                "Startup countdown should still show Closing in N"
            );

            app.handle_bg_msg(BackgroundMsg::CratesIoFetchQueued {
                name: "serde".to_string(),
            });
            assert!(
                app.net
                    .network_toasts()
                    .is_some_and(|toasts| toasts.crates_io.is_some()),
                "a steady-state crates.io fetch creates the standalone toast"
            );
        }

        /// In steady state a GitHub repo fetch creates the standalone "Retrieving
        /// GitHub repo details" toast — the mirror of the crates.io path.
        #[test]
        fn steady_state_repo_fetch_emits_github_toast() {
            let project_a = make_project(Some("a"), "~/never-real/a");
            let mut app = make_app(std::slice::from_ref(&project_a));
            finish_startup_for_test(&mut app);

            let repo = crate::project::OwnerRepo::new("natepiano", "cargo-port");
            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo });

            assert!(
                app.net
                    .network_toasts()
                    .is_some_and(|toasts| toasts.github.is_some()),
                "a steady-state repo fetch creates the standalone GitHub toast"
            );
        }

        #[test]
        fn late_crates_io_work_completes_timed_out_phase_after_startup_closes() {
            let mut app = make_app(&[]);
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();
            app.handle_bg_msg(BackgroundMsg::CratesIoFetchQueued {
                name: "serde".into(),
            });
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            let late = std::time::Instant::now()
                + crate::tui::constants::STARTUP_ROW_TIMEOUT
                + std::time::Duration::from_secs(1);
            assert!(
                app.startup
                    .crates_io
                    .time_out(late, crate::tui::constants::STARTUP_ROW_TIMEOUT)
                    .is_some()
            );
            assert!(app.startup.crates_io.is_failed());
            app.maybe_complete_startup_ready(late, scan_started);
            assert!(!app.startup.is_collecting());

            app.handle_bg_msg(BackgroundMsg::CratesIoFetchComplete {
                name: "serde".into(),
            });
            assert!(matches!(
                app.startup.crates_io.lifecycle,
                PhaseLifecycle::Completed { .. }
            ));
            assert!(
                !app.startup.is_collecting(),
                "late work must not reopen startup"
            );
        }

        #[test]
        fn late_repo_work_does_not_erase_fetch_failure() {
            let mut app = make_app(&[]);
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();
            let repo = crate::project::OwnerRepo::new("acme", "example");
            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo: repo.clone() });
            app.startup.repo.lifecycle.fail(FailureReason::FetchError);
            // A retry queued while startup owns the row must not clear the failure.
            app.handle_bg_msg(BackgroundMsg::RepoFetchQueued { repo: repo.clone() });
            app.handle_bg_msg(BackgroundMsg::RepoFetchComplete { repo });
            assert_eq!(
                app.startup.repo.lifecycle,
                PhaseLifecycle::Failed {
                    reason: FailureReason::FetchError,
                }
            );
        }

        fn begin_steady_state_network_toasts_for_test(app: &mut App) {
            let StartupNetworkReadiness::Ready(ready) =
                app.net.startup_network_readiness(false, false)
            else {
                panic!("startup network should be ready");
            };
            app.net.begin_steady_state_network_toasts(&ready);
        }

        fn finish_startup_for_test(app: &mut App) {
            app.scan.state.phase = ScanPhase::Complete;
            app.initialize_startup_phase_tracker();

            let now = std::time::Instant::now();
            let scan_started = app.startup.scan_complete_at.expect("scan complete at");
            app.startup.disk.expected = Denominator::Stable(HashSet::new());
            app.startup.git.expected = Denominator::Stable(HashSet::new());
            app.startup.repo.expected = Denominator::Stable(HashSet::new());
            app.startup.crates_io.expected = Denominator::Stable(HashSet::new());
            app.startup.metadata.expected = Denominator::Stable(HashSet::new());
            app.startup.languages.expected = Denominator::Stable(HashSet::new());
            app.startup.tests.expected = Denominator::Stable(HashSet::new());
            app.startup.lint_phase.expected = Denominator::Stable(HashSet::new());
            app.maybe_log_startup_phase_completions();
            app.maybe_complete_startup_ready(now + STARTUP_ROW_MIN_VISIBLE * 2, scan_started);
            assert!(
                !app.startup.is_collecting(),
                "test setup should close startup"
            );
        }

        // ── App::clean_selection (Step 6c gating) ──────────────────────────

        #[test]
        fn clean_selection_on_root_rust_project_returns_project_selection() {
            let project = make_project(Some("demo"), "~/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            app.project_list.set_cursor(0);

            let selection = app
                .project_list
                .clean_selection()
                .expect("Rust root should be clean-eligible");
            match selection {
                CleanSelection::Project { root } => {
                    assert_eq!(root, test_path("~/demo"));
                },
                CleanSelection::WorktreeGroup { .. } => {
                    panic!("single Rust root should not yield a worktree-group selection")
                },
            }
        }

        #[test]
        fn clean_selection_on_non_rust_root_is_none() {
            // The gating fix must not regress non-Rust rows: they stay
            // clean-ineligible so the shortcut is dimmed in the status bar.
            let non_rust = make_non_rust_project(Some("notes"), "~/notes");
            let mut app = make_app(std::slice::from_ref(&non_rust));
            app.project_list.set_cursor(0);
            assert!(app.project_list.clean_selection().is_none());
        }

        #[test]
        fn clean_selection_on_worktree_group_root_fans_out_to_primary_and_linked() {
            // A Root row whose RootItem is a WorktreeGroup produces a
            // CleanSelection::WorktreeGroup naming the primary checkout plus
            // every linked worktree. build_clean_plan then dedupes on
            // target_directory — shared-target worktrees collapse into a
            // single CleanTarget with multiple covering_projects.
            let primary_path = test_path("~/cargo-port");
            let linked_path = test_path("~/cargo-port_feat");
            let primary = Package {
                path: primary_path.clone(),
                name: PackageDeclaredName::Named("cargo-port".to_string()),
                worktree_status: WorktreeStatus::Primary {
                    root: primary_path.clone(),
                },
                ..Package::default()
            };
            let linked = Package {
                path: linked_path.clone(),
                name: PackageDeclaredName::Named("cargo-port_feat".to_string()),
                worktree_status: WorktreeStatus::Linked {
                    primary: primary_path.clone(),
                },
                ..Package::default()
            };
            let worktrees = RootItem::Worktrees(WorktreeGroup::new(
                RustProject::Package(primary),
                vec![RustProject::Package(linked)],
            ));
            let mut app = make_app(std::slice::from_ref(&worktrees));
            app.project_list.set_cursor(0);

            match app
                .project_list
                .clean_selection()
                .expect("group root is clean-eligible")
            {
                CleanSelection::WorktreeGroup { primary, linked } => {
                    assert_eq!(primary, primary_path);
                    assert_eq!(linked, vec![linked_path]);
                },
                CleanSelection::Project { .. } => {
                    panic!("WorktreeGroup root should fan out, not reduce to a single Project")
                },
            }
        }

        #[test]
        fn request_clean_confirm_opens_ready_when_fingerprint_matches() {
            // When the stored metadata's fingerprint still matches disk, the
            // confirm popup opens immediately — no verifying state, no extra
            // metadata dispatch. Covers the happy path.
            let project = make_project(Some("demo"), "~/never-real/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let workspace_root = AbsolutePath::from(project.path().as_path().to_path_buf());

            // Seed metadata with a fingerprint the real disk can't match
            // (the project path doesn't exist). capture() will fail on the
            // non-existent path, and `should_verify_before_clean` treats
            // capture failure as "no drift" → Ready.
            app.scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .upsert(fake_metadata(&workspace_root));

            app.request_clean_confirm(workspace_root);

            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    action:    ConfirmAction::Clean(_),
                    readiness: ConfirmationReadiness::Ready,
                }
            ));
        }

        #[test]
        fn request_clean_confirm_marks_verifying_when_no_metadata_covers_path() {
            // No metadata → nothing to verify against → flag stays Verifying
            // until metadata arrives. `request_clean_confirm` also spawns
            // a cargo metadata refresh; the async task owns the eventual
            // arrival/generation, so this test only pins the synchronous flag.
            let project = make_project(Some("demo"), "~/never-real/demo");
            let mut app = make_app(std::slice::from_ref(&project));
            let workspace_root = AbsolutePath::from(project.path().as_path().to_path_buf());

            app.request_clean_confirm(workspace_root.clone());

            assert!(matches!(
                app.confirmation_modal_state(),
                ConfirmationModalState::Open {
                    action: ConfirmAction::Clean(primary),
                    readiness: ConfirmationReadiness::VerifyingCleanMetadata(verifying_primary),
                } if primary == &workspace_root && verifying_primary == &workspace_root
            ));
        }

        #[test]
        fn out_of_tree_target_size_message_stamps_metadata() {
            // Inject metadata with an out-of-tree target, then route an
            // OutOfTreeTargetSize arrival through handle_bg_msg. The byte total
            // should land on `WorkspaceMetadata::out_of_tree_target_bytes`.
            let workspace_root = AbsolutePath::from(PathBuf::from("/ws"));
            let target_dir = AbsolutePath::from(PathBuf::from("/elsewhere/target"));
            let pkg = RootItem::Rust(RustProject::Package(Package {
                path: workspace_root.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg]);
            {
                let store = app.scan.metadata_store_handle();
                let mut guard = store.lock().expect("lock test metadata store");
                guard.upsert(WorkspaceMetadata {
                    declared_checkout_root:   workspace_root.clone(),
                    target_directory:         target_dir.clone(),
                    packages:                 HashMap::new(),
                    fingerprint:              fake_fingerprint(),
                    out_of_tree_target_bytes: TargetSizeMeasurement::AwaitingExternalWalk,
                });
            }

            app.handle_bg_msg(BackgroundMsg::OutOfTreeTargetSize {
                workspace_root: workspace_root.clone(),
                target_dir,
                bytes: 1_234_567,
            });

            let store = app.scan.metadata_store_handle();
            let guard = store.lock().expect("lock test store");
            assert!(matches!(
                guard.get(&workspace_root),
                CachedWorkspaceMetadata::Cached(metadata)
                    if metadata.out_of_tree_target_bytes == TargetSizeMeasurement::Measured(1_234_567)
            ));
            drop(guard);
        }

        #[test]
        fn cargo_metadata_arrival_stamps_cargo_fields_onto_package() {
            let project_path = AbsolutePath::from(PathBuf::from("/abs/demo"));
            let pkg_item = RootItem::Rust(RustProject::Package(Package {
                path: project_path.clone(),
                name: PackageDeclaredName::Named("demo".into()),
                ..Package::default()
            }));
            let mut app = make_app(&[pkg_item]);

            // Before metadata arrives, `Cargo::default()` sets `PublishStatus::Publishable`.
            // `Cargo::types()`, `Cargo::examples()`, and `Cargo::benches()` return empty lists.
            let pre_types = app
                .project_list
                .rust_info_at_path(project_path.as_path())
                .map_or(0, |r| r.cargo.types().len());
            assert_eq!(pre_types, 0, "pre-metadata types stay empty");

            let manifest_path = AbsolutePath::from(project_path.as_path().join("Cargo.toml"));
            let example_src =
                AbsolutePath::from(project_path.as_path().join("examples").join("hello.rs"));
            let bin_src = AbsolutePath::from(project_path.as_path().join("src").join("main.rs"));
            let record_id = PackageId {
                repr: "demo-id".into(),
            };
            let record = PackageRecord {
                name: "demo".into(),
                version: Version::new(0, 1, 0),
                edition: "2024".into(),
                description: ManifestDescription::Unreported,
                license: ManifestLicense::Unreported,
                homepage: ManifestHomepage::Unreported,
                repository: ManifestRepository::Unreported,
                manifest_path,
                targets: vec![
                    crate::project::TargetRecord {
                        name:              "demo".into(),
                        kinds:             vec![TargetKind::Bin],
                        required_features: vec![],
                        src_path:          bin_src,
                    },
                    crate::project::TargetRecord {
                        name:              "hello".into(),
                        kinds:             vec![TargetKind::Example],
                        required_features: vec![],
                        src_path:          example_src,
                    },
                ],
                publish: PublishPolicy::Never,
            };
            let mut packages = HashMap::new();
            packages.insert(record_id, record);

            let workspace_metadata = WorkspaceMetadata {
                declared_checkout_root: project_path.clone(),
                target_directory: AbsolutePath::from(project_path.as_path().join("target")),
                packages,
                fingerprint: fake_fingerprint(),
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            };
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("lock test store")
                .next_generation(&project_path);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root: project_path.clone(),
                generation,
                result: Ok(workspace_metadata),
            });

            let cargo = app
                .project_list
                .rust_info_at_path(project_path.as_path())
                .map(|r| r.cargo.clone())
                .expect("test project should have Rust info after metadata update");
            assert!(
                cargo.types().contains(&crate::project::ProjectType::Binary),
                "Bin TargetKind → ProjectType::Binary stamped from metadata"
            );
            assert_eq!(
                cargo.example_count(),
                1,
                "Example TargetKind populates Cargo.examples"
            );
            assert_eq!(
                cargo.publish_status(),
                PublishStatus::NotPublishable,
                "After metadata arrives, Cargo::publish_status returns \
                 PublishStatus::NotPublishable for PublishPolicy::Never"
            );
        }

        #[test]
        fn apply_lint_config_change_fans_out_to_inflight_scan_and_selection() {
            let project = make_project(Some("demo"), "~/demo");
            let project_path = project.path().clone();
            let mut app = make_app(&[project]);

            // Seed a real project-model running lint so we can prove the orchestrator
            // clears project lint state and reconciles the toast from it.
            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   project_path,
                status: LintStatus::Running(
                    parse_ts("2026-03-30T14:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });
            assert!(!app.lint.running_toast_is_empty());

            // App-shell scan state: capture the pre-call generation.
            let gen_before = app.scan.generation();

            // Selection: replace fit_widths with a sentinel generation so we
            // can prove reset_fit_widths fired (reset re-seeds with
            // `generation: u64::MAX`, which is the construct-time default).
            {
                let widths = app.project_list.fit_widths_mut();
                widths.generation = 0;
            }
            assert_eq!(app.project_list.cached_fit_widths.generation, 0);

            let cargo_port_config = app.config.current().clone();
            app.apply_lint_config_change(&cargo_port_config);

            // Projection: running-lint paths cleared, lint runtime present
            // (re-spawned).
            assert!(
                app.lint.running_toast_is_empty(),
                "apply_lint_config_change must clear running lint projection"
            );
            // Scan: data_generation bumped exactly once.
            assert_eq!(
                app.scan.generation(),
                gen_before + 1,
                "apply_lint_config_change must bump data_generation"
            );
            // Selection: fit_widths reset (back to construct-time sentinel).
            assert_eq!(
                app.project_list.cached_fit_widths.generation,
                u64::MAX,
                "apply_lint_config_change must reset fit_widths"
            );
        }
    }
    mod worktrees {
        use std::collections::BTreeMap;
        use std::collections::HashMap;

        use cargo_metadata::PackageId;
        use cargo_metadata::TargetKind;
        use cargo_metadata::semver::Version;
        use notify::event::DataChange;
        use notify::event::EventKind;
        use notify::event::ModifyKind;

        use super::FocusedDismissal;
        use super::*;
        use crate::config::DiscoveryLint;
        use crate::config::LintIndicator;
        use crate::lint;
        use crate::lint::LintRunPhase;
        use crate::lint::LintTriggerDecision;
        use crate::project::FileStamp;
        use crate::project::ManifestDescription;
        use crate::project::ManifestFingerprint;
        use crate::project::ManifestHomepage;
        use crate::project::ManifestLicense;
        use crate::project::ManifestRepository;
        use crate::project::PackageRecord;
        use crate::project::PublishPolicy;
        use crate::project::TargetRecord;
        use crate::project::TargetSizeMeasurement;
        use crate::project::WorkspaceMetadata;
        use crate::tui::keymap::TargetsAction;
        use crate::tui::panes;
        use crate::tui::panes::PackageContent;
        use crate::tui::panes::TargetsContent;
        fn metadata_with_example(
            root: &AbsolutePath,
            package_name: &str,
            example_name: &str,
        ) -> WorkspaceMetadata {
            let target = TargetRecord {
                name:              example_name.to_string(),
                kinds:             vec![TargetKind::Example],
                src_path:          AbsolutePath::from(
                    root.as_path()
                        .join("examples")
                        .join(format!("{example_name}.rs")),
                ),
                required_features: Vec::new(),
            };
            let package = PackageRecord {
                name:          package_name.to_string(),
                version:       Version::new(0, 1, 0),
                edition:       "2021".to_string(),
                description:   ManifestDescription::Unreported,
                license:       ManifestLicense::Unreported,
                homepage:      ManifestHomepage::Unreported,
                repository:    ManifestRepository::Unreported,
                manifest_path: AbsolutePath::from(root.as_path().join("Cargo.toml")),
                targets:       vec![target],
                publish:       PublishPolicy::Any,
            };
            let mut packages = HashMap::new();
            packages.insert(
                PackageId {
                    repr: format!("{package_name}-{}", root.display()),
                },
                package,
            );

            WorkspaceMetadata {
                declared_checkout_root: root.clone(),
                target_directory: AbsolutePath::from(root.as_path().join("target")),
                packages,
                fingerprint: ManifestFingerprint {
                    manifest:       FileStamp {
                        content_hash: [0_u8; 32],
                    },
                    lockfile:       None,
                    rust_toolchain: None,
                    configs:        BTreeMap::new(),
                },
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            }
        }

        fn metadata_with_member_packages(
            workspace_root: &AbsolutePath,
            members: &[(&str, &AbsolutePath)],
        ) -> WorkspaceMetadata {
            let packages = members
                .iter()
                .map(|(name, member_root)| {
                    let example_name = format!("{name}_example");
                    let package = PackageRecord {
                        name:          (*name).to_string(),
                        version:       Version::new(0, 1, 0),
                        edition:       "2021".to_string(),
                        description:   ManifestDescription::Unreported,
                        license:       ManifestLicense::Unreported,
                        homepage:      ManifestHomepage::Unreported,
                        repository:    ManifestRepository::Unreported,
                        manifest_path: AbsolutePath::from(member_root.as_path().join("Cargo.toml")),
                        targets:       vec![TargetRecord {
                            name:              example_name.clone(),
                            kinds:             vec![TargetKind::Example],
                            src_path:          AbsolutePath::from(
                                member_root
                                    .as_path()
                                    .join("examples")
                                    .join(format!("{example_name}.rs")),
                            ),
                            required_features: Vec::new(),
                        }],
                        publish:       PublishPolicy::Any,
                    };
                    (
                        PackageId {
                            repr: format!("{name}-{}", member_root.display()),
                        },
                        package,
                    )
                })
                .collect();

            WorkspaceMetadata {
                declared_checkout_root: workspace_root.clone(),
                target_directory: AbsolutePath::from(workspace_root.as_path().join("target")),
                packages,
                fingerprint: ManifestFingerprint {
                    manifest:       FileStamp {
                        content_hash: [0_u8; 32],
                    },
                    lockfile:       None,
                    rust_toolchain: None,
                    configs:        BTreeMap::new(),
                },
                out_of_tree_target_bytes: TargetSizeMeasurement::InTreeTarget,
            }
        }

        fn deliver_metadata(app: &mut App, metadata: WorkspaceMetadata) {
            let workspace_root = metadata.declared_checkout_root.clone();
            let generation = app
                .scan
                .metadata_store_handle()
                .lock()
                .expect("lock metadata store")
                .next_generation(&workspace_root);
            app.handle_bg_msg(BackgroundMsg::CargoMetadata {
                workspace_root,
                generation,
                result: Ok(metadata),
            });
        }

        #[test]
        fn cargo_metadata_arrival_adds_new_workspace_member_row() {
            let workspace_root = test_path("/__cargo_port_never_real/hana");
            let existing_member = test_path("/__cargo_port_never_real/hana/crates/hana");
            let new_member = test_path("/__cargo_port_never_real/hana/demos/wasm_node_demo");
            let root = make_workspace_with_members(
                Some("hana"),
                "/__cargo_port_never_real/hana",
                vec![inline_group(vec![make_member(
                    Some("hana"),
                    "/__cargo_port_never_real/hana/crates/hana",
                )])],
            );
            let mut app = make_app(&[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);

            deliver_metadata(
                &mut app,
                metadata_with_member_packages(
                    &workspace_root,
                    &[("hana", &existing_member), ("wasm_node_demo", &new_member)],
                ),
            );

            assert!(
                app.project_list
                    .is_workspace_member_path(new_member.as_path()),
                "new metadata member should be part of the workspace tree"
            );
            let info = app
                .project_list
                .rust_info_at_path(new_member.as_path())
                .expect("new member should have Rust info");
            assert_eq!(
                info.cargo.example_count(),
                1,
                "new member should get example targets from the same metadata payload"
            );
            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|line| line.contains("demos (1)")),
                "new member should render under its grouped folder without manual refresh: {rendered:?}"
            );
        }

        #[test]
        fn cargo_metadata_arrival_adds_new_linked_workspace_member_row() {
            let primary = make_workspace_raw(
                Some("hana"),
                "/__cargo_port_never_real/hana",
                vec![inline_group(vec![make_member(
                    Some("hana"),
                    "/__cargo_port_never_real/hana/crates/hana",
                )])],
                None,
            );
            let linked = make_workspace_raw_with_primary(
                Some("hana"),
                "/__cargo_port_never_real/hana_feature",
                vec![inline_group(vec![make_member(
                    Some("hana"),
                    "/__cargo_port_never_real/hana_feature/crates/hana",
                )])],
                Some("hana_feature"),
                Some("/__cargo_port_never_real/hana"),
            );
            let root = make_workspace_worktrees_item(primary, vec![linked]);
            let linked_root = test_path("/__cargo_port_never_real/hana_feature");
            let existing_member = test_path("/__cargo_port_never_real/hana_feature/crates/hana");
            let new_member =
                test_path("/__cargo_port_never_real/hana_feature/demos/wasm_node_demo");
            let mut app = make_app(&[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.project_list
                .expanded
                .expand(ExpandKey::Worktree(0, 1), 0);

            deliver_metadata(
                &mut app,
                metadata_with_member_packages(
                    &linked_root,
                    &[("hana", &existing_member), ("wasm_node_demo", &new_member)],
                ),
            );

            assert!(
                app.project_list
                    .is_workspace_member_path(new_member.as_path()),
                "new metadata member should be part of the linked workspace tree"
            );
            let info = app
                .project_list
                .rust_info_at_path(new_member.as_path())
                .expect("new linked member should have Rust info");
            assert_eq!(
                info.cargo.example_count(),
                1,
                "new linked member should get example targets from the same metadata payload"
            );
            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|line| line.contains("demos (1)")),
                "linked workspace should render the new member group without manual refresh: {rendered:?}"
            );
        }

        #[test]
        fn detail_cache_separates_root_and_worktree_rows_with_same_path() {
            let primary_ws = make_workspace_raw(
                None,
                "~/ws",
                vec![inline_group(vec![make_member(Some("a"), "~/ws/a")])],
                None,
            );
            let linked_ws = make_workspace_raw(
                None,
                "~/ws_feat",
                vec![inline_group(vec![make_member(Some("b"), "~/ws_feat/b")])],
                Some("ws_feat"),
            );
            let root = make_workspace_worktrees_item(primary_ws, vec![linked_ws]);

            let mut app = make_app(&[make_workspace_project(None, "~/ws")]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;
            apply_items(&mut app, &[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.ensure_visible_rows_cached();

            app.project_list
                .lint_at_path_mut(&test_path("~/ws"))
                .unwrap()
                .set_status(LintStatus::Passed(parse_ts("2026-03-30T14:22:18-05:00")));
            app.project_list
                .lint_at_path_mut(&test_path("~/ws_feat"))
                .unwrap()
                .set_status(LintStatus::Failed(parse_ts("2026-03-30T15:22:18-05:00")));

            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();
            let root_worktrees = app.panes.git.content().map(|g| g.worktrees.clone());
            assert_eq!(root_worktrees.as_ref().map(Vec::len), Some(2));
            assert_eq!(
                root_worktrees
                    .as_ref()
                    .and_then(|wts| wts.get(1))
                    .map(|wt| wt.name.as_str()),
                Some("ws_feat")
            );

            app.project_list.set_cursor(1);
            app.sync_selected_project();
            app.ensure_detail_cached();
            assert_eq!(app.panes.git.content().map(|g| g.worktrees.len()), Some(0));
        }

        #[test]
        fn workspace_worktree_group_root_uses_worktree_group_title() {
            let primary_ws = make_workspace_raw(Some("bevy_brp"), "~/rust/bevy_brp", vec![], None);
            let linked_ws = make_workspace_raw(
                Some("bevy_brp_style_fix"),
                "~/rust/bevy_brp_style_fix",
                vec![],
                Some("bevy_brp_style_fix"),
            );
            let root = make_workspace_worktrees_item(primary_ws, vec![linked_ws]);

            let mut app = make_app(&[]);
            apply_items(&mut app, &[root]);
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            assert_eq!(package.title, "Worktree Group");
            assert_eq!(package.name, "bevy_brp");
            assert_eq!(
                panes::DetailField::Targets.package_value(package),
                "workspace"
            );
            assert_eq!(
                package.worktree_group_summary.as_ref().map(|s| s.worktrees),
                Some(2)
            );
            assert_eq!(
                package.worktree_group_summary.as_ref().map(|s| s.deleted),
                Some(0)
            );

            let rows = panes::package_rows_from_data(package);
            assert_eq!(
                &rows[..6],
                &[
                    panes::PackageRow::Description,
                    panes::PackageRow::Section(panes::PackageSection::WorktreeGroupSummary),
                    panes::PackageRow::Field(panes::DetailField::Worktrees),
                    panes::PackageRow::Field(panes::DetailField::Lint),
                    panes::PackageRow::Field(panes::DetailField::Ci),
                    panes::PackageRow::Section(panes::PackageSection::PrimaryWorkspace),
                ]
            );
        }

        #[test]
        fn workspace_worktree_group_root_targets_include_each_checkout() {
            let primary_ws = make_workspace_raw(Some("hana"), "/tmp/hana", vec![], None);
            let linked_ws = make_workspace_raw(
                Some("hana"),
                "/tmp/hana_style_fix",
                vec![],
                Some("hana_style_fix"),
            );
            let root = make_workspace_worktrees_item(primary_ws, vec![linked_ws]);
            let primary_path = test_path("/tmp/hana");
            let linked_path = test_path("/tmp/hana_style_fix");

            let mut app = make_app(&[]);
            apply_items(&mut app, &[root]);
            {
                let handle = app.scan.metadata_store_handle();
                let mut store = handle.lock().expect("lock test store");
                store.upsert(metadata_with_example(&primary_path, "hana", "showcase"));
                store.upsert(metadata_with_example(&linked_path, "hana", "showcase"));
            }

            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let TargetsContent::Available(targets) = app.panes.targets.content() else {
                panic!("targets pane content");
            };
            let labels: Vec<String> = targets
                .examples
                .iter()
                .map(|entry| entry.source.label().to_string())
                .collect();
            assert_eq!(labels, vec!["hana/hana", "hana_style_fix/hana"]);

            let project_paths: Vec<String> = targets
                .examples
                .iter()
                .map(|entry| entry.project_path.display().to_string())
                .collect();
            assert_eq!(
                project_paths,
                vec![
                    primary_path.display().to_string(),
                    linked_path.display().to_string(),
                ]
            );
            assert!(
                targets
                    .examples
                    .iter()
                    .all(|entry| entry.package_name == "hana")
            );

            tui_test_support::draw_pane(&mut app, PaneId::Targets, 80)
                .expect("draw the target rows before launch");
            app.panes.targets.viewport.set_pos(1);
            panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut app);
            let pending = app
                .inflight
                .take_pending_example_run()
                .expect("example run should be pending");
            assert_eq!(pending.abs_path, linked_path.display().to_string());
            assert_eq!(
                pending.cargo_package_invocation,
                panes::CargoPackageInvocation::Named("hana".to_string())
            );
            assert!(pending.build_mode.is_release());
        }

        #[test]
        fn workspace_root_target_launch_selects_owning_package() {
            let workspace_root = test_path("/__cargo_port_never_real/hana");
            let hana_member = test_path("/__cargo_port_never_real/hana/crates/hana");
            let demo_member = test_path("/__cargo_port_never_real/hana/demos/wasm_node_demo");
            let root = make_workspace_with_members(
                Some("hana"),
                "/__cargo_port_never_real/hana",
                vec![
                    inline_group(vec![make_member(
                        Some("hana"),
                        "/__cargo_port_never_real/hana/crates/hana",
                    )]),
                    inline_group(vec![make_member(
                        Some("wasm_node_demo"),
                        "/__cargo_port_never_real/hana/demos/wasm_node_demo",
                    )]),
                ],
            );
            let mut app = make_app(&[root]);

            deliver_metadata(
                &mut app,
                metadata_with_member_packages(
                    &workspace_root,
                    &[("hana", &hana_member), ("wasm_node_demo", &demo_member)],
                ),
            );
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let TargetsContent::Available(targets_data) = app.panes.targets.content() else {
                panic!("workspace targets should be loaded");
            };
            let target_index = targets_data
                .examples
                .iter()
                .position(|entry| entry.package_name == "wasm_node_demo")
                .expect("member example should be listed");
            tui_test_support::draw_pane(&mut app, PaneId::Targets, 80)
                .expect("draw the target rows before launch");
            app.panes.targets.viewport.set_pos(target_index);
            panes::dispatch_targets_action(TargetsAction::ReleaseBuild, &mut app);

            let pending = app
                .inflight
                .take_pending_example_run()
                .expect("example run should be pending");
            assert_eq!(pending.abs_path, workspace_root.display().to_string());
            assert_eq!(
                pending.cargo_package_invocation,
                panes::CargoPackageInvocation::Named("wasm_node_demo".to_string())
            );
        }

        #[test]
        fn package_worktree_group_root_reverts_to_package_after_linked_dismissed() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("cargo-mend");
            let linked_dir = tmp.path().join("cargo-mend_style_fix");
            std::fs::create_dir_all(&primary_dir).expect("create test directory");
            std::fs::create_dir_all(&linked_dir).expect("create test directory");

            let primary_path = primary_dir.to_string_lossy().to_string();
            let linked_path = linked_dir.to_string_lossy().to_string();
            let root = make_package_worktrees_item(
                make_package_raw(Some("cargo-mend"), &primary_path, None),
                vec![make_package_raw(
                    Some("cargo-mend"),
                    &linked_path,
                    Some("cargo-mend_style_fix"),
                )],
            );

            let mut app = make_app(&[root]);
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();
            assert!(
                matches!(app.panes.package.content(), PackageContent::Selected(p) if p.title == "Worktree Group")
            );
            assert_eq!(app.panes.git.content().map(|g| g.worktrees.len()), Some(2));

            assert!(app.expand(), "root worktree group should expand");
            app.ensure_visible_rows_cached();
            std::fs::remove_dir_all(&linked_dir).expect("remove test directory");
            app.handle_disk_usage(Path::new(&linked_path), 0);
            app.ensure_visible_rows_cached();

            app.project_list.set_cursor(2);
            let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
                panic!("deleted linked worktree should be dismissable");
            };
            app.dismiss(target);
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            assert_eq!(package.title, "Package");
            assert_eq!(package.name, "cargo-mend");
            assert!(package.worktree_group_summary.is_none());
            assert_eq!(app.panes.git.content().map(|g| g.worktrees.len()), Some(0));
        }

        #[test]
        fn worktree_group_summary_counts_visible_and_deleted_entries() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("cargo-mend"), "~/rust/cargo-mend", None),
                vec![make_package_raw(
                    Some("cargo-mend"),
                    "~/rust/cargo-mend_style_fix",
                    Some("cargo-mend_style_fix"),
                )],
            );

            let mut app = make_app(&[root]);
            (app.project_list
                .at_path_mut(test_path("~/rust/cargo-mend_style_fix").as_path())
                .expect_found("linked worktree should exist"))
            .visibility = Deleted;
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let PackageContent::Selected(package) = app.panes.package.content() else {
                panic!("package pane content");
            };
            assert_eq!(package.title, "Worktree Group");
            assert_eq!(
                package.worktree_group_summary.as_ref().map(|s| s.worktrees),
                Some(1)
            );
            assert_eq!(
                package.worktree_group_summary.as_ref().map(|s| s.deleted),
                Some(1)
            );

            let rows = panes::package_rows_from_data(package);
            assert_eq!(
                &rows[..7],
                &[
                    panes::PackageRow::Description,
                    panes::PackageRow::Section(panes::PackageSection::WorktreeGroupSummary),
                    panes::PackageRow::Field(panes::DetailField::Worktrees),
                    panes::PackageRow::Field(panes::DetailField::DeletedWorktrees),
                    panes::PackageRow::Field(panes::DetailField::Lint),
                    panes::PackageRow::Field(panes::DetailField::Ci),
                    panes::PackageRow::Section(panes::PackageSection::PrimaryPackage),
                ]
            );
        }

        #[test]
        fn dismissed_linked_worktree_is_omitted_from_group_git_summary() {
            let root = make_package_worktrees_item(
                make_package_raw(Some("cargo-mend"), "~/rust/cargo-mend", None),
                vec![
                    make_package_raw(
                        Some("cargo-mend"),
                        "~/rust/cargo-mend_style_fix",
                        Some("cargo-mend_style_fix"),
                    ),
                    make_package_raw(
                        Some("cargo-mend"),
                        "~/rust/cargo-mend_old_fix",
                        Some("cargo-mend_old_fix"),
                    ),
                ],
            );

            let mut app = make_app(&[root]);
            let dismissed_path = test_path("~/rust/cargo-mend_old_fix");
            (app.project_list
                .at_path_mut(dismissed_path.as_path())
                .expect_found("dismissed worktree should exist"))
            .visibility = Dismissed;
            app.project_list.set_cursor(0);
            app.sync_selected_project();
            app.ensure_detail_cached();

            let git = app.panes.git.content().unwrap();
            let names: Vec<&str> = git.worktrees.iter().map(|wt| wt.name.as_str()).collect();
            assert_eq!(names, vec!["cargo-mend", "cargo-mend_style_fix"]);
            assert!(
                matches!(app.panes.package.content(), PackageContent::Selected(p) if p.title == "Worktree Group")
            );
        }

        #[test]
        fn linked_worktree_entry_builds_detail_for_selected_row() {
            let primary_ws = make_workspace_raw(
                Some("cargo-port"),
                "~/rust/cargo-port",
                vec![inline_group(vec![make_member(
                    Some("cargo-port"),
                    "~/rust/cargo-port/crates/cargo-port",
                )])],
                None,
            );
            let linked_ws = make_workspace_raw_with_primary(
                Some("cargo-port_speedup"),
                "~/rust/cargo-port_speedup",
                vec![inline_group(vec![make_member(
                    Some("cargo-port"),
                    "~/rust/cargo-port_speedup/crates/cargo-port",
                )])],
                Some("cargo-port_speedup"),
                Some("~/rust/cargo-port"),
            );
            let root = make_workspace_worktrees_item(primary_ws, vec![linked_ws.clone()]);

            let mut app = make_app(&[]);
            apply_items(&mut app, &[root]);
            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.ensure_visible_rows_cached();

            assert_eq!(
                app.visible_rows(),
                vec![
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                ]
            );

            app.project_list.set_cursor(2);
            app.sync_selected_project();
            app.ensure_detail_cached();

            assert_eq!(
                app.project_list
                    .selected_project_path()
                    .map(Path::to_path_buf),
                Some(linked_ws.path().to_path_buf())
            );
            assert!(
                matches!(app.panes.package.content(), PackageContent::Selected(p) if p.path == "~/rust/cargo-port_speedup")
            );
            assert!(
                app.tabbable_panes().contains(&PaneId::Package),
                "linked worktree selection should expose the package pane"
            );
        }

        #[test]
        fn disk_rollup_deduplicates_primary_worktree_path() {
            let root = make_package_worktrees_item(
                make_package_raw(None, "~/ws", None),
                vec![make_package_raw(None, "~/ws_feat", Some("ws_feat"))],
            );

            let mut app = make_app(&[make_project(None, "~/ws")]);
            apply_items(&mut app, &[root]);
            app.handle_disk_usage(test_path("~/ws").as_path(), 15);
            app.handle_disk_usage(test_path("~/ws_feat").as_path(), 21);

            assert_eq!(app.project_list[0].disk_usage_bytes(), Some(36));
            assert_eq!(
                panes::formatted_disk_for_item(&app.project_list[0].root_item),
                crate::tui::render::format_bytes(36)
            );
        }

        #[test]
        fn handle_project_discovered_deduplicates_by_path() {
            let mut app = make_app(&[]);

            let pkg1 = RootItem::Rust(RustProject::Package(make_package_raw(
                Some("foo"),
                "/abs/foo",
                None,
            )));
            let pkg2 = RootItem::Rust(RustProject::Package(make_package_raw(
                Some("foo"),
                "/abs/foo",
                None,
            )));
            let pkg3 = RootItem::Rust(RustProject::Package(make_package_raw(
                Some("bar"),
                "/abs/bar",
                None,
            )));

            app.handle_project_discovered(pkg1);
            app.handle_project_discovered(pkg2);
            app.handle_project_discovered(pkg3);
            assert_eq!(app.project_list.len(), 2);
        }

        #[test]
        fn handle_project_discovered_inserts_new_root_in_sorted_position() {
            let mut app = make_app(&[
                make_project(Some("cargo-mend"), "~/rust/cargo-mend"),
                make_project(Some("cargo-port"), "~/rust/cargo-port"),
                make_project(Some("rust-template"), "~/rust/rust-template"),
            ]);

            assert!(app.handle_project_discovered(make_project(
                Some("cache-apt-pkgs-action"),
                "~/rust/cache-apt-pkgs-action",
            )));

            let actual: Vec<_> = app
                .project_list
                .iter()
                .map(|entry| entry.root_item.path())
                .collect();
            assert_eq!(
                actual,
                vec![
                    test_path("~/rust/cache-apt-pkgs-action").as_path(),
                    test_path("~/rust/cargo-mend").as_path(),
                    test_path("~/rust/cargo-port").as_path(),
                    test_path("~/rust/rust-template").as_path(),
                ]
            );
        }

        fn lint_registration_app(
            projects: &[RootItem],
            include: &str,
            on_discovery: DiscoveryLint,
        ) -> TestApp {
            let mut cargo_port_config = CargoPortConfig::default();
            cargo_port_config.lint.enabled = LintIndicator::Enabled;
            cargo_port_config.lint.include = vec![include.to_string()];
            cargo_port_config.lint.on_discovery = on_discovery;
            cargo_port_config.lint.commands = vec![crate::config::LintCommandConfig {
                name:    "echo".to_string(),
                command: "echo lint ok".to_string(),
            }];
            make_app_with_lint_runtime(projects, &cargo_port_config)
        }

        fn expect_registered_project_lints_after_edit(app: &mut App, project_dir: &Path) {
            let LintTriggerDecision::Trigger(trigger) = lint::classify_event_path(
                project_dir,
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                &project_dir.join("src").join("lib.rs"),
            ) else {
                panic!("lint trigger should classify test edit");
            };
            app.lint
                .runtime()
                .expect("lint runtime fixture should own runtime")
                .lint_trigger(trigger);

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let message = app
                    .background
                    .background_receiver()
                    .recv_deadline(deadline)
                    .expect("registered project should finish linting");
                app.handle_bg_msg(message);
                if matches!(
                    crate::tui::state::Lint::status_for_path(&app.project_list, project_dir),
                    LintStatus::Passed(_)
                ) {
                    break;
                }
            }
        }

        #[test]
        fn handle_project_discovered_registers_new_root_with_lint_runtime() {
            let project_dir = tempfile::tempdir().expect("create test tempdir");
            std::fs::create_dir_all(project_dir.path().join("src")).expect("create test directory");
            std::fs::write(
                project_dir.path().join("Cargo.toml"),
                manifest_contents("new_worktree", false),
            )
            .expect("write test file");
            std::fs::write(
                project_dir.path().join("src").join("lib.rs"),
                "pub fn demo() {}\n",
            )
            .expect("write test file");
            let mut app = lint_registration_app(
                &[],
                &project_dir.path().to_string_lossy(),
                DiscoveryLint::Deferred,
            );
            assert!(app.handle_project_discovered(item_from_project_dir(project_dir.path())));
            expect_registered_project_lints_after_edit(&mut app, project_dir.path());
            drop(app);
        }

        #[test]
        fn handle_project_discovered_registers_arbitrary_named_worktree_with_primary_lint_filter() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_hana");
            let linked_dir = tmp.path().join("test");
            init_git_project(&primary_dir, "bevy_hana", false);
            add_git_worktree(&primary_dir, &linked_dir, "test/bevy_hana");
            let primary_item = item_from_project_dir(&primary_dir);
            let mut app =
                lint_registration_app(&[primary_item], "bevy_hana", DiscoveryLint::Immediate);

            assert!(app.handle_project_discovered(item_from_project_dir(&linked_dir)));
            app.lint
                .runtime()
                .expect("lint runtime fixture should own runtime")
                .assert_idle_worker_for_test(&linked_dir);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                let message = app
                    .background
                    .background_receiver()
                    .recv_deadline(deadline)
                    .expect("linked worker should publish startup status");
                assert!(
                    !matches!(&message, BackgroundMsg::LintStatus { path, .. } if path.as_path() == linked_dir)
                );
                let registered = matches!(&message, BackgroundMsg::LintStartupStatus { path, .. } if path.as_path() == linked_dir);
                app.handle_bg_msg(message);
                if registered {
                    break;
                }
            }
            app.poll_background();
            assert!(matches!(
                crate::tui::state::Lint::status_for_path(&app.project_list, &linked_dir),
                LintStatus::NoLog
            ));
            expect_registered_project_lints_after_edit(&mut app, &linked_dir);
            drop(app);
        }

        #[test]
        fn refreshed_linked_worktree_registers_lint_after_stale_discovery() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_hana");
            let linked_dir = tmp.path().join("test");
            init_git_project(&primary_dir, "bevy_hana", false);
            add_git_worktree(&primary_dir, &linked_dir, "test/bevy_hana");
            let primary_item = item_from_project_dir(&primary_dir);
            let mut app =
                lint_registration_app(&[primary_item], "bevy_hana", DiscoveryLint::Deferred);

            let linked_path = linked_dir.to_string_lossy().to_string();
            let stale_discovery = RootItem::Rust(RustProject::Package(make_package_raw(
                Some("test"),
                &linked_path,
                None,
            )));
            assert!(app.handle_project_discovered(stale_discovery));
            assert!(app.handle_project_refreshed(item_from_project_dir(&linked_dir)));
            expect_registered_project_lints_after_edit(&mut app, &linked_dir);
            drop(app);
        }

        #[test]
        fn handle_project_discovered_creates_worktree_group_from_single_primary() {
            for kind in [WorktreeProjectKind::Package, WorktreeProjectKind::Workspace] {
                expect_synthetic_discovery_creates_group(kind);
            }
        }

        #[test]
        fn handle_project_discovered_slots_new_worktree_into_existing_group() {
            for kind in [WorktreeProjectKind::Package, WorktreeProjectKind::Workspace] {
                expect_synthetic_discovery_appends_existing_group(kind);
            }
        }

        #[test]
        fn background_discovery_from_real_worktree_creates_group() {
            for kind in [WorktreeProjectKind::Package, WorktreeProjectKind::Workspace] {
                expect_real_discovery_creates_group(kind);
            }
        }

        #[test]
        fn discovered_workspace_worktree_with_members_expands_as_worktree_then_workspace() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_test");
            init_workspace_git_project_with_member(&primary_dir, "bevy_brp", "extras");

            let primary_item = item_from_project_dir(&primary_dir);
            let mut app = make_app(&[primary_item]);

            add_git_worktree(&primary_dir, &linked_dir, "test/brp");
            let linked_item =
                discover_project_for_test(&linked_dir, "linked worktree should be discoverable");
            assert!(
                app.handle_bg_msg(BackgroundMsg::ProjectDiscovered { item: linked_item }),
                "discovery should request a derived-state rebuild"
            );

            let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                panic!("expected discovered workspace worktree to form a worktree group");
            };
            assert_eq!(group.linked.len(), 1);
            let RustProject::Workspace(linked_ws) = &group.linked[0] else {
                panic!("linked entry should be a workspace");
            };
            assert!(
                linked_ws.has_members(),
                "linked workspace worktree should arrive with member groups populated"
            );

            app.project_list.set_cursor(0);
            assert!(app.expand(), "root should expand into worktree entries");
            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                ]
            );

            app.project_list.set_cursor(2);
            assert!(
                app.expand(),
                "linked workspace worktree should expand into its workspace members"
            );
            app.ensure_visible_rows_cached();
            assert!(
                app.visible_rows().iter().any(|row| matches!(
                    row,
                    VisibleRow::WorktreeMember {
                        node_index: 0,
                        worktree_index: 1,
                        ..
                    }
                )),
                "expanded linked workspace worktree should show member rows"
            );
        }

        #[test]
        fn expanded_workspace_root_discovery_immediately_renders_primary_workspace_and_linked_row()
        {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_test");
            init_workspace_git_project_with_member(&primary_dir, "bevy_brp", "extras");

            let mut primary_item = item_from_project_dir(&primary_dir);
            let RootItem::Rust(RustProject::Workspace(primary_ws)) = &mut primary_item else {
                panic!("expected primary workspace root item");
            };
            *primary_ws.groups_mut() = vec![inline_group(vec![make_member(
                Some("extras"),
                &primary_dir.join("extras").to_string_lossy(),
            )])];
            let mut app = make_app(&[]);
            apply_items(&mut app, &[primary_item]);

            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::Member {
                        node_index:   0,
                        group_index:  0,
                        member_index: 0,
                    },
                ]
            );

            add_git_worktree(&primary_dir, &linked_dir, "test/brp");
            let linked_item =
                discover_project_for_test(&linked_dir, "linked worktree should be discoverable");
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ProjectDiscovered { item: linked_item },
            );

            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeMember {
                        node_index:     0,
                        worktree_index: 0,
                        group_index:    0,
                        member_index:   0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                ],
                "discovering a linked workspace worktree while the primary root is expanded should preserve the primary workspace subtree immediately"
            );

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered
                    .iter()
                    .any(|row| row.contains("bevy_brp") && row.contains(":2")),
                "root row should still render the worktree badge after discovery: {rendered:?}"
            );
            assert!(
                rendered.iter().any(|row| row.contains("bevy_brp_test")),
                "linked worktree row should render immediately without a collapse/expand cycle: {rendered:?}"
            );
            assert!(
                rendered.iter().any(|row| row.contains("extras")),
                "primary workspace member rows should remain visible after the root becomes a worktree group: {rendered:?}"
            );
        }

        #[test]
        fn stale_workspace_regroup_immediately_renders_primary_workspace_and_linked_row() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("bevy_brp");
            let linked_dir = tmp.path().join("bevy_brp_test");
            init_workspace_git_project_with_member(&primary_dir, "bevy_brp", "extras");

            let mut primary_item = item_from_project_dir(&primary_dir);
            let RootItem::Rust(RustProject::Workspace(primary_ws)) = &mut primary_item else {
                panic!("expected primary workspace root item");
            };
            *primary_ws.groups_mut() = vec![inline_group(vec![make_member(
                Some("extras"),
                &primary_dir.join("extras").to_string_lossy(),
            )])];
            let mut app = make_app(&[]);
            apply_items(&mut app, &[primary_item]);

            app.project_list.expanded.expand(ExpandKey::Node(0), 0);
            app.ensure_visible_rows_cached();
            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::Member {
                        node_index:   0,
                        group_index:  0,
                        member_index: 0,
                    },
                ]
            );

            add_git_worktree(&primary_dir, &linked_dir, "test/brp");
            let stale_discovery = RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                Some("bevy_brp"),
                &linked_dir.to_string_lossy(),
                Vec::new(),
                None,
            )));
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ProjectDiscovered {
                    item: stale_discovery,
                },
            );

            let refreshed = item_from_project_dir(&linked_dir);
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ProjectRefreshed { item: refreshed },
            );

            assert_eq!(
                app.visible_rows(),
                &[
                    VisibleRow::Root { node_index: 0 },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 0,
                    },
                    VisibleRow::WorktreeMember {
                        node_index:     0,
                        worktree_index: 0,
                        group_index:    0,
                        member_index:   0,
                    },
                    VisibleRow::WorktreeEntry {
                        node_index:     0,
                        worktree_index: 1,
                    },
                ],
                "refresh regroup should preserve the expanded primary workspace subtree immediately"
            );

            let rendered = rendered_root_name_cells(&mut app);
            assert!(
                rendered.iter().any(|row| row.contains("bevy_brp_test")),
                "regrouped linked worktree row should render immediately without a collapse/expand cycle: {rendered:?}"
            );
            assert!(
                rendered.iter().any(|row| row.contains("extras")),
                "regrouped primary workspace member rows should remain visible: {rendered:?}"
            );
        }

        #[test]
        fn background_discovery_from_real_worktree_appends_existing_group() {
            for kind in [WorktreeProjectKind::Package, WorktreeProjectKind::Workspace] {
                expect_real_discovery_appends_existing_group(kind);
            }
        }

        #[test]
        fn refreshed_worktree_metadata_regroups_stale_top_level_discovery() {
            for kind in [WorktreeProjectKind::Workspace, WorktreeProjectKind::Package] {
                expect_refresh_regroups_stale_top_level_discovery(kind);
            }
        }

        #[test]
        fn refreshed_worktree_metadata_appends_into_existing_group() {
            for kind in [WorktreeProjectKind::Workspace, WorktreeProjectKind::Package] {
                expect_refresh_appends_stale_discovery_into_existing_group(kind);
            }
        }

        #[test]
        fn refreshed_linked_worktree_preserves_lint_status() {
            let primary_path = "~/ws";
            let linked_path = "~/ws_feat";
            let root = make_package_worktrees_item(
                make_package_raw_with_primary(Some("ws"), primary_path, None, Some(primary_path)),
                vec![make_package_raw_with_primary(
                    Some("ws"),
                    linked_path,
                    Some("ws_feat"),
                    Some(primary_path),
                )],
            );
            let linked_abs = test_path(linked_path);
            let mut app = make_app(&[root]);
            app.config.current_mut().lint.enabled = LintIndicator::Enabled;

            app.handle_bg_msg(BackgroundMsg::LintStatus {
                path:   linked_abs,
                status: LintStatus::Running(
                    parse_ts("2026-03-30T16:22:18-05:00"),
                    LintRunPhase::Executing,
                ),
                origin: LintRunOrigin::Normal,
            });

            let refreshed = RootItem::Rust(RustProject::Package(make_package_raw_with_primary(
                Some("ws"),
                linked_path,
                Some("ws_feat"),
                Some(primary_path),
            )));
            assert!(app.handle_bg_msg(BackgroundMsg::ProjectRefreshed { item: refreshed }));

            let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                panic!("expected worktree group");
            };
            assert!(matches!(
                group.lint_status_for_worktree(1),
                LintStatus::Running(..)
            ));
        }

        #[test]
        fn stale_discovery_refresh_then_delete_dismisses_to_root() {
            for kind in [WorktreeProjectKind::Workspace, WorktreeProjectKind::Package] {
                assert_stale_discovery_refresh_then_delete_dismisses_to_root(kind);
            }
        }

        fn assert_stale_discovery_refresh_then_delete_dismisses_to_root(kind: WorktreeProjectKind) {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join(kind.primary_name());
            let linked_dir = tmp.path().join(kind.linked_name());
            kind.init_primary_repo(&primary_dir);

            let primary_item = item_from_project_dir(&primary_dir);
            let mut app = make_app(&[primary_item]);

            add_git_worktree(
                &primary_dir,
                &linked_dir,
                &format!("test/{}", kind.branch_prefix()),
            );

            let stale_discovery = match kind {
                WorktreeProjectKind::Package => {
                    RootItem::Rust(RustProject::Package(make_package_raw(
                        Some(kind.primary_name()),
                        &linked_dir.to_string_lossy(),
                        None,
                    )))
                },
                WorktreeProjectKind::Workspace => {
                    RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                        Some(kind.primary_name()),
                        &linked_dir.to_string_lossy(),
                        Vec::new(),
                        None,
                    )))
                },
            };
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ProjectDiscovered {
                    item: stale_discovery,
                },
            );
            let refreshed = item_from_project_dir(&linked_dir);
            apply_bg_msg(
                &mut app,
                BackgroundMsg::ProjectRefreshed { item: refreshed },
            );
            assert_deleted_linked_worktree_dismisses_to_root(&mut app, &linked_dir);
        }

        #[test]
        fn background_disk_zero_from_real_package_worktree_can_be_dismissed_to_root() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("app");
            let linked_dir = tmp.path().join("app_test");
            init_git_project(&primary_dir, "app", false);
            add_git_worktree(&primary_dir, &linked_dir, "test/app");

            let primary_item = item_from_project_dir(&primary_dir);
            let linked_item = item_from_project_dir(&linked_dir);
            let mut app = make_app(&[primary_item, linked_item]);

            assert_deleted_linked_worktree_dismisses_to_root(&mut app, &linked_dir);
        }

        #[test]
        fn background_disk_zero_from_real_workspace_worktree_can_be_dismissed_to_root() {
            let tmp = tempfile::tempdir().expect("create test tempdir");
            let primary_dir = tmp.path().join("obsidian_knife");
            let linked_dir = tmp.path().join("obsidian_knife_test");
            init_git_project(&primary_dir, "obsidian_knife", true);
            add_git_worktree(&primary_dir, &linked_dir, "test/obsidian");

            let primary_item = item_from_project_dir(&primary_dir);
            let linked_item = item_from_project_dir(&linked_dir);
            let mut app = make_app(&[primary_item, linked_item]);

            assert_deleted_linked_worktree_dismisses_to_root(&mut app, &linked_dir);
        }

        #[test]
        fn handle_project_discovered_does_not_allocate_per_comparison() {
            const VISIBLE_PROJECTS: usize = 8;

            fn allocations_for_discovery(project_count: usize) -> usize {
                // Both sizes start with equivalent independent app state.
                let mut app = make_app(&[]);
                app.project_list = ProjectList::default();
                for index in 0..project_count {
                    let path = format!("/abs/project_{index:04}");
                    let mut package = make_package_raw(None, &path, None);
                    // Keep the visible-row buffer the same size in both fixtures.
                    // Dismissed roots still participate in insertion comparisons.
                    if index >= VISIBLE_PROJECTS {
                        package.visibility = Dismissed;
                    }
                    app.project_list
                        .push(RootItem::Rust(RustProject::Package(package)));
                }
                let path = format!("/abs/project_{project_count:04}");
                let newcomer =
                    RootItem::Rust(RustProject::Package(make_package_raw(None, &path, None)));
                // The new leaf sorts last, so insertion compares it with every root.
                let (inserted, allocations) =
                    test_support::count_allocations(|| app.handle_project_discovered(newcomer));
                assert!(inserted);
                assert_eq!(app.project_list.len(), project_count + 1);
                assert_eq!(app.project_list[project_count].path(), &test_path(&path));
                allocations
            }

            let small = allocations_for_discovery(VISIBLE_PROJECTS);
            let large = allocations_for_discovery(200);
            assert_eq!(
                large, small,
                "discovery allocations must not grow with comparisons"
            );
        }

        #[test]
        fn is_deleted_does_not_allocate_display_paths() {
            let mut project_list = ProjectList::default();
            for index in 0..200 {
                let path = format!("/abs/project_{index}");
                project_list.push(RootItem::Rust(RustProject::Package(make_package_raw(
                    None, &path, None,
                ))));
            }
            let target = project_list[199].path().to_path_buf();
            let visible = project_list[0].path().to_path_buf();
            let missing = Path::new("/abs/missing_project");
            (project_list
                .at_path_mut(&target)
                .expect_found("target project should exist"))
            .visibility = Deleted;
            let (deleted, allocations) = test_support::count_allocations(|| {
                (
                    project_list.is_deleted(&target),
                    project_list.is_deleted(&visible),
                    project_list.is_deleted(missing),
                )
            });
            assert_eq!(deleted, (true, false, false));
            assert_eq!(allocations, 0, "deletion lookups must borrow paths");
        }
    }

    fn test_path(path: &str) -> AbsolutePath {
        let pb = if path == "~" {
            dirs::home_dir().unwrap_or_else(|| PathBuf::from(path))
        } else if let Some(rest) = path.strip_prefix("~/") {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(rest)
        } else {
            PathBuf::from(path)
        };
        AbsolutePath::from(pb)
    }

    fn status_for(worktree_marker: Option<&str>, primary_abs_path: Option<&str>) -> WorktreeStatus {
        match (worktree_marker, primary_abs_path) {
            (None, None) => WorktreeStatus::NotGit,
            (Some(_), Some(p)) => WorktreeStatus::Linked {
                primary: test_path(p),
            },
            (None, Some(p)) => WorktreeStatus::Primary { root: test_path(p) },
            (Some(_), None) => WorktreeStatus::Linked {
                primary: test_path("~/unknown-primary"),
            },
        }
    }

    fn make_project(name: Option<&str>, path: &str) -> RootItem {
        RootItem::Rust(RustProject::Package(Package {
            path: test_path(path),
            name: name.map(String::from).into(),
            ..Package::default()
        }))
    }

    fn make_app(projects: &[RootItem]) -> App { tui_test_support::make_app(projects) }

    fn make_app_with_config(projects: &[RootItem], cargo_port_config: &CargoPortConfig) -> App {
        tui_test_support::make_app_with_config(projects, cargo_port_config)
    }

    fn make_app_with_lint_runtime(
        projects: &[RootItem],
        cargo_port_config: &CargoPortConfig,
    ) -> TestApp {
        tui_test_support::make_app_with_lint_runtime(projects, cargo_port_config)
    }

    fn set_loaded_ci(
        app: &mut App,
        path: &Path,
        runs: Vec<CiRun>,
        exhausted: bool,
        github_total: u32,
    ) {
        let entry = app
            .project_list
            .entry_containing_mut(path)
            .expect("test project should exist in project list");
        let repo = entry.git_repo.associate();
        repo.ci_data = ProjectCiData::Loaded(ProjectCiInfo {
            runs,
            github_total: GithubRunCount::Known(github_total),
            ci_pagination: CiPagination::from(exhausted),
        });
    }

    fn loaded_ci<'a>(app: &'a App, path: &Path) -> &'a ProjectCiInfo {
        match &app
            .project_list
            .entry_containing(path)
            .and_then(|entry| entry.git_repo.as_ref())
            .expect("test project should have Git repo data")
            .ci_data
        {
            ProjectCiData::Loaded(info) => info,
            ProjectCiData::Unfetched => unreachable!("test project should have loaded CI data"),
        }
    }

    struct TestRenderCtxHolder {
        ci_status_lookup: CiStatusLookup,
    }

    fn build_project_list_render_ctx_for_test<'a>(
        app: &'a App,
        holder: &'a TestRenderCtxHolder,
    ) -> PaneRenderCtx<'a> {
        PaneRenderCtx {
            color_mode:                ColorMode::Colored,
            animation_elapsed:         app.animation_started.elapsed(),
            config:                    &app.config,
            project_list:              &app.project_list,
            selected_project_path:     RenderProjectSelection::from(
                app.selected_project_path_for_render(),
            ),
            scan:                      &app.scan,
            ci_status_lookup:          &holder.ci_status_lookup,
            settings_render_inputs:    SettingsRenderPreparation::NotPrepared,
            synced_description_height: crate::tui::panes::SyncedDescriptionHeight::default(),
            empty_package_description: EmptyDescriptionBehavior::ShowPlaceholder,
            output_presentation:       crate::tui::panes::OutputPresentation::derive(
                app.inflight.owned_run().output_state(),
                app.inflight.owned_run().running_label(),
            ),
        }
    }

    #[allow(
        dead_code,
        reason = "called by tests in rendered_root_name_cells / render_tree_buffer to seed the \
                  ProjectList pane's focus snapshot before invoking render_tree_items"
    )]
    fn sync_project_list_focus_for_test(app: &mut App) {
        let pane_focus_state = app.pane_focus_state(PaneId::ProjectList);
        app.panes.project_list.focus = RenderFocus { pane_focus_state };
    }

    fn rendered_root_name_cells(app: &mut App) -> Vec<String> {
        app.ensure_visible_rows_cached();
        let labels = app
            .project_list
            .resolved_root_labels(bool::from(app.config.include_non_rust()));
        let widths = crate::tui::panes::compute_project_list_widths(
            &app.project_list,
            &app.scan.manifest_metadata,
            &labels,
            crate::tui::columns::LintColumnStatus::from(app.config.current().lint.enabled),
            0,
        );
        let items = {
            let viewport = app.panes.project_list.viewport.clone();
            let holder = TestRenderCtxHolder {
                ci_status_lookup: app.ci.status_lookup(),
            };
            let project_list_render_context = build_project_list_render_ctx_for_test(app, &holder);
            crate::tui::panes::render_tree_items(
                &project_list_render_context,
                &app.panes.project_list,
                &viewport,
                &widths,
            )
        };
        let area = Rect::new(
            0,
            0,
            u16::try_from(widths.total_width()).unwrap_or(u16::MAX),
            u16::try_from(items.len()).unwrap_or(u16::MAX),
        );
        let mut buffer = Buffer::empty(area);
        List::new(items).render(area, &mut buffer);

        (0..area.height)
            .map(|y| {
                let mut row = String::new();
                for x in 0..area.width {
                    row.push_str(buffer[(x, y)].symbol());
                }
                row.trim_end().to_string()
            })
            .collect()
    }

    fn render_tree_buffer(app: &mut App) -> (Buffer, ProjectListWidths) {
        app.ensure_visible_rows_cached();
        let labels = app
            .project_list
            .resolved_root_labels(bool::from(app.config.include_non_rust()));
        let widths = crate::tui::panes::compute_project_list_widths(
            &app.project_list,
            &app.scan.manifest_metadata,
            &labels,
            crate::tui::columns::LintColumnStatus::from(app.config.current().lint.enabled),
            0,
        );
        let items = {
            let viewport = app.panes.project_list.viewport.clone();
            let holder = TestRenderCtxHolder {
                ci_status_lookup: app.ci.status_lookup(),
            };
            let project_list_render_context = build_project_list_render_ctx_for_test(app, &holder);
            crate::tui::panes::render_tree_items(
                &project_list_render_context,
                &app.panes.project_list,
                &viewport,
                &widths,
            )
        };
        let area = Rect::new(
            0,
            0,
            u16::try_from(widths.total_width()).unwrap_or(u16::MAX),
            u16::try_from(items.len()).unwrap_or(u16::MAX),
        );
        let mut buffer = Buffer::empty(area);
        List::new(items).render(area, &mut buffer);
        (buffer, widths)
    }

    fn row_has_crossed_out_content(
        buffer: &Buffer,
        widths: &ProjectListWidths,
        row: usize,
    ) -> bool {
        (0..widths.total_width()).any(|x| {
            let cell = &buffer[(
                u16::try_from(x).unwrap_or(u16::MAX),
                u16::try_from(row).unwrap_or(u16::MAX),
            )];
            !cell.symbol().trim().is_empty()
                && cell.style().add_modifier.contains(Modifier::CROSSED_OUT)
        })
    }

    fn resolved_root_label(item: &RootItem) -> String {
        ProjectList::new(vec![item.clone()]).resolved_root_labels(true)[0].clone()
    }

    /// Wrap owned `RootItem`s in a `ProjectList` for test helpers that pass
    /// them to finder/widths functions.
    pub(super) fn as_entries(items: Vec<RootItem>) -> ProjectList {
        crate::tui::project_list_state::ProjectList::new(items)
    }

    fn make_non_rust_project(name: Option<&str>, path: &str) -> RootItem {
        RootItem::NonRust(NonRustProject::new(
            test_path(path),
            name.map_or(ProjectName::Unnamed, |name| {
                ProjectName::Named(name.to_string())
            }),
        ))
    }

    fn make_workspace_project(name: Option<&str>, path: &str) -> RootItem {
        RootItem::Rust(RustProject::Workspace(Workspace {
            path: test_path(path),
            name: name.map(String::from).into(),
            ..Workspace::default()
        }))
    }

    fn make_workspace_with_members(
        name: Option<&str>,
        path: &str,
        groups: Vec<MemberGroup>,
    ) -> RootItem {
        RootItem::Rust(RustProject::Workspace(Workspace {
            path: test_path(path),
            name: name.map(String::from).into(),
            groups,
            ..Workspace::default()
        }))
    }

    fn make_member(name: Option<&str>, path: &str) -> Package {
        Package {
            path: test_path(path),
            name: name.map(String::from).into(),
            ..Package::default()
        }
    }

    fn make_workspace_worktrees_item(primary: Workspace, linked: Vec<Workspace>) -> RootItem {
        RootItem::Worktrees(WorktreeGroup::new(
            RustProject::Workspace(primary),
            linked.into_iter().map(RustProject::Workspace).collect(),
        ))
    }

    fn make_package_worktrees_item(primary: Package, linked: Vec<Package>) -> RootItem {
        RootItem::Worktrees(WorktreeGroup::new(
            RustProject::Package(primary),
            linked.into_iter().map(RustProject::Package).collect(),
        ))
    }

    fn make_package_raw(name: Option<&str>, path: &str, worktree_marker: Option<&str>) -> Package {
        make_package_raw_with_primary(name, path, worktree_marker, None)
    }

    fn make_package_raw_with_primary(
        name: Option<&str>,
        path: &str,
        worktree_marker: Option<&str>,
        primary_abs_path: Option<&str>,
    ) -> Package {
        Package {
            path: test_path(path),
            name: name.map(String::from).into(),
            worktree_status: status_for(worktree_marker, primary_abs_path),
            ..Package::default()
        }
    }

    fn make_workspace_raw(
        name: Option<&str>,
        path: &str,
        groups: Vec<MemberGroup>,
        worktree_marker: Option<&str>,
    ) -> Workspace {
        make_workspace_raw_with_primary(name, path, groups, worktree_marker, None)
    }

    fn make_workspace_raw_with_primary(
        name: Option<&str>,
        path: &str,
        groups: Vec<MemberGroup>,
        worktree_marker: Option<&str>,
        primary_abs_path: Option<&str>,
    ) -> Workspace {
        Workspace {
            path: test_path(path),
            name: name.map(String::from).into(),
            worktree_status: status_for(worktree_marker, primary_abs_path),
            groups,
            ..Workspace::default()
        }
    }

    fn inline_group(members: Vec<Package>) -> MemberGroup { MemberGroup::Inline { members } }

    fn named_group(name: &str, members: Vec<Package>) -> MemberGroup {
        MemberGroup::Named {
            name: name.to_string(),
            members,
        }
    }

    fn make_package_with_vendored(
        name: Option<&str>,
        path: &str,
        vendored: Vec<VendoredPackage>,
    ) -> Package {
        Package {
            path: test_path(path),
            name: name.map(String::from).into(),
            rust: RustInfo {
                vendored,
                ..RustInfo::default()
            },
            ..Package::default()
        }
    }

    fn make_vendored(name: Option<&str>, path: &str) -> VendoredPackage {
        VendoredPackage {
            path: test_path(path),
            name: name.map_or(VendoredEntryName::Unnamed, |name| {
                VendoredEntryName::Named(name.to_string())
            }),
            ..VendoredPackage::default()
        }
    }

    fn wait_for_tree_build(app: &mut App) {
        // Tree rebuilds no longer exist - just ensure derived state is fresh.
        app.ensure_visible_rows_cached();
    }

    fn manifest_contents(name: &str, workspace: bool) -> String {
        let workspace_section = if workspace { "\n[workspace]\n" } else { "" };
        format!(
            r#"[package]
    name = "{name}"
    version = "0.1.0"
    edition = "2024"
    {workspace_section}
    "#
        )
    }

    fn init_git_project(dir: &Path, name: &str, workspace: bool) {
        std::fs::create_dir_all(dir.join("src")).expect("create test directory");
        std::fs::write(dir.join("Cargo.toml"), manifest_contents(name, workspace))
            .expect("write test file");
        std::fs::write(dir.join("src").join("main.rs"), "fn main() {}\n").expect("write test file");

        test_support::init_git_repo(dir);
    }

    fn init_workspace_git_project_with_member(dir: &Path, name: &str, member_name: &str) {
        let member_dir = dir.join(member_name);
        std::fs::create_dir_all(member_dir.join("src")).expect("create test directory");
        std::fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[workspace]\nmembers = [\"{member_name}\"]\n\n[workspace.package]\nrepository = \"https://example.com/{name}\"\n"
            ),
        ).expect("write test file");
        std::fs::write(
            member_dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{member_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"
            ),
        )
        .expect("write test file");
        std::fs::write(member_dir.join("src").join("lib.rs"), "pub fn demo() {}\n")
            .expect("write test file");

        test_support::init_git_repo(dir);
    }

    fn add_git_worktree(primary_dir: &Path, worktree_dir: &Path, branch: &str) {
        let status = Command::new(test_support::git_binary())
            .args([
                "worktree",
                "add",
                worktree_dir
                    .to_str()
                    .expect("test path should be valid UTF-8"),
                "-b",
                branch,
            ])
            .current_dir(primary_dir)
            .status()
            .expect("run git command in test project");
        assert!(status.success(), "git worktree add should succeed");
    }

    fn item_from_project_dir(dir: &Path) -> RootItem {
        let cargo_toml = dir.join("Cargo.toml");
        let parsed = project::from_cargo_toml(&cargo_toml)
            .unwrap_or_else(|_| panic!("parse test Cargo.toml"));
        RootItem::from(parsed)
    }

    fn apply_bg_msg(app: &mut App, msg: BackgroundMsg) {
        if app.handle_bg_msg(msg) {
            app.scan.bump_generation();
        }
        app.ensure_visible_rows_cached();
    }

    fn apply_items(app: &mut App, items: &[RootItem]) {
        app.apply_tree_build(ProjectList::new(items.to_vec()));
        app.ensure_visible_rows_cached();
    }

    fn parse_ts(ts: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(ts).expect("parse test timestamp")
    }

    fn make_ci_run(run_id: u64, conclusion: CiStatus) -> CiRun {
        CiRun {
            run_id,
            created_at: "2026-03-30T14:22:18Z".to_string(),
            branch: "main".to_string(),
            url: format!("https://github.com/natepiano/demo/actions/runs/{run_id}"),
            ci_status: conclusion,
            jobs: Vec::new(),
            wall_clock_secs: Some(1),
            commit_title: Some(format!("run {run_id}")),
            updated_at: None,
            fetched: FetchStatus::Fetched,
        }
    }

    fn make_git_info(url: Option<&str>) -> (CheckoutInfo, RepoInfo) {
        let checkout = CheckoutInfo {
            status:               GitStatus::Clean,
            head:                 HeadState::Branch("main".to_string()),
            last_commit:          CommitDate::NoCommits,
            ahead_behind_local:   Comparison::NotCompared,
            ahead_behind_primary: Comparison::NotCompared,
            primary_tracked_ref:  TrackedRef::Named("origin/main".to_string()),
            bisect:               CheckoutBisect::Inactive,
        };
        let repo = RepoInfo {
            remotes:           RemoteList::Listed(vec![RemoteInfo {
                name:         "origin".to_string(),
                url:          url.map_or(RemoteFetchUrl::Unrecognized, |url| {
                    RemoteFetchUrl::Normalized(url.to_string())
                }),
                owner:        RemoteOwnerName::Extracted("natepiano".to_string()),
                repo:         RemoteRepositoryName::NotExtracted,
                tracked_ref:  crate::project::TrackedRef::Named("origin/main".to_string()),
                ahead_behind: crate::project::Comparison::NotCompared,
                kind:         RemoteKind::Clone,
                push:         crate::project::PushState::Enabled {
                    push_url: String::new(),
                },
            }]),
            workflows:         WorkflowPresence::Present,
            first_commit:      FirstCommit::AwaitingProbe,
            last_fetched:      None,
            default_branch:    ResolvedBranch::Named("main".to_string()),
            local_main_branch: ResolvedBranch::Named("main".to_string()),
        };
        (checkout, repo)
    }

    /// Apply a `(CheckoutInfo, RepoInfo)` bundle through the same
    /// `BackgroundMsg` dispatch the runtime uses: `RepoInfo` first, then
    /// `CheckoutInfo`. Routing through `apply_bg_msg` keeps the helper in sync
    /// with generation bumps and any other dispatch-wide invariants.
    fn apply_git_info(app: &mut App, path: &Path, (checkout, repo): (CheckoutInfo, RepoInfo)) {
        let abs = AbsolutePath::from(path);
        apply_bg_msg(
            app,
            BackgroundMsg::RepoInfo {
                path: abs.clone(),
                info: repo,
            },
        );
        apply_bg_msg(
            app,
            BackgroundMsg::CheckoutInfo {
                path: abs,
                info: checkout,
            },
        );
    }

    #[derive(Clone, Copy)]
    enum WorktreeProjectKind {
        Package,
        Workspace,
    }

    impl WorktreeProjectKind {
        fn primary_name(self) -> &'static str {
            match self {
                Self::Package => "app",
                Self::Workspace => "obsidian_knife",
            }
        }

        fn linked_name(self) -> &'static str {
            match self {
                Self::Package => "app_test",
                Self::Workspace => "obsidian_knife_test",
            }
        }

        fn feature_name(self) -> &'static str {
            match self {
                Self::Package => "app_feat",
                Self::Workspace => "obsidian_knife_feat",
            }
        }

        fn branch_prefix(self) -> &'static str {
            match self {
                Self::Package => "app",
                Self::Workspace => "obsidian",
            }
        }

        fn init_primary_repo(self, dir: &Path) {
            init_git_project(dir, self.primary_name(), matches!(self, Self::Workspace));
        }

        fn write_manifest(self, dir: &Path) {
            std::fs::create_dir_all(dir).expect("create refresh project directory");
            std::fs::write(
                dir.join("Cargo.toml"),
                manifest_contents(self.primary_name(), matches!(self, Self::Workspace)),
            )
            .expect("write refresh project manifest");
        }

        fn root_item(dir: &Path) -> RootItem { item_from_project_dir(dir) }

        fn assert_group_layout(self, app: &App, linked_len: usize, context: &str) {
            assert_eq!(app.project_list.len(), 1, "{context}");
            let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                panic!("expected worktree group: {context}");
            };
            match (self, &group.primary) {
                (Self::Package, RustProject::Package(_))
                | (Self::Workspace, RustProject::Workspace(_)) => {
                    assert_eq!(group.linked.len(), linked_len, "{context}");
                },
                (Self::Package, _) => panic!("expected package worktree group: {context}"),
                (Self::Workspace, _) => panic!("expected workspace worktree group: {context}"),
            }
        }
    }

    fn expect_real_discovery_creates_group(kind: WorktreeProjectKind) {
        let tmp = tempfile::tempdir().expect("create test tempdir");
        let primary_dir = tmp.path().join(kind.primary_name());
        let linked_dir = tmp.path().join(kind.linked_name());
        kind.init_primary_repo(&primary_dir);

        let primary_item = WorktreeProjectKind::root_item(&primary_dir);
        let mut app = make_app(&[primary_item]);

        add_git_worktree(
            &primary_dir,
            &linked_dir,
            &format!("test/{}", kind.branch_prefix()),
        );
        let linked_item = WorktreeProjectKind::root_item(&linked_dir);
        apply_bg_msg(
            &mut app,
            BackgroundMsg::ProjectDiscovered { item: linked_item },
        );

        kind.assert_group_layout(
            &app,
            1,
            "real worktree discovery should create a worktree group",
        );

        app.project_list.set_cursor(0);
        assert!(app.expand(), "root should expand into worktree entries");
        app.ensure_visible_rows_cached();
        assert_eq!(app.visible_rows().len(), 3);
    }

    fn expect_real_discovery_appends_existing_group(kind: WorktreeProjectKind) {
        let tmp = tempfile::tempdir().expect("create test tempdir");
        let primary_dir = tmp.path().join(kind.primary_name());
        let linked_one_dir = tmp.path().join(kind.feature_name());
        let linked_two_dir = tmp.path().join(kind.linked_name());
        kind.init_primary_repo(&primary_dir);
        add_git_worktree(
            &primary_dir,
            &linked_one_dir,
            &format!("feat/{}", kind.branch_prefix()),
        );

        let primary_item = WorktreeProjectKind::root_item(&primary_dir);
        let linked_one_item = WorktreeProjectKind::root_item(&linked_one_dir);
        let mut app = make_app(&[primary_item, linked_one_item]);

        add_git_worktree(
            &primary_dir,
            &linked_two_dir,
            &format!("test/{}", kind.branch_prefix()),
        );
        let linked_two_item = WorktreeProjectKind::root_item(&linked_two_dir);
        apply_bg_msg(
            &mut app,
            BackgroundMsg::ProjectDiscovered {
                item: linked_two_item,
            },
        );

        kind.assert_group_layout(
            &app,
            2,
            "second real worktree discovery should append inside the existing group",
        );
    }

    fn expect_synthetic_discovery_creates_group(kind: WorktreeProjectKind) {
        match kind {
            WorktreeProjectKind::Package => {
                let primary_path = "/abs/app";
                let linked_path = "/abs/app_feat";
                let primary = RootItem::Rust(RustProject::Package(make_package_raw_with_primary(
                    Some("app"),
                    primary_path,
                    None,
                    Some("/canonical/app"),
                )));
                let linked = RootItem::Rust(RustProject::Package(make_package_raw_with_primary(
                    Some("app"),
                    linked_path,
                    Some("app_feat"),
                    Some("/canonical/app"),
                )));

                let mut app = make_app(&[primary]);
                assert!(app.handle_project_discovered(linked));
                assert_eq!(app.project_list.len(), 1);

                let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                    panic!("expected discovered worktree to create a package worktree group");
                };
                assert!(matches!(&group.primary, RustProject::Package(_)));
                assert_eq!(
                    group.primary.path(),
                    crate::project::normalize_test_path(Path::new(primary_path)).as_path()
                );
                assert_eq!(group.linked.len(), 1);
                assert_eq!(
                    group.linked[0].path(),
                    crate::project::normalize_test_path(Path::new(linked_path)).as_path()
                );
            },
            WorktreeProjectKind::Workspace => {
                let primary_path = "/abs/obsidian_knife";
                let linked_path = "/abs/obsidian_knife_test";
                let primary =
                    RootItem::Rust(RustProject::Workspace(make_workspace_raw_with_primary(
                        Some("obsidian_knife"),
                        primary_path,
                        Vec::new(),
                        None,
                        Some("/canonical/obsidian_knife"),
                    )));
                let linked =
                    RootItem::Rust(RustProject::Workspace(make_workspace_raw_with_primary(
                        Some("obsidian_knife"),
                        linked_path,
                        Vec::new(),
                        Some("obsidian_knife_test"),
                        Some("/canonical/obsidian_knife"),
                    )));

                let mut app = make_app(&[primary]);
                assert!(app.handle_project_discovered(linked));
                assert_eq!(app.project_list.len(), 1);

                let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                    panic!("expected discovered workspace worktree to create a worktree group");
                };
                assert!(matches!(&group.primary, RustProject::Workspace(_)));
                assert_eq!(
                    group.primary.path(),
                    crate::project::normalize_test_path(Path::new(primary_path)).as_path()
                );
                assert_eq!(group.linked.len(), 1);
                assert_eq!(
                    group.linked[0].path(),
                    crate::project::normalize_test_path(Path::new(linked_path)).as_path()
                );
            },
        }
    }

    fn expect_synthetic_discovery_appends_existing_group(kind: WorktreeProjectKind) {
        match kind {
            WorktreeProjectKind::Package => {
                let primary_path = "/abs/app";
                let existing_linked_path = "/abs/app_feat";
                let new_linked_path = "/abs/app_fix";
                let root = make_package_worktrees_item(
                    make_package_raw_with_primary(
                        Some("app"),
                        primary_path,
                        None,
                        Some("/canonical/app"),
                    ),
                    vec![make_package_raw_with_primary(
                        Some("app"),
                        existing_linked_path,
                        Some("app_feat"),
                        Some("/canonical/app"),
                    )],
                );
                let new_linked =
                    RootItem::Rust(RustProject::Package(make_package_raw_with_primary(
                        Some("app"),
                        new_linked_path,
                        Some("app_fix"),
                        Some("/canonical/app"),
                    )));

                let mut app = make_app(&[root]);
                assert!(app.handle_project_discovered(new_linked));
                assert_eq!(app.project_list.len(), 1);

                let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                    panic!("expected existing root to remain a package worktree group");
                };
                assert!(matches!(&group.primary, RustProject::Package(_)));
                assert_eq!(group.linked.len(), 2);
                assert!(group.linked.iter().any(|l| {
                    l.path()
                        == crate::project::normalize_test_path(Path::new(existing_linked_path))
                            .as_path()
                }));
                assert!(group.linked.iter().any(|l| l.path()
                    == crate::project::normalize_test_path(Path::new(new_linked_path)).as_path()));
            },
            WorktreeProjectKind::Workspace => {
                let primary_path = "/abs/obsidian_knife";
                let existing_linked_path = "/abs/obsidian_knife_feat";
                let new_linked_path = "/abs/obsidian_knife_test";
                let root = make_workspace_worktrees_item(
                    make_workspace_raw_with_primary(
                        Some("obsidian_knife"),
                        primary_path,
                        Vec::new(),
                        None,
                        Some("/canonical/obsidian_knife"),
                    ),
                    vec![make_workspace_raw_with_primary(
                        Some("obsidian_knife"),
                        existing_linked_path,
                        Vec::new(),
                        Some("obsidian_knife_feat"),
                        Some("/canonical/obsidian_knife"),
                    )],
                );
                let new_linked =
                    RootItem::Rust(RustProject::Workspace(make_workspace_raw_with_primary(
                        Some("obsidian_knife"),
                        new_linked_path,
                        Vec::new(),
                        Some("obsidian_knife_test"),
                        Some("/canonical/obsidian_knife"),
                    )));

                let mut app = make_app(&[root]);
                assert!(app.handle_project_discovered(new_linked));
                assert_eq!(app.project_list.len(), 1);

                let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
                    panic!("expected existing root to remain a workspace worktree group");
                };
                assert!(matches!(&group.primary, RustProject::Workspace(_)));
                assert_eq!(group.linked.len(), 2);
                assert!(group.linked.iter().any(|l| {
                    l.path()
                        == crate::project::normalize_test_path(Path::new(existing_linked_path))
                            .as_path()
                }));
                assert!(group.linked.iter().any(|l| l.path()
                    == crate::project::normalize_test_path(Path::new(new_linked_path)).as_path()));
            },
        }
    }

    fn expect_refresh_regroups_stale_top_level_discovery(kind: WorktreeProjectKind) {
        let tmp = tempfile::tempdir().expect("create test tempdir");
        let primary_dir = tmp.path().join(kind.primary_name());
        let linked_dir = tmp.path().join(kind.linked_name());
        kind.init_primary_repo(&primary_dir);

        let primary_item = WorktreeProjectKind::root_item(&primary_dir);
        let mut app = make_app(&[primary_item]);
        add_git_worktree(
            &primary_dir,
            &linked_dir,
            &format!("test/{}", kind.branch_prefix()),
        );

        let stale_discovery = match kind {
            WorktreeProjectKind::Package => RootItem::Rust(RustProject::Package(make_package_raw(
                Some(kind.primary_name()),
                &linked_dir.to_string_lossy(),
                None,
            ))),
            WorktreeProjectKind::Workspace => {
                RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                    Some(kind.primary_name()),
                    &linked_dir.to_string_lossy(),
                    Vec::new(),
                    None,
                )))
            },
        };
        apply_bg_msg(
            &mut app,
            BackgroundMsg::ProjectDiscovered {
                item: stale_discovery,
            },
        );
        assert_eq!(app.project_list.len(), 2);

        let refreshed = WorktreeProjectKind::root_item(&linked_dir);
        apply_bg_msg(
            &mut app,
            BackgroundMsg::ProjectRefreshed { item: refreshed },
        );

        kind.assert_group_layout(
            &app,
            1,
            "refreshing the stale top-level row should regroup it under the primary worktree container",
        );
        let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
            unreachable!("refresh should regroup stale top-level discovery");
        };
        let _ = kind;
        assert_eq!(group.linked[0].path(), linked_dir.as_path());
    }

    fn write_linked_worktree_layout(primary: &Path, linked: &Path, kind: WorktreeProjectKind) {
        kind.write_manifest(linked);
        let gitdir = primary.join(".git/worktrees").join(
            linked
                .file_name()
                .expect("linked checkout has a directory name"),
        );
        std::fs::create_dir_all(&gitdir).expect("create linked administrative directory");
        std::fs::write(
            linked.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("write linked gitdir pointer");
        std::fs::write(gitdir.join("commondir"), "../..\n").expect("write common gitdir pointer");
    }

    fn expect_refresh_appends_stale_discovery_into_existing_group(kind: WorktreeProjectKind) {
        let tmp = tempfile::tempdir().expect("create test tempdir");
        let primary_dir = tmp.path().join(kind.primary_name());
        let linked_one_dir = tmp.path().join(kind.feature_name());
        let linked_two_dir = tmp.path().join(kind.linked_name());
        kind.write_manifest(&primary_dir);
        std::fs::create_dir(primary_dir.join(".git")).expect("create primary git directory");
        write_linked_worktree_layout(&primary_dir, &linked_one_dir, kind);

        let primary_item = WorktreeProjectKind::root_item(&primary_dir);
        let linked_one_item = WorktreeProjectKind::root_item(&linked_one_dir);
        let mut app = make_app(&[primary_item, linked_one_item]);

        write_linked_worktree_layout(&primary_dir, &linked_two_dir, kind);
        let stale_discovery = match kind {
            WorktreeProjectKind::Package => RootItem::Rust(RustProject::Package(make_package_raw(
                Some(kind.primary_name()),
                &linked_two_dir.to_string_lossy(),
                None,
            ))),
            WorktreeProjectKind::Workspace => {
                RootItem::Rust(RustProject::Workspace(make_workspace_raw(
                    Some(kind.primary_name()),
                    &linked_two_dir.to_string_lossy(),
                    Vec::new(),
                    None,
                )))
            },
        };
        apply_bg_msg(
            &mut app,
            BackgroundMsg::ProjectDiscovered {
                item: stale_discovery,
            },
        );
        assert_eq!(app.project_list.len(), 2);

        let refreshed = WorktreeProjectKind::root_item(&linked_two_dir);
        apply_bg_msg(
            &mut app,
            BackgroundMsg::ProjectRefreshed { item: refreshed },
        );

        kind.assert_group_layout(
            &app,
            2,
            "refresh should fold the stale row into the existing worktree group",
        );
        let RootItem::Worktrees(group) = &app.project_list[0].root_item else {
            unreachable!("refresh should append stale discovery to worktree group");
        };
        let _ = kind;
        assert!(
            group
                .linked
                .iter()
                .any(|l| l.path() == linked_one_dir.as_path())
        );
        assert!(
            group
                .linked
                .iter()
                .any(|l| l.path() == linked_two_dir.as_path())
        );
    }

    fn assert_deleted_linked_worktree_dismisses_to_root(app: &mut App, linked_dir: &Path) {
        app.project_list.set_cursor(0);
        assert!(
            app.expand(),
            "root should expand into worktree entries after regroup"
        );
        app.ensure_visible_rows_cached();
        assert_eq!(app.visible_rows().len(), 3);

        std::fs::remove_dir_all(linked_dir).expect("remove test directory");
        apply_bg_msg(
            app,
            BackgroundMsg::DiskUsage {
                path:  linked_dir.to_path_buf().into(),
                bytes: 0,
            },
        );
        assert!(app.project_list.is_deleted(linked_dir));
        app.project_list.set_cursor(2);
        let FocusedDismissal::Target(target) = app.focused_dismiss_target() else {
            panic!("deleted linked worktree should be dismissable");
        };
        app.dismiss(target);
        app.ensure_visible_rows_cached();
        assert_eq!(app.visible_rows(), &[VisibleRow::Root { node_index: 0 }]);
    }

    mod disk_usage {
        use std::time::Duration;
        use std::time::Instant;

        use crate::project::AbsolutePath;
        use crate::project::Package;
        use crate::project::RootItem;
        use crate::project::RustProject;
        use crate::project::Visibility;
        use crate::tui::app::App;
        use crate::tui::app::constants::PROJECT_STORAGE_REFRESH_SECS;
        use crate::tui::test_support;

        #[test]
        #[allow(clippy::expect_used, reason = "fixture paths must be present")]
        fn disk_poll_preserves_deleted_rows_and_explicit_dismissal() {
            let scratch = tempfile::tempdir().expect("scratch project");
            let path = AbsolutePath::from(scratch.path().join("removed-project"));
            let item = RootItem::Rust(RustProject::Package(Package {
                path: path.clone(),
                ..Package::default()
            }));
            let mut app = test_support::make_app(&[item]);
            app.apply_disk_usage(&path, 0);
            assert_eq!(
                (app.project_list
                    .at_path(&path)
                    .expect_found("deleted row remains"))
                .visibility,
                Visibility::Deleted
            );
            (app.project_list
                .at_path_mut(&path)
                .expect_found("row to dismiss"))
            .visibility = Visibility::Dismissed;
            app.apply_disk_usage(&path, 0);
            assert_eq!(
                (app.project_list
                    .at_path(&path)
                    .expect_found("dismissed row remains stored"))
                .visibility,
                Visibility::Dismissed
            );
            app.apply_disk_usage(&path, 42);
            assert_eq!(
                (app.project_list
                    .at_path(&path)
                    .expect_found("late result retains dismissal"))
                .visibility,
                Visibility::Dismissed
            );
        }

        #[test]
        fn project_storage_refresh_is_due_after_two_seconds() {
            let start = Instant::now();
            let interval = Duration::from_secs(PROJECT_STORAGE_REFRESH_SECS);

            assert!(!App::project_storage_refresh_due(
                start,
                start + interval.saturating_sub(Duration::from_millis(1))
            ));
            assert!(App::project_storage_refresh_due(start, start + interval));
        }
    }

    mod priority_fetch {
        use crate::project::AbsolutePath;
        use crate::project::Package;
        use crate::project::PackageDeclaredName;
        use crate::project::RootItem;
        use crate::project::RustProject;
        use crate::tui::app::PriorityCratesIoQuery;
        use crate::tui::app::PriorityFetchSelection;
        use crate::tui::app::async_tasks::PriorityFetchTarget;
        use crate::tui::panes::PackageContent;
        use crate::tui::test_support;

        fn package(name: &str, path: &str) -> RootItem {
            RootItem::Rust(RustProject::Package(Package {
                path: AbsolutePath::from(path),
                name: PackageDeclaredName::Named(name.to_string()),
                ..Package::default()
            }))
        }

        /// The name a priority fetch queries and the path it writes the answer
        /// to must name one project. The detail pane keeps rendering the
        /// previously selected row until the next draw, so sourcing the name
        /// from it stores one crate's crates.io version on another crate's row
        /// — which then reads as a release the next background refresh
        /// "discovers".
        #[test]
        fn priority_fetch_names_the_selected_project_not_the_stale_detail_pane() {
            let mut app = test_support::make_app(&[
                package("alpha_crate", "/tmp/alpha_crate"),
                package("beta_crate", "/tmp/beta_crate"),
            ]);

            app.project_list.select_root_row(0);
            app.ensure_detail_cached();
            assert!(
                matches!(app.panes.package.content(), PackageContent::Selected(d) if d.name == "alpha_crate"),
                "the pane holds the first row's package before the selection moves"
            );

            app.project_list.select_root_row(1);

            assert_eq!(
                app.priority_fetch_target(),
                PriorityFetchSelection::Selected(PriorityFetchTarget {
                    path:            AbsolutePath::from("/tmp/beta_crate"),
                    crates_io_query: PriorityCratesIoQuery::Fetch("beta_crate".to_string()),
                }),
                "the queried name follows the selected path, not the unredrawn pane"
            );
        }
    }

    mod startup_panel {
        use std::collections::HashSet;
        use std::time::Duration;
        use std::time::Instant;

        use anyhow::Context;
        use ratatui::layout::Rect;
        use tui_pane::ColorMode;
        use tui_pane::ToastDuration;
        use tui_pane::ToastVisualDeadline;
        use tui_pane::Toasts;

        use crate::project::AbsolutePath;
        use crate::scan::BackgroundMsg;
        use crate::tui::app::App;
        use crate::tui::app::LanguagePhase;
        use crate::tui::app::async_tasks::StartupToastLayout;
        use crate::tui::constants::STARTUP_ROW_DETAIL_DELAY;
        use crate::tui::test_support;

        fn pending_startup(now: Instant) -> anyhow::Result<App> {
            let mut app = test_support::make_app(&[]);
            app.framework.color_mode = ColorMode::Colored;
            app.background
                .background_sender()
                .send(BackgroundMsg::ScanResult {
                    projects:     Vec::new(),
                    disk_entries: Vec::new(),
                })?;
            app.poll_background();
            app.framework.toasts = Toasts::with_settings(app.framework.toasts.settings().clone());
            app.framework
                .toasts
                .settings_mut()
                .animation
                .entrance_duration = ToastDuration::try_from_secs("entrance_duration", 0.0)?;
            app.initialize_startup_phase_tracker();
            app.startup.disk.reset_unknown();
            app.startup.git.reset_unknown();
            app.startup.repo.reset_unknown();
            app.startup.crates_io.reset_unknown();
            app.startup.lint_phase.reset_unknown();
            app.startup.tests.reset_unknown();
            app.startup.languages = LanguagePhase::default();
            app.startup
                .metadata
                .reset_with_expected(HashSet::from([AbsolutePath::from("/idle")]));
            app.startup.metadata.stamp_first_seen(now);
            Ok(app)
        }

        fn startup_body(app: &App, now: Instant) -> anyhow::Result<String> {
            Ok(app
                .framework
                .toasts
                .active_views(now)
                .first()
                .context("startup toast")?
                .body()
                .to_owned())
        }

        #[test]
        fn idle_startup_tick_reveals_the_pending_detail_after_its_delay() -> anyhow::Result<()> {
            let now = Instant::now();
            let mut app = pending_startup(now)?;
            app.refresh_startup_panel_for_layout(Rect::new(0, 0, 160, 45));
            let before = startup_body(&app, now)?;
            assert_eq!(before.lines().count(), 1);
            assert!(!before.contains("/idle"), "{before}");
            let layout = app.startup.toast.context("startup handle")?.layout;
            app.tick_startup_panel_at(now);
            assert_eq!(app.startup.toast.context("startup handle")?.layout, layout);
            let later = now + STARTUP_ROW_DETAIL_DELAY;
            assert_eq!(app.animation_timeout_at(later), Duration::from_secs(1));
            assert_eq!(
                app.framework.toasts.next_visual_change_deadline(later),
                ToastVisualDeadline::NoVisualChangeScheduled
            );
            app.tick_startup_panel_at(later);
            let after = startup_body(&app, later)?;
            assert!(after.contains("/idle"), "{after}");
            assert_ne!(before, after);
            let layout = app.startup.toast.context("startup handle")?.layout;
            app.tick_startup_panel_at(later + Duration::from_nanos(1));
            assert_eq!(app.startup.toast.context("startup handle")?.layout, layout);
            Ok(())
        }

        #[test]
        fn startup_ticks_keep_the_body_empty_before_the_first_layout() -> anyhow::Result<()> {
            let now = Instant::now();
            let mut app = pending_startup(now)?;
            let later = now + STARTUP_ROW_DETAIL_DELAY;
            app.tick_startup_panel_at(later);
            assert_eq!(startup_body(&app, later)?, "");
            assert_eq!(
                app.startup.toast.context("startup handle")?.layout,
                StartupToastLayout::NotDrawn
            );
            Ok(())
        }
    }
}
