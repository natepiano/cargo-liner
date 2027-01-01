//! Reusable ratatui pane framework.
//!
//! `tui_pane` provides the keymap, status bar, and built-in panes
//! (Keymap, Settings, Toasts) that an application embeds via the
//! `AppContext` trait.

mod activity;
mod ansi_text;
mod app_config;
mod app_context;
mod app_settings;
#[cfg(feature = "backdrop")]
mod attract;
#[cfg(feature = "backdrop")]
mod backdrop;
mod bar;
mod color_interpolation;
mod color_mode;
mod constants;
mod copy;
mod diagnostics;
mod disk_usage;
mod edge_scroll;
mod expansion;
mod external_editor;
#[cfg(feature = "backdrop")]
mod favorites;
#[cfg(feature = "backdrop")]
mod favorites_overlay;
mod file_content_hash;
mod filesystem;
mod format;
mod framework;
mod home_path;
mod input;
mod keymap;
mod layout;
mod number_format;
mod numeric_alignment;
mod overlays;
mod pane;
mod path_glob;
mod path_normalization;
mod path_segments;
mod pinned_footer;
mod process;
#[cfg(unix)]
mod process_groups;
mod process_identity;
mod process_launch;
mod progress;
mod runner;
mod scoped_tasks;
mod segment_glob;
mod selected_text;
mod settings_store;
mod shell_command;
mod shimmer_text;
mod source_file_measurements;
mod streaming_text_selection;
#[cfg(any(test, feature = "contrast-test", feature = "census-test"))]
mod support;
mod table_cell;
mod table_footer_layout;
mod table_viewport;
mod text_alignment;
mod theme;
mod tiles;
mod time_format;
mod toasts;
mod visual_row_hit_layout;
mod watched_file;
mod wrap;

// Crate-root re-exports. The `action_enum!` and `bindings!` macros
// reference these types via `$crate::*` paths, which requires them at
// the crate root. `tests/macro_use.rs` locks the path stability.
pub use activity::Icon;
pub use ansi_text::sanitize_ansi_for_output;
pub use ansi_text::strip_ansi;
pub use app_config::ActiveThemeOutcome;
pub use app_config::AppIdentity;
pub use app_config::AppearanceConfig;
pub use app_config::CONFIG_FILENAME;
pub use app_config::ConfigError;
pub use app_config::InitialRows;
pub use app_config::KEYMAP_FILENAME;
pub use app_config::LoadedConfig;
pub use app_config::RejectedThemeFile;
pub use app_config::ThemeInstallation;
pub use app_config::TileFill;
pub use app_config::TileView;
pub use app_config::install_theme;
pub use app_config::install_theme_with_parser;
pub use app_context::AppContext;
pub use app_settings::AppConfig;
pub use app_settings::FrameworkSetting;
pub use app_settings::LIST_SEPARATOR;
pub use app_settings::SettingStep;
pub use app_settings::SettingTarget;
pub use app_settings::SettingsHost;
pub use app_settings::SettingsNavigation;
pub use app_settings::SettingsRows;
pub use app_settings::apply_settings;
pub use app_settings::draw_settings;
pub use app_settings::join_list;
pub use app_settings::list_display;
pub use app_settings::parse_list;
pub use app_settings::step_framework_setting;
pub use app_settings::stepped;
#[cfg(feature = "backdrop")]
pub use attract::AdjustedAttractParameterSets;
#[cfg(feature = "backdrop")]
pub use attract::Attract;
#[cfg(feature = "backdrop")]
pub use attract::AttractConfiguration;
#[cfg(feature = "backdrop")]
pub use attract::AttractConfigurationRestoreOutcome;
#[cfg(feature = "backdrop")]
pub use attract::AttractGrid;
#[cfg(feature = "backdrop")]
pub use attract::AttractGridPresentation;
#[cfg(feature = "backdrop")]
pub use attract::AttractHost;
#[cfg(feature = "backdrop")]
pub use attract::AttractMode;
#[cfg(feature = "backdrop")]
pub use attract::AttractSettings;
#[cfg(feature = "backdrop")]
pub use attract::AttractVisibilityInstruction;
#[cfg(feature = "backdrop")]
pub use attract::AttractWork;
#[cfg(feature = "backdrop")]
pub use attract::BackdropNotice;
#[cfg(feature = "backdrop")]
pub use attract::MovingBandAction;
#[cfg(feature = "backdrop")]
pub use attract::MovingBandPane;
#[cfg(feature = "backdrop")]
pub use attract::MovingTextAction;
#[cfg(feature = "backdrop")]
pub use attract::MovingTextPane;
#[cfg(feature = "backdrop")]
pub use attract::PixelateAction;
#[cfg(feature = "backdrop")]
pub use attract::PixelatePane;
#[cfg(feature = "backdrop")]
pub use attract::SettingsApplicationOutcome;
#[cfg(feature = "backdrop")]
pub use attract::Updates;
#[cfg(feature = "backdrop")]
pub use attract::attract_ground;
#[cfg(feature = "backdrop")]
pub use attract::attract_pane_id;
#[cfg(feature = "backdrop")]
pub use attract::dispatch_attract_key;
#[cfg(feature = "backdrop")]
pub use attract::draw_attract_layers;
#[cfg(feature = "backdrop")]
pub use attract::draw_backdrop_notice;
#[cfg(feature = "backdrop")]
pub use attract::fade_to_background;
#[cfg(feature = "backdrop")]
pub use attract::undo_attract_replacement;
#[cfg(feature = "backdrop")]
pub use backdrop::Backdrop;
#[cfg(feature = "backdrop")]
pub use backdrop::BackdropMonitor;
#[cfg(feature = "backdrop")]
#[doc(hidden)]
pub use backdrop::BackdropMonitorCaptureTestDriver;
#[cfg(feature = "backdrop")]
pub use backdrop::BackdropStatus;
#[cfg(feature = "backdrop")]
pub use backdrop::BandDirection;
#[cfg(feature = "backdrop")]
pub use backdrop::BandFraying;
#[cfg(feature = "backdrop")]
pub use backdrop::BandSettings;
#[cfg(feature = "backdrop")]
pub use backdrop::CaptureAttemptResult;
#[cfg(feature = "backdrop")]
pub use backdrop::CaptureAttemptSequence;
#[cfg(feature = "backdrop")]
#[doc(hidden)]
pub use backdrop::CaptureAttemptTestCase;
#[cfg(feature = "backdrop")]
pub use backdrop::CaptureAttemptWindowSelection;
#[cfg(feature = "backdrop")]
pub use backdrop::CaptureFailure;
#[cfg(feature = "backdrop")]
#[doc(hidden)]
pub use backdrop::CaptureTestDriverError;
#[cfg(feature = "backdrop")]
pub use backdrop::CaptureWindowSelectionMethod;
#[cfg(feature = "backdrop")]
pub use backdrop::CompletedCaptureAttemptDiagnostic;
#[cfg(feature = "backdrop")]
pub use backdrop::DriftingText;
#[cfg(all(feature = "backdrop", target_os = "linux"))]
pub use backdrop::KWinEvaluationFailure;
#[cfg(feature = "backdrop")]
pub use backdrop::LastSuccessfulCaptureWindowId;
#[cfg(feature = "backdrop")]
pub use backdrop::LatestCaptureAttemptWindowSelection;
#[cfg(feature = "backdrop")]
pub use backdrop::PixelFill;
#[cfg(feature = "backdrop")]
pub use backdrop::PixelResolve;
#[cfg(feature = "backdrop")]
pub use backdrop::PixelSettings;
#[cfg(feature = "backdrop")]
pub use backdrop::ResolvingPixels;
#[cfg(feature = "backdrop")]
pub use backdrop::TerminalWindowCandidateSource;
#[cfg(feature = "backdrop")]
pub use backdrop::TextDrift;
#[cfg(feature = "backdrop")]
pub use backdrop::TextFill;
#[cfg(feature = "backdrop")]
pub use backdrop::TextSettings;
#[cfg(feature = "backdrop")]
pub use backdrop::TravelingBand;
#[cfg(feature = "backdrop")]
pub use backdrop::WindowIdentification;
#[cfg(all(feature = "backdrop", target_os = "linux"))]
pub use backdrop::kwin_evaluate;
pub use bar::BarPalette;
pub use bar::BarRegion;
pub use bar::BarSlot;
pub use bar::HintToggleState;
pub use bar::ScanIndicator;
pub use bar::ShortcutState;
pub use bar::StatusBar;
pub use bar::StatusLine;
pub use bar::StatusLineGlobal;
pub use bar::StatusLineNote;
pub use bar::Visibility;
pub use bar::render as render_status_bar;
pub use bar::render_status_line;
pub use bar::status_line_global_spans;
pub use bar::status_line_note_spans;
pub use color_interpolation::interpolate_terminal_color;
pub use color_mode::ColorMode;
pub use constants::ACTIVITY_SPINNER;
pub use constants::BLOCK_BORDER_WIDTH;
pub use constants::BYTES_PER_GIB;
pub use constants::BYTES_PER_KIB;
pub use constants::BYTES_PER_MIB;
pub use constants::FRAME_POLL_MILLIS;
pub use constants::SECTION_HEADER_INDENT;
pub use constants::SECTION_ITEM_INDENT;
pub use copy::ClipboardBackend;
pub use copy::ClipboardError;
pub use copy::CopyLabel;
pub use copy::CopyOutcome;
pub use copy::CopyPayload;
pub use copy::CopySelection;
pub use copy::CopySelectionResult;
pub use copy::SystemClipboard;
pub use copy::show_copy_outcome;
pub use diagnostics::CPU_SMOOTHING_WINDOW_POLLS;
#[cfg(target_os = "macos")]
pub use diagnostics::CoreCluster;
pub use diagnostics::CpuBreakdown;
pub use diagnostics::CpuCoreUsage;
pub use diagnostics::CpuMonitor;
pub use diagnostics::CpuPoller;
pub use diagnostics::CpuSeverity;
pub use diagnostics::CpuUsage;
pub use diagnostics::DiskReadBytes;
pub use diagnostics::DiskReadMeasurement;
pub use diagnostics::GpuUsage;
pub use diagnostics::PERF_LOG_TARGET;
pub use diagnostics::RollingMean;
pub use diagnostics::SLOW_BG_BATCH_MS;
pub use diagnostics::SLOW_FRAME_MS;
pub use diagnostics::SLOW_INPUT_EVENT_MS;
pub use diagnostics::blank_bar_color as cpu_blank_bar_color;
pub use diagnostics::capture_measured_output;
pub use diagnostics::filled_cells as cpu_filled_cells;
pub use diagnostics::init as init_perf_log;
pub use diagnostics::ms as perf_log_ms;
pub use diagnostics::severity as cpu_severity;
pub use disk_usage::HardLinks;
pub use disk_usage::dir_size;
pub use edge_scroll::EdgeAdvance;
pub use edge_scroll::EdgeScroll;
pub use expansion::CollapsedRow;
pub use expansion::ExpansionChange;
pub use expansion::ExpansionModel;
pub use expansion::ExpansionState;
pub use expansion::ExpansionTree;
pub use expansion::RowExpansion;
pub use expansion::RowParent;
pub use expansion::RowPressResult;
pub use external_editor::open_paths_in_editor;
#[cfg(feature = "backdrop")]
pub use favorites::Favorite;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoriteId;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoriteRemovalTarget;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoriteRowRecognition;
#[cfg(feature = "backdrop")]
pub use favorites::FavoriteRows;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoriteSaveOutcome;
#[cfg(feature = "backdrop")]
pub use favorites::FavoritesFileState;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoritesMutation;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoritesMutationError;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::FavoritesRetryInstruction;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::ResolvedBinding;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::UnrecognizedFavoriteRemovalLocator;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::UnrecognizedFavoriteValue;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::favorite_refusal_message;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::load_favorites;
#[cfg(feature = "backdrop")]
#[doc(hidden)]
pub use favorites::parse_favorite_rows_for_test;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::push_favorite;
#[cfg(feature = "backdrop")]
pub(crate) use favorites::remove_favorite;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::FavoritesHost;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::FavoritesOverlay;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::FavoritesOverlayAction;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::FavoritesOverlayPane;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::dispatch_favorites_key;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::draw_favorites_overlay;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::favorites_resize_settled;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::open_favorites;
#[cfg(feature = "backdrop")]
#[doc(hidden)]
pub use favorites_overlay::open_favorites_on_state_for_test;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::poll_favorites;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::save_favorite;
#[cfg(feature = "backdrop")]
pub use favorites_overlay::show_random_favorite;
pub use file_content_hash::FileContentHash;
pub use filesystem::ascii_filename_component;
pub use filesystem::ascii_trimmed_filename_stem;
pub use filesystem::file_size_or_zero;
pub use filesystem::total_bytes_under;
pub use format::format_progressive;
pub use framework::CycleDirection;
pub use framework::Framework;
pub use framework::FrameworkHit;
pub use framework::HitTestRegistry;
pub use framework::Hittable;
pub use framework::InputContext;
pub use framework::ListNavigation;
pub use framework::ModalHit;
pub use framework::OverlayWheel;
pub use framework::PaneFrameChrome;
pub use framework::PaneRegistry;
pub use framework::Renderable;
pub use framework::TabStop;
pub use framework::clear_all_hover;
pub use framework::dispatch_hit_test;
pub use framework::focus_next;
pub use framework::focus_prev;
pub use framework::reconcile_focus_after_toast_change;
pub use framework::render_panes;
pub use framework::wheel_framework_overlay;
pub use home_path::expand_home_path;
pub use home_path::home_relative_path;
pub use input::dispatch_focused_toasts;
pub use input::event_label;
pub use input::last_mouse_pos;
pub use input::matches_open_overlay_toggle;
pub use input::overlay_is_in_text_mode;
pub use input::record_mouse_pos;
pub use input::set_last_mouse_pos_for_test;
pub use keymap::Action;
pub use keymap::ActionMatch;
pub use keymap::AltModifierLabel;
pub use keymap::AppGlobalsLookup;
pub use keymap::Bindings;
pub use keymap::Configuring;
pub use keymap::ExpansionAction;
pub use keymap::FrameworkGlobalShortcutPresentation;
pub use keymap::FrameworkGlobalShortcutVisibility;
pub use keymap::GlobalAction;
pub use keymap::GlobalShortcutRow;
pub use keymap::Globals;
pub use keymap::KeyAlreadyBound;
pub use keymap::KeyBind;
pub use keymap::KeyOutcome;
pub(crate) use keymap::KeyParseError;
pub use keymap::KeySequence;
pub use keymap::Keymap;
pub use keymap::KeymapBuilder;
pub use keymap::KeymapError;
pub use keymap::KeymapHelpRow;
pub use keymap::KeymapHelpRowKind;
pub use keymap::NavAction;
pub use keymap::Navigation;
pub use keymap::NavigationChord;
pub use keymap::NavigationDispatch;
pub use keymap::ReservedVimMotionKey;
pub use keymap::ScopeBindingError;
pub use keymap::ScopeBindingErrorReason;
pub use keymap::ScopeMap;
pub use keymap::ScopeResolveContext;
pub use keymap::Shortcuts;
pub use keymap::SingleKeyScope;
pub use keymap::VimMode;
pub use keymap::canonical_shifted_ascii;
pub use keymap::is_navigation_generated_vim_extra;
pub use keymap::resolve_scope;
pub use keymap::validate_vim_motion_bind;
pub use keymap::vim_motion_conflicts;
pub use layout::Align;
pub use layout::ColumnDef;
pub use layout::ColumnSpec;
pub use layout::ColumnWidth;
pub use layout::ColumnWidths;
pub use layout::HeaderMode;
pub use layout::PaneAxisSize;
pub use layout::PaneGridLayout;
pub use layout::PanePlacement;
pub use layout::PaneSizeSpec;
pub use layout::Placed;
pub use layout::Region;
pub use layout::ResolvedPane;
pub use layout::ResolvedPaneLayout;
pub use layout::ScrollDirection;
pub use layout::ScrollInversion;
pub use layout::Size;
pub use layout::Viewport;
pub use layout::ViewportOverflow;
pub use layout::constraints_for_sizes;
pub use layout::keep_visible_scroll_offset;
pub use layout::overflow_affordance_label;
pub use layout::render_overflow_affordance;
pub use layout::table_row_at;
pub use number_format::format_number;
pub use numeric_alignment::NumericColumnAlignment;
pub use overlays::GlobalShortcutsPane;
pub use overlays::KEYMAP_POPUP_MAX_HEIGHT;
pub use overlays::KeymapCaptureCommand;
pub use overlays::KeymapEditContext;
pub use overlays::KeymapOverlayInputs;
pub use overlays::KeymapPane;
pub use overlays::KeymapUiContext;
pub use overlays::OverlayAction;
pub use overlays::SettingsCommand;
pub use overlays::SettingsLineTarget;
pub use overlays::SettingsPane;
pub use overlays::SettingsRenderOptions;
pub use overlays::SettingsRowHit;
pub use overlays::SettingsSelectionLine;
pub use overlays::dispatch_keymap_action;
pub use overlays::draw_framework_overlay;
pub use overlays::draw_global_shortcuts_overlay;
pub use overlays::draw_keymap_overlay;
pub use overlays::edit_selected_global_shortcut;
pub use overlays::handle_keymap_capture_command;
pub use overlays::handle_keymap_navigation_key;
pub use overlays::keymap_toml;
pub use overlays::migrate_overlay_scopes;
pub use overlays::render_toasts;
pub use overlays::render_toasts_over_grid;
pub use overlays::save_keymap_to_disk;
pub use overlays::write_keymap_toml_section;
pub use pane::FocusedPane;
pub use pane::FrameworkFocusId;
pub use pane::FrameworkOverlayId;
pub use pane::GridLines;
pub use pane::Mode;
pub use pane::Pane;
pub use pane::PaneBorders;
pub use pane::PaneChrome;
pub use pane::PaneFocusState;
pub use pane::PaneFrame;
pub use pane::PaneFrameLabel;
pub use pane::PaneRenderStyles;
pub use pane::PaneSelectionState;
pub use pane::PaneTitleCount;
pub use pane::PaneTitleGroup;
pub use pane::PopupFrame;
pub use pane::RenderFocus;
pub use pane::RuleTitle;
pub use pane::default_pane_chrome;
pub use pane::draw_clipped;
pub use pane::empty_pane_block;
pub use pane::frame_inner;
pub use pane::pane_background;
pub use pane::pane_title;
pub use pane::prefixed_pane_title;
pub use pane::rule_title_label;
pub use pane::screen_ground;
pub use pane::selection_state;
pub use pane::selection_state_for;
pub use pane::selection_style;
pub use pane::share_borders;
pub use path_glob::path_glob_matches;
pub use path_normalization::normalize_path_components;
pub use path_segments::normal_path_segments;
pub use pinned_footer::FooterPlacement;
pub use pinned_footer::footer_placement;
pub use pinned_footer::render_pinned_footer_lines;
pub use process::kernel_parent;
#[cfg(unix)]
pub use process_groups::hard_kill_process_group;
#[cfg(unix)]
pub use process_groups::process_exists;
#[cfg(unix)]
pub use process_groups::process_group_exists;
#[cfg(unix)]
pub use process_groups::terminate_process_group;
pub use process_identity::CurrentProcessIdentityObservation;
pub use process_identity::InsufficientProcessIdentity;
pub use process_identity::ProcessIdentity;
pub use process_identity::StrongProcessIdentityRevalidation;
pub use process_identity::VerifiedProcessIdentity;
pub use process_identity::observe_current_process_identity;
pub use process_identity::revalidate_strong_process_identity;
pub use process_launch::isolate_process_group;
pub use process_launch::kill_child_tree;
pub use progress::CountedPhase;
pub use progress::Denominator;
pub use progress::FailureReason;
pub use progress::KeyedPhase;
pub use progress::Percentage;
pub use progress::PhaseCompletion;
pub use progress::PhaseLifecycle;
pub use progress::ProgressDetail;
pub use progress::ProgressPanelStyle;
pub use progress::ProgressRow;
pub use progress::ProgressState;
pub use progress::progress_panel_body;
pub use runner::FramePhase;
pub use runner::FrameProbe;
pub use runner::NoProbe;
pub use runner::PollWork;
pub use runner::Repaint;
pub use runner::TerminalApp;
pub use runner::VisualDeadline;
pub use runner::dispatch_global_shortcuts_key;
pub use runner::dispatch_key;
pub use runner::dispatch_keymap_key;
pub use runner::run_terminal;
pub use scoped_tasks::run_scoped_pair;
pub use segment_glob::glob_segment_matches;
pub use selected_text::selected_lines_text;
pub use settings_store::LoadedSettings;
pub use settings_store::SettingCodecs;
pub use settings_store::SettingsError;
pub use settings_store::SettingsFileSpec;
pub use settings_store::SettingsRegistry;
pub use settings_store::SettingsRow;
pub use settings_store::SettingsRowIdentity;
pub(crate) use settings_store::SettingsRowKind;
pub use settings_store::SettingsRowPayload;
pub use settings_store::SettingsSection;
pub use settings_store::SettingsStore;
pub use settings_store::read_array;
pub use settings_store::read_bool;
pub use settings_store::read_float;
pub use settings_store::read_int;
pub use settings_store::read_string;
pub use settings_store::write_value;
pub use shell_command::ShellEnvironment;
pub use shell_command::build_shell_command;
pub use shell_command::shell_command_display;
pub use shell_command::shell_environment;
pub use shell_command::shell_escape_path;
pub use shell_command::spawn_shell_command;
pub use shimmer_text::build_shimmer_segments;
pub use source_file_measurements::SourceFileMeasurements;
pub use streaming_text_selection::OutputSelection;
pub use streaming_text_selection::OutputSelectionRange;
pub use streaming_text_selection::StreamingTextSelection;
pub use streaming_text_selection::VisualSelectionSource;
#[cfg(feature = "census-test")]
#[doc(hidden)]
pub use support::StdinEchoExecutable;
#[cfg(feature = "contrast-test")]
pub use support::contrast::covered_contrast_ratio;
pub use table_cell::CellAlignment;
pub use table_cell::CellContent;
pub use table_cell::CellSuffix;
pub use table_cell::CellText;
pub use table_cell::StyledSegment;
pub use table_footer_layout::TableFooterLayout;
pub use table_footer_layout::TableFooterPlacement;
pub use table_viewport::fixed_columns_width;
pub use table_viewport::render_viewport_table;
pub use table_viewport::table_height;
pub use table_viewport::visible_table_rows;
pub use text_alignment::cross_out_text;
pub use text_alignment::display_width;
pub use text_alignment::fit_leading_indent;
pub use text_alignment::pad_center;
pub use text_alignment::pad_left;
pub use text_alignment::pad_right;
pub use text_alignment::value_line;
pub use text_alignment::value_span_line;
pub use theme::Appearance;
pub use theme::AppearanceMode;
pub use theme::BackdropPolicy;
pub use theme::BackgroundTransparency;
pub use theme::DIM_VALUE_ROLE;
pub use theme::DiskUsageTheme;
pub use theme::FinderTheme;
pub use theme::FocusTheme;
pub use theme::FocusedPaneTint;
pub use theme::FrameBackdrop;
pub use theme::Modifiers;
pub use theme::PaneChromeTheme;
pub use theme::RegisterOutcome;
pub use theme::RegistryStatus;
pub use theme::ResolvedTheme;
pub use theme::SemanticTheme;
pub use theme::StatusTheme;
pub use theme::StyleSpec;
pub use theme::TerminalAppearance;
pub use theme::TextTheme;
pub use theme::Theme;
pub use theme::ThemeFamily;
pub use theme::ThemeId;
pub use theme::ThemeLoadError;
pub use theme::ThemeRegistry;
pub use theme::ThemeRuntime;
pub use theme::ThemeSource;
pub use theme::ThemeState;
pub use theme::ThemeVariant;
pub use theme::ThemeVariantFile;
pub use theme::ThemesWatch;
pub use theme::accent_color;
pub use theme::active_border_color;
pub use theme::active_focus_color;
pub use theme::apply_system_appearance;
pub use theme::blend_color;
pub use theme::color_distance;
pub use theme::contrast_ratio;
pub use theme::dim_value_color;
pub use theme::ensure_theme_state_installed;
pub use theme::error_color;
pub use theme::fallback_theme;
pub use theme::finder_match_bg;
pub use theme::focused_pane_tint_enabled;
pub use theme::hover_focus_color;
pub use theme::inactive_border_color;
pub use theme::inactive_title_color;
pub use theme::inline_error_color;
pub use theme::install_theme_state;
pub use theme::label_color;
pub use theme::on_error_color;
pub use theme::registry;
pub use theme::remembered_focus_color;
pub use theme::replace_registry;
pub use theme::resolve_frame_backdrop;
pub use theme::role_color;
pub use theme::role_spec;
pub use theme::role_style;
pub use theme::secondary_text_color;
pub use theme::set_active_theme;
pub use theme::set_focused_pane_tint;
pub use theme::set_transparent_background;
pub use theme::spawn_appearance_poller;
pub use theme::spawn_appearance_watcher;
pub use theme::status_bar_color;
pub use theme::success_color;
pub use theme::text_default;
pub use theme::theme;
pub use theme::title_color;
pub use theme::transparent_background;
pub use theme::warning_color;
pub use tiles::CellContentExtent;
pub use tiles::CellFadeProgress;
pub use tiles::CellIndex;
pub use tiles::CellPoint;
pub use tiles::CellPointer;
pub use tiles::CellPress;
pub use tiles::CellReadoutFade;
pub use tiles::CellTravel;
pub use tiles::FocusLocation;
pub use tiles::FullScreenCell;
pub use tiles::FullScreenSettle;
pub use tiles::FullScreenStep;
pub use tiles::FullScreenView;
pub use tiles::MIN_INITIAL_ROWS;
pub use tiles::RowExceedsTotal;
pub use tiles::RowsReadout;
pub use tiles::SelectedRow;
pub use tiles::ShownRows;
pub use tiles::SummaryFoot;
pub use tiles::SummaryRowAllocation;
pub use tiles::TABLE_CELL;
pub use tiles::TILE_ROWS_CONTENT_LABEL;
pub use tiles::TileAction;
pub use tiles::TileCells;
pub use tiles::TileColumnOrder;
pub use tiles::TileContent;
pub use tiles::TileDemand;
pub use tiles::TileDemands;
pub use tiles::TileGrid;
pub use tiles::TileGridContents;
pub use tiles::TileGridHost;
pub use tiles::TileGridPane;
pub use tiles::TileGrowth;
pub use tiles::TilePick;
pub use tiles::TilePlacement;
pub use tiles::TileWidthFloor;
pub use tiles::draw_tile_cell;
pub use tiles::draw_tile_grid;
pub use tiles::handle_tile_click;
pub use tiles::handle_tile_scroll;
pub use time_format::parse_rfc3339_timestamp;
pub use toasts::ColoredToastId;
pub use toasts::ReactivateOutcome;
pub use toasts::RunBreaks;
pub use toasts::RunningEntry;
pub use toasts::RunningToastSlot;
pub use toasts::RunningTracker;
pub use toasts::ToastActivation;
pub use toasts::ToastCommand;
pub use toasts::ToastCountdownState;
pub use toasts::ToastDuration;
pub use toasts::ToastFocus;
pub use toasts::ToastHit;
pub use toasts::ToastId;
pub use toasts::ToastLingerState;
pub(crate) use toasts::ToastPlacement;
pub use toasts::ToastRun;
pub use toasts::ToastSettings;
pub use toasts::ToastStyle;
pub use toasts::ToastTaskId;
pub use toasts::ToastVisualDeadline;
pub use toasts::Toasts;
pub use toasts::ToastsRenderCtx;
pub use toasts::TrackedItem;
pub use toasts::TrackedItemActivity;
pub use toasts::TrackedItemElapsed;
pub use toasts::TrackedItemKey;
pub use toasts::TrackedItemLifecycle;
pub use toasts::TrackedItemTiming;
pub use toasts::format_toast_items;
pub use toasts::sync_running_task;
pub use toasts::toast_body_width;
pub use visual_row_hit_layout::VisualRowHit;
pub use visual_row_hit_layout::VisualRowHitLayout;
pub use visual_row_hit_layout::VisualRowSpan;
pub use watched_file::WatchedFile;
pub use wrap::wrapped;
