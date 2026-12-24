mod actions;
mod ci;
mod constants;
mod cpu;
mod data;
mod description;
mod git;
mod hit_test;
mod lang;
mod layout;
mod lints;
mod output;
mod package;
mod pane_data;
mod presentation;
mod project_list;
mod spec;
mod support;
mod system;
mod targets;
mod widths;

#[cfg(test)]
pub(super) use actions::handle_ci_runs_key;
pub(super) use ci::CiData;
#[cfg(test)]
pub(super) use ci::CiEmptyState;
pub(super) use ci::CiTablePlan;
pub(super) use ci::build_ci_data;
pub(super) use ci::render_ci_pane_body;
#[cfg(test)]
pub(super) use constants::BROKEN_WORKTREE_DISK_SUFFIX;
#[cfg(test)]
pub(super) use constants::CPU_PANE_WIDTH;
#[cfg(test)]
pub(super) use constants::DISMISS_SUFFIX;
#[cfg(test)]
pub(super) use constants::PREFIX_ROOT_COLLAPSED;
#[cfg(test)]
pub(super) use constants::PREFIX_ROOT_LEAF;
#[cfg(test)]
pub(super) use constants::PREFIX_WORKTREE_FLAT;
pub(super) use cpu::CpuPane;
pub(super) use data::DetailCacheKey;
pub(super) use data::DetailCacheState;
pub(super) use description::DescriptionBlock;
pub(super) use description::DescriptionState;
pub(super) use description::EmptyDescriptionBehavior;
pub(super) use description::SyncedDescriptionHeight;
pub(super) use description::sync_floor;
pub(super) use git::GitPane;
pub(super) use hit_test::hit_test_table_row;
pub(super) use lang::LangPane;
pub(super) use lang::selected_language_stats;
pub(super) use layout::BottomRow;
pub(super) use layout::MiddlePaneNeeds;
pub(super) use layout::ProjectColumnLayout;
#[cfg(test)]
pub(super) use layout::cpu_required_pane_height;
pub(super) use layout::resolve_layout;
pub(super) use layout::tab_order;
pub(super) use layout::top_pane_widths;
pub(super) use lints::LintsData;
#[cfg(test)]
pub(super) use lints::LintsProjectKind;
pub(super) use lints::build_lints_data;
pub(super) use lints::constants as lint_constants;
pub(super) use output::CapturedOutputRow;
pub(super) use output::OutputCopyAvailability;
pub(super) use output::OutputPane;
pub(super) use output::OutputPaneVisibility;
pub(super) use output::OutputPresentation;
/// Named outside `panes` only where a test asserts the Output pane's selected rows.
#[cfg(test)]
pub(super) use output::OutputSelectionRange;
pub(super) use package::PackageContent;
pub(super) use package::PackagePane;
pub(super) use pane_data::CargoPackageInvocation;
pub(super) use pane_data::CiFetchKind;
pub(super) use pane_data::DetailField;
pub(super) use pane_data::DetailPaneData;
pub(super) use pane_data::GitCheckout;
pub(super) use pane_data::GitData;
pub(super) use pane_data::GitRow;
pub(super) use pane_data::GithubStars;
#[cfg(test)]
pub(super) use pane_data::HEAD_UNREADABLE_LABEL;
#[cfg(test)]
pub(super) use pane_data::HeadRelation;
pub(super) use pane_data::PackageData;
#[cfg(test)]
pub(super) use pane_data::PackageDeletion;
#[cfg(test)]
pub(super) use pane_data::PackagePresence;
pub(super) use pane_data::PackageRow;
#[cfg(test)]
pub(super) use pane_data::PackageSection;
pub(super) use pane_data::PackageVersion;
pub(super) use pane_data::PendingCiFetch;
pub(super) use pane_data::PendingExampleRun;
#[cfg(test)]
pub(super) use pane_data::PullRequestPolling;
pub(super) use pane_data::PullRequestRow;
pub(super) use pane_data::PullRequestSection;
pub(super) use pane_data::PullRequestSectionState;
pub(super) use pane_data::QuotaObservation;
pub(super) use pane_data::RemoteRow;
#[cfg(test)]
pub(super) use pane_data::RemoteRows;
pub(super) use pane_data::WorktreeInfo;
pub(super) use pane_data::build_pane_data;
pub(super) use pane_data::build_pane_data_for_member;
pub(super) use pane_data::build_pane_data_for_submodule;
pub(super) use pane_data::build_pane_data_for_vendored;
pub(super) use pane_data::build_pane_data_for_workspace_ref;
pub(super) use pane_data::copy_payload_for_ci;
pub(super) use pane_data::copy_payload_for_git;
pub(super) use pane_data::copy_payload_for_lints;
pub(super) use pane_data::copy_payload_for_output;
pub(super) use pane_data::copy_payload_for_package;
pub(super) use pane_data::copy_payload_for_targets;
pub(super) use pane_data::fit_sync_text;
pub(super) use pane_data::format_ahead_behind;
pub(super) use pane_data::format_date;
pub(super) use pane_data::format_duration;
pub(super) use pane_data::format_time;
pub(super) use pane_data::git_fields_from_data;
pub(super) use pane_data::git_has_description_row;
pub(super) use pane_data::git_row_at;
pub(super) use pane_data::max_top_pane_inner_height;
pub(super) use project_list::ProjectListPane;
#[cfg(test)]
use ratatui::widgets::ListItem;
pub(super) use spec::PaneBehavior;
pub(super) use spec::PaneId;
pub(super) use spec::behavior;
pub(super) use spec::size_spec;
pub(super) use support::table_draw_window;
pub(super) use system::Panes;
pub(super) use targets::BuildMode;
pub(super) use targets::RunTargetKind;
pub(super) use targets::TargetAvailability;
pub(super) use targets::TargetEntry;
#[cfg(test)]
pub(super) use targets::TargetSource;
pub(super) use targets::TargetsContent;
pub(super) use targets::TargetsData;
pub(super) use targets::TargetsPane;
pub(super) use targets::build_target_list_from_data;
use tui_pane::FocusedPane;
pub(super) use tui_pane::PaneRenderStyles as RenderStyles;
#[cfg(test)]
use tui_pane::Viewport;
pub(super) use widths::compute_project_list_widths;
#[cfg(test)]
pub(super) use widths::name_width_with_gutter;

use super::app::App;
#[cfg(test)]
use super::columns::ProjectListWidths;
use super::integration::AppPaneId;
use super::integration::NavAction;
use super::keymap::CiRunsAction;
use super::keymap::GitAction;
use super::keymap::LintsAction;
use super::keymap::PackageAction;
use super::keymap::TargetsAction;
use super::project_list_state::DiskCacheKey;
#[cfg(test)]
use super::render_context::PaneRenderCtx;
#[cfg(test)]
use crate::project::RootItem;

pub(super) const fn github_stars_is_unreachable_placeholder(data: &GitData) -> bool {
    pane_data::github_stars_is_unreachable_placeholder(data)
}

pub(super) fn package_rows_from_data(data: &PackageData) -> Vec<PackageRow> {
    pane_data::package_rows_from_data(data)
}

pub(super) const fn package_row_is_selectable(package_row: &PackageRow) -> bool {
    pane_data::package_row_is_selectable(package_row)
}

pub(super) fn package_first_selectable_row(rows: &[PackageRow]) -> Option<usize> {
    pane_data::package_first_selectable_row(rows)
}

pub(super) fn package_last_selectable_row(rows: &[PackageRow]) -> Option<usize> {
    pane_data::package_last_selectable_row(rows)
}

pub(super) fn package_selectable_row_at_or_after(rows: &[PackageRow], pos: usize) -> Option<usize> {
    pane_data::package_selectable_row_at_or_after(rows, pos)
}

pub(super) fn package_selectable_row_at_or_before(
    rows: &[PackageRow],
    pos: usize,
) -> Option<usize> {
    pane_data::package_selectable_row_at_or_before(rows, pos)
}

pub(super) fn package_nearest_selectable_row(rows: &[PackageRow], pos: usize) -> Option<usize> {
    pane_data::package_nearest_selectable_row(rows, pos)
}

pub(super) fn dispatch_package_action(package_action: PackageAction, app: &mut App) {
    actions::dispatch_package_action(package_action, app);
}

pub(super) fn dispatch_git_action(git_action: GitAction, app: &mut App) {
    actions::dispatch_git_action(git_action, app);
}

pub(super) fn dispatch_targets_action(targets_action: TargetsAction, app: &mut App) {
    actions::dispatch_targets_action(targets_action, app);
}

pub(super) fn compute_disk_cache(key: &DiskCacheKey) -> Vec<u64> {
    project_list::compute_disk_cache(key)
}

#[cfg(test)]
pub(super) fn formatted_disk_for_item(root_item: &RootItem) -> String {
    project_list::formatted_disk_for_item(root_item)
}

#[cfg(test)]
pub(super) fn render_tree_items(
    pane_render_ctx: &PaneRenderCtx<'_>,
    project_list_pane: &ProjectListPane,
    viewport: &Viewport,
    widths: &ProjectListWidths,
) -> Vec<ListItem<'static>> {
    project_list::render_tree_items(pane_render_ctx, project_list_pane, viewport, widths)
}

pub(super) fn dispatch_lints_action(lints_action: LintsAction, app: &mut App) {
    actions::dispatch_lints_action(lints_action, app);
}

pub(super) fn dispatch_ci_runs_action(ci_runs_action: CiRunsAction, app: &mut App) {
    actions::dispatch_ci_runs_action(ci_runs_action, app);
}

pub(super) fn dispatch_navigation_action(
    nav_action: NavAction,
    focused_pane: FocusedPane<AppPaneId>,
    app: &mut App,
) {
    actions::dispatch_navigation_action(nav_action, focused_pane, app);
}

pub(super) fn navigate_package_detail(app: &mut App, nav_action: NavAction) {
    actions::navigate_package_detail(app, nav_action);
}

pub(super) fn request_clean(app: &mut App) { actions::request_clean(app); }

#[cfg(test)]
pub(super) use constants::PROJECT_LIST_LEFT_PADDING;
pub(super) use constants::PROJECT_LIST_RIGHT_PADDING;
pub(super) use layout::PaneVisibility;
#[cfg(test)]
pub(super) use pane_data::GitProbe;
pub(super) use pane_data::GitReadHealth;
pub(super) use pane_data::GitSyncLabels;
pub(in crate::tui) use presentation::ProjectPresentation;
pub(super) use project_list::ProjectRowPresentation;
pub(super) use project_list::ProjectRowWidthInput;
pub(super) use project_list::project_width_presentations;
