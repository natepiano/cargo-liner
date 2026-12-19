#[cfg(test)]
use std::time::Duration;

use super::app_pane_id::AppPaneId;

// `framework_keymap` uses the tab-order constants and `KEYMAP_OVERLAY_PANE_ORDER` to order pane
// navigation and help sections.
pub(super) const CI_RUNS_TAB_ORDER: i16 = 7;
pub(super) const CPU_TAB_ORDER: i16 = 4;
pub(super) const GIT_TAB_ORDER: i16 = 2;
/// Display ordering for the keymap-help overlay's per-pane sections.
/// Mirrors the prior `push_app_pane_rows` hardcoded order so the
/// overlay still surfaces sections in the cargo-port-preferred
/// sequence.
pub(super) const KEYMAP_OVERLAY_PANE_ORDER: &[AppPaneId] = &[
    AppPaneId::ProjectList,
    AppPaneId::Package,
    AppPaneId::Git,
    AppPaneId::Targets,
    AppPaneId::Lints,
    AppPaneId::CiRuns,
    AppPaneId::Output,
    AppPaneId::Finder,
    AppPaneId::Sccache,
];
pub(super) const LANG_TAB_ORDER: i16 = 3;
pub(super) const LINTS_TAB_ORDER: i16 = 6;
pub(super) const OUTPUT_TAB_ORDER: i16 = 8;
pub(super) const PACKAGE_TAB_ORDER: i16 = 1;
pub(super) const PROJECT_LIST_TAB_ORDER: i16 = 0;
pub(super) const TARGETS_TAB_ORDER: i16 = 5;

// `lint_icon` tests sample the activity spinner at `TEST_SPINNER_SAMPLE_ELAPSED`.
#[cfg(test)]
pub(super) const TEST_SPINNER_SAMPLE_ELAPSED: Duration = Duration::from_millis(100);
