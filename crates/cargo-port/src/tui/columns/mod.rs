mod constants;
mod project;

pub(super) use project::LintCell;
pub(super) use project::LintColumnStatus;
pub(super) use project::PROJECTS_HEADER;
pub(super) use project::ProjectColumnLayout;
pub(super) use project::ProjectDiskAnnotation;
pub(super) use project::ProjectGitIndicator;
pub(super) use project::ProjectListWidths;
#[cfg(test)]
pub(super) use project::ProjectNamePresentation;
pub(super) use project::ProjectRow;
pub(super) use project::RowCells;
pub(super) use project::RowLifecycle;
pub(super) use project::build_available_line;
pub(super) use project::build_group_header_cells;
pub(super) use project::build_row_cells;
pub(super) use project::build_summary_cells;
pub(super) use project::header_line;
pub(super) use project::project_name_shimmer_style;
pub(super) use project::project_name_style;
pub(super) use project::row_to_line;
pub(super) use project::shared_name_prefix;
pub(super) use tui_pane::ColumnSpec;
pub(super) use tui_pane::ColumnWidths;
pub(super) use tui_pane::StyledSegment;
pub(super) use tui_pane::build_shimmer_segments;
pub(super) use tui_pane::display_width;

pub(super) use self::constants::COL_DISK;
pub(super) use self::constants::COL_MAIN;
pub(super) use self::constants::COL_NAME;
pub(super) use self::constants::COL_SYNC;
#[cfg(test)]
pub(super) use self::constants::COMPLETE_PROJECT_HEADERS_WIDTH;
