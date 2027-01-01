# Changelog

All notable changes to this crate will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this crate adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `run_scoped_pair` runs two tasks on their own threads and returns both results. A full rayon pool cannot delay their start.
- `capture_measured_output` runs a command and returns its output with the disk reads of the child. The reads are measured on Linux when trace logging is on.
- `Toasts::select_active_card` selects an active toast by ID and returns its row. `Framework::select_framework_overlay_row` selects a row in the keymap, settings or global shortcuts overlay. `Framework::set_hovered_row` marks the row under the pointer in the toast pane, keymap or settings.
- `render_toasts_over_grid` draws the framework's toasts over a `TileGrid` and keeps their cards out of the protected frame feet.
- Grid animations hold their position during pause and continue from that position on resume.
- `FullScreenView` and `FullScreenCell` keep one tile's identity, motion clock and app policy state on its way to and from the full pane. `FullScreenStep` and `FullScreenSettle` tell the app what to draw. Clicks and pointer regions read the drawn full-screen tile first.
- `FullScreenView::status_hint` gives the status slot for the view: the app's expand action in the grid, and `esc collapse` while a tile shows.
- Add `contrast_ratio`, which measures the WCAG contrast of two explicit colours with the palette of `blend_color`.
- Show the process CPU beside uptime in each framework status line. Update both once each second.
- Add `Framework::tick_status` and `Framework::status_visual_deadline` so an app with its own event loop keeps the status line current.

- `StatusLine::with_hint_notes` draws mode notes in the enabled shortcut label ink. Other notes keep their styles.
- Global shortcut hints can show toggle values independently of shortcut availability.

- Add the optional `text.dim_value` theme role and `dim_value_color()` accessor. Secondary text supplies the fallback.
- `ExpansionModel::press_row` and `RowPressResult` share branch toggling and leaf handling across applications.
- `TileGrid::cell_index` resolves current content identity without painted coordinates.

- `CellPress` forwards tile title presses through `TileGridHost::cell_pressed` and preserves the content hook for existing hosts.
- `SummaryFoot::WithOptionalSuffix` preserves the prefix when the suffix does not fit.
- `StatusLineGlobal::fixed` uses the shared hint renderer for fixed modal keys.
- `TileGrid::prepare_covered` updates covered grid geometry without painting. `cell_travel_duration` exposes the shared travel duration.

- `StatusLineGlobal::after_uptime` omits an optional hint when uptime and the other status items need its space.
- `TileGrid::draw_cell_view` paints one cell with grid travel. `CellTravel` sets its endpoints and elapsed time. `RowsReadout::shown` reports a row range.
- `ColorMode::clear_colors` preserves terminal text modifiers when `NO_COLOR` disables colours.
- Add `ExpansionModel`, `ExpansionTree`, and shared expansion actions and keys for application trees.
- `wheel_framework_overlay` and `OverlayWheel` route a mouse wheel over the settings, keymap or global shortcuts overlay through the settings host; a host clears its own state first with `SettingsHost::before_settings_navigation`.
- `CellFadeProgress` carries entry blend rounding through `TileCells::readout_progress`, so cell text and numeric readouts share exact ink.
- `RowsReadout` and `TileCells::rows_readout` let a tile foot name the selected row, `content rows: 3 of 12`; a checked constructor refuses a row past the total, and the default keeps `content rows: 12`.
- Tile grids can reserve the summary’s measured rows before sharing the remaining rows among tiles.
- `ThemeRegistry::from_dir_with_parser` lets applications validate their own theme families while sharing deterministic directory loading, failed-file reporting and built-in role inheritance.
- `ThemeSource` names built-in-only and directory theme sources at the parser boundary.
- Shared `Viewport::navigate`, `Viewport::scroll_if_contains` and `table_row_at` support list navigation and table clicks. `TerminalApp::scroll` and `TileGridHost::cell_scrolled` forward wheel input to the tile under the pointer without moving focus.

### Changed

- **Breaking:** Replace `NoToastAction` with `std::convert::Infallible`. `NoProbe` is now a unit struct and still implements `FrameProbe`.
- Rename the display hold state to `Updates::Paused`.
- **Breaking:** Rename `CellClick` to `CellPointer` for press and wheel input.
- **Breaking:** `TileGrid::draw_cell_view` takes `&mut self`, so it can record the drawn tile for input.
- **Breaking:** `ExpansionAction::key_bindings` takes no argument and binds row expand and collapse to plain Right and Left.

- Choose tile columns from the demand at each candidate width, and reuse the selected layout while its inputs stay equal.
- Titled rules keep their title when the rule has four more cells than the title.
- `PopupFrame` requires `color_mode`. It draws a thick, bold border for `NoColor` and a plain border for `Colored`.
- Pass `ColorMode` to pane chrome, selection styles, overlays, and tile drawing.
- Tile grids request a frame only when the drawn geometry or appearance changes; input uses the same last-painted record.
- `handle_tile_scroll` gives each wheel step to an open settings, keymap or global shortcuts overlay through `wheel_framework_overlay` first; the tile behind the overlay does not scroll.
- On an opaque screen, the focus tint fills the whole interior of a focused tile, empty rows and the foot included. On a transparent screen, a tile paints no ground and focus shows only as the lit border.
- `PaneChrome::paint_tile_ground` paints the tile ground only on opaque screens and returns the fade colour, so transparent tiles keep fading toward the theme ground.

### Fixed

- A toast placed while a tile grid moves finds its rows again on the first settled frame, then keeps them.
- A toast over a tile grid keeps its place and its close button while grid cells change height. It no longer hides and slides in again. It moves once when a protected frame foot reaches it, and it finds new rows when a card has less than its full height.
- Make the selected settings row readable in every shipped theme.
- Wrap settings values at words or path separators and keep a space before the border.
- Keep the first body character when indentation fills a toast row. Preserve oversized graphemes in `wrapped`.
- Mark hard word breaks in toast bodies with `…`. Keep body measurement and fading text on the same lines.
- Omit a toast title when its first readable word cannot fit beside the close button.

- A pane title that fits only without its side spaces draws without them, so the whole title shows.
- A toast message cuts with `…`, never with ASCII dots, and never after a rule piece or a space.
- Toast cards use available side-gap space to keep warning titles and close buttons whole.
- Opaque toast cards paint the theme background and use theme colours. Transparent cards keep their existing colours.
- Draw normal toast page marks in the theme's default text colour so the footer remains readable.

- Cut pane titles keep a blank cell before the corner or joint.

- Pane titles use their trailing padding cell before they cut text.
- Progress rows keep whole labels and reduce bars or counts first.
- Toasts keep a blank cell before the close button. Opening cards keep their first sentence together when space permits.
- Toast cards grow for their title before they cut it with an ellipsis.
- Sentence cards reserve their required rows before stack allocation. Their exit animation still reduces their height.

- Startup toast cards keep a bottom gap while opening in panes with at least six interior rows.
- Toast page capacity reserves that gap before the opening animation starts.
- Opening toast cards keep their bottom gap when the drawn rows fit. Progress labels use the space beside their own suffix.
- Toasts mark hidden rows on the bottom border with the shared page mark. The page count stays fixed during opening. Small panes keep their titles and borders. Startup rows keep their progress bars and percentages inside the corner pane.
- `TileGrid::cell_at` resolves the last painted piece during motion and between body paints.

- Toast stacks stay in their placement corner and show fewer rows when space is short. Cards preserve pane borders, titles, and unrelated content.
- Wrap long Settings paths at slashes when a path part fits the content width.

- Optional status hints keep one trailing cell after the shortcuts hint.

- Optional status hints keep two cells before the next shortcut.

- The selected row in the global shortcuts overlay has one highlight width.
- Tile growth, floor and area changes rebuild cached motion endpoints before reusing their bands and row measurements; unchanged frames reuse endpoint admission.
- Resizing during queued tile removals returns focus from a removed command to the summary, keeping Tab and arrow navigation active.
- Narrow grids admit only columns whose residents fit their row budget, preventing a divider panic during tile motion.
- Settings: a row change ends an open edit, so Enter cannot save the text into another row. Navigation before the first draw reaches every row.
- Config rewrites preserve unknown keys and comments.
- A cell holding hundreds of rows no longer stalls the grid; each cell's content is measured at most once per height in a frame.
- Moving panes clip their contents to the destination buffer as well as their column, preventing a startup panic when a tile overhangs the terminal's bottom edge.

### Added
- `SemanticTheme::on_error` and `on_error_color()` supply the foreground for error backgrounds; existing theme files default it to white.
- The provided `TileCells::prepare_frame` requests current allocations lazily and sets shared content widths before demand and allocation measurements; `TileGrid::painted_summary_frames` returns the summary clips painted by the shared `draw_tile_grid` pipeline.
- `Toasts::area_avoiding_frames` keeps cards and their cleared gaps outside frame feet, while allowing room below short frames and in other columns.
- `TileGridHost::cell_clicked` receives `CellPoint` coordinates relative to a cell’s content after a left press focuses it; border presses only focus. Existing hosts keep their current behavior.
- The provided `TerminalApp::panic_log` names a file `run_terminal`'s panic hook appends each panic to -- the time, where it was raised, its message and a backtrace. Once the terminal is restored the hook prints the file's path to standard error; a failed write prints nothing. `chrono` is now a dependency without the `backdrop` feature.
- `CellContentExtent` and the provided `TileCells::content_extent` method let a cell mark source omissions in its foot without changing its measured row demand; `TileCells::readout_rows` excludes surrendered decoration from the displayed count.
- `CellReadoutFade`, `CellFadeProgress` and the provided `TileCells::readout_fade` method let apps fade a cell's foot with its contents; existing providers keep unfaded readouts.
- `TileCells::rows_kept` separates the rows a cell retains before lending room to its column mates from the rows its content paints.
- `TileView` configures `tiles.view` as `summary` or `cells`; `TileGrid::set_view`, `FrameworkSetting::TileView`, `AppConfig::tile_view_mut` and `SettingsRows::tile_view` connect it to each app and its settings overlay.
- `SummaryFoot` and `TileCells::summary_foot` let an app write text at the left end of the summary cell's readout row. The text is drawn whole or not at all, and the rows readout stays right-aligned when both lines fit.

### Changed
- Narrow grids choose fewer tile columns at the application’s core width and keep the fitted summary width before sharing rows.
- `SettingsPane::viewport_mut` is removed, so callers cannot change the selected row past edit cancellation. Use `set_content_area`, `set_scroll_offset` and `set_hovered` for layout and hover; use `select_row` to change the selection. `SettingsHost` gains the required `settings_row_count`.
- Config writes remove the app’s declared retired keys while preserving unknown keys, comments and unchanged files.
- Removed the `auto` tile view because it drew the same as `cells`; a saved `auto` view loads as `cells`.
- `TileCells::group_title` returns a styled `Line`; `GridLines::add_titled` accepts any `Into<Line>`, including existing spans and strings. Title segments retain their styles through focus, clipping and motion.
- A summary that borrows a row protects its retained content while its separators yield to a mate's hidden content; separators use a mate's blank spare row first.
- Wrapping takes the latest permitted punctuation break, including a slash after a hyphen.
- Tile allocation uses painted rows for receiving steps and retained rows for donors; separators restore from unused space without displacing painted content.
- Toast timing, activation, focus and tracked-item lifetimes use named public states while preserving their rendered output.
- Cell foot readouts and summary foot spans follow the fade and ground of their contents.
- Toast bodies retain styled runs with explicit line-break policies, words that fit move whole to a fresh line, and cards keep one cleared row above, below and between them.
- The tile grid cells view shows command cells whenever every cell fits the area at its floor; the area alone decides, and rows a cell cannot show go to its hidden count. The choice changes on settled frames and stays fixed through motion.
- Tile columns give available rows first to cells below their exact framed demand. A summary no more than half a position short borrows the difference from its tallest mates without taking any tile below its height floor.
- `wrapped` is the shared boundary-aware text wrapper, including comma break points; toast bodies retain their written spacing, and `render_toasts` now takes the body area it draws within.
- Toast cards grow to the rows their bodies draw at the available card width, wrap each explicit line through `wrapped`, pad the body on both sides, fill widths that leave less than eight cells beside them, and reserve an available action row; when the stack gives a body fewer rows, its last visible row ends in `…`.
- `TileGrid::set_min_tile_width` lets an app set its own tile floor. When every arrangement the grid may draw does not fit that floor, the summary fills the area while the cells and their focus wait off-screen.
- `TileGrid::set_min_tile_height` lets an app set its own tile-height floor. Settled tiles and resident pieces in motion keep that height at shared borders, and an arrangement without enough room stays summarized until it fits.
- Keep one cleared cell on each side of every toast card.
- Status-line regions draw only while each complete item fits: global shortcuts outlast notes, the scan indicator and uptime precede and outlast navigation, and the centre appears only when it fits between the sides.
- Tile foot readouts choose the widest complete form that fits; a cell with one interior row gives it to its contents and draws no readout.
- Border titles that outgrow their row end in `…` instead of being cut without a mark.
- `TileGrid` lets the summary count as two cells, then three, up to what its column holds, whenever normal rebalancing leaves it short, pushing every other cell one place on; it gives each cell back once it fits in fewer. Cell numbers stay logical, the summary is served before the focus ring in its column, and at the fit limit it is clipped as before.

### Fixed
- A summary spanning column bands clears their dividers from its interior and keeps the border joins to the columns below.
- The tile grid cells view no longer drops every command cell when tall column mates leave the summary fewer rows than it draws alone.
- Grid drawing prepares content before one demand-measurement pass and sync per frame, keeping unchanged reserved layouts settled. Providers with default preparation do not resolve a preliminary drawing.
- Moving panes stop at buffer edges, and the last band divider keeps every piece inside its column band.
- Moving tile heights keep destination bounds ordered when a previous allocation falls outside the destination's permitted height range.
- Panics restore raw mode, mouse reporting, the alternate screen and cursor visibility before printing the panic message, while retaining iTerm2 profile restoration.
- Tile motion keeps pieces inside their column bands, gives resident cells’ transferable spare rows at once, and lets a waiting command claim a key’s opening within the same motion. Content changes keep emptied residents at their height floor beside cutting mates and retarget filled destinations on the same clock. Entering and departing cells slide throughout that clock.
- An incomplete tile gives unused content rows to column mates that can paint them, including optional ancestry rows. The motion ends at the same filled allocation the settled frame uses.
- Cells added or removed within a column slide through intermediate heights. Spare-row sharing keeps opening and closing allocations at their nearest filled height, and transfers without content-step gaps round once per column so fractional steps do not wait until the final frame.
- A queued tile key keeps the preceding frame's cell heights in unchanged column bounds. Whole moving pieces lend only rows their endpoint heights permit, so an unchanged cell never lends a row and takes it back within that key.
- Arriving and departing tile pieces take no edge row from their neighbours until they have a body row, including when moving heights are snapped to content steps.
- One tile-grid key moves slot and summary-depth changes together, an arriving piece waits for its first body row before drawing a line, and a whole moving piece lends spare rows to a cutting column mate.
- Moving tile pieces begin at the exact geometry the last settled frame drew and use the nearest shared dividers whose content areas are filled, while closing-column heights stay unchanged. Each resident height stays between its recorded source and destination even when cumulative dividers pass both endpoint positions, and a pane resized during motion draws the destination wholly inside its new area.
- Every settled tile frame refreshes its row answers, with painted and retained rows measured together once per cell size.
- `appearance.mode = "auto"` selects the theme for the system's remembered light or dark setting at startup and after a change; before the system supplies a setting it selects dark as before.
- A pane moving between tile-grid columns carries the screen ground under its border ring and keeps its contents off the column's frame. Its nearest content row arrives with the first visible row of its slot, and no interior row falls back to the screen ground as the pane closes. The frame stays whole while columns and cells move, without outward stubs or a second line from a piece whose body is not yet visible. Touching cells and columns keep one shared line throughout openings, closings, row changes and column crossings. A closing column keeps every cell at its starting height while it narrows, including below a widened summary, and every moving cell keeps exactly one title visible.

## [0.8.0] - 2026-10-06

### Added
- `[appearance] transparent`, on by default: `AppearanceConfig::transparent`, stepped as `transparent` under Appearance in the settings overlay (`FrameworkSetting::Transparent`), and mirrored into the theme state by `install_theme` and `apply_settings`; `transparent_background` and `set_transparent_background` read and set it. On, nothing paints a background under the app's main screen -- the focused-pane tint included -- so a transparent terminal window shows the desktop behind every cell. Off, `screen_ground` answers the theme's `text.bg_focus` for the app to paint the screen solid, and `draw_tile_grid` paints it under the grid while the contents are shown.
- `AppIdentity` names an app to the framework: the directory its files live in under the OS config root, its binary name, and its `[appearance]` defaults, with `config_path`, `keymap_path` and `themes_dir` resolved from them. `LoadedConfig<C>` reads the app's own serde config struct from `config.toml`, runs on defaults and keeps the text when the file does not parse, writes back a file that does not spell out every setting, and `save`s edits, keeping the struct's key order. `AppearanceConfig<I>` is the `[appearance]` table, taking the value of any key the file leaves out from `I`. `install_theme` builds the theme registry from the app's built-ins plus `themes/*.toml`, resolves the table against it and installs it.
- The settings overlay an app shows under `s`: `SettingsRows<S>` composes its rows, with builders for the rows the framework owns (the `[appearance]` steppers, `initial rows`, the Files paths and the Notices) between the app's own sections, steppers and read-only values, and answers which `SettingTarget` the selected row edits. `step_framework_setting` steps a `FrameworkSetting` and `apply_settings` re-resolves the theme and saves, through the `AppConfig` trait the app's config struct implements; `stepped` and `SettingStep` are the wrapping step every stepper uses. `draw_settings` fits the popup to its widest row. `SettingsNavigation<A>` is the navigation scope that moves through it, for an app implementing `SettingsHost`. `InitialRows` is `tiles.initial_rows`, serialized as the bare integer.
- `BarPalette::themed` styles the status line from the installed theme, and `StatusLineNote::flag` is a note that is a label alone. `draw_keymap_overlay` and `draw_global_shortcuts_overlay` draw the keymap overlay and the `?` popup over the whole frame. `render_toasts` draws the toasts over the whole frame, and `draw_framework_overlay` draws whichever framework overlay is open, settings with the app's rows among them.
- `run_terminal` runs an app from taking the terminal to handing it back: raw mode, the alternate screen and mouse reporting, and in iTerm2 the app's profile, put back on exit and on a panic; frames paced against a fixed deadline, a burst of resize events drained before the next draw, the whole screen written over every two seconds; and a relaunch of the binary with its arguments on a restart. The app implements `TerminalApp` -- its keymap, frame and click, and hooks the loop and the key ladder call at fixed points -- folds its per-pass work in through a `PollWork` that answers with a `Repaint`, and times the loop through a `FrameProbe` (`NoProbe` times nothing), whose provided `timed`, `note` and `trace` time a `FramePhase` of the app's own frame, write a line of their own to the probe's log, and ask for every frame in full. `VisualDeadline` is the earliest moment the app needs a frame with no event behind it. `dispatch_key` is the key ladder: the app's modal, an open framework overlay, the attract hook, the framework globals, then the app's own globals.
- `TileGrid<Id>`, the animated grid of bordered cells `cargo-tile` draws: a summary cell and one cell per group the app names by its own `Id`, divided by what each cell asks for through `TileDemands` and laid out as `TilePlacement`s a frame at a time. `TileAction` and `TileGrid::apply` carry out adding and removing cells and moving focus; `TABLE_CELL` and `MIN_INITIAL_ROWS` fix the summary's cell number and the floor on the first column's rows. `draw_tile_grid` draws it, with the app's `TileCells` supplying each cell's rows and contents and the grid adding the shared borders, a rows readout along each cell's foot and the number an empty cell carries; `TileGridContents` hides the contents while leaving the frames, and `draw_tile_cell` draws one cell's interior alone. `TILE_ROWS_CONTENT_LABEL` is the readout's leading label. An app whose body is the grid implements `TileGridHost` and registers `TileGridPane`, which keeps the status line's navigation region off and walks the cells on Tab; `handle_tile_click` is its click, focusing a cell or selecting a row of an open framework overlay by the `TilePick` the hit-test ladder answers. The doc-hidden `TileGrid::settle_for_test` finishes every queued step at once for tests. `TileCells::group_title` titles a group's cell in its top border as a `Span`, whose style is patched over the chrome's title style, left off while the contents are hidden.
- With the `backdrop` feature, what an app's frame calls around the attract screen: `Updates` says whether the display takes new work in or is held still, `fade_to_background` carries a region's text toward the colour each cell is painted on, and `attract_ground` is the colour it goes toward where a cell is painted on nothing. `Attract<P>` is the attract screen's controller, moved from `cargo-tile`: when it comes on and goes, its fade, which `AttractMode` it draws with which `AttractSettings`, randomizing and undoing a replacement, and `frame_due`, the frames it asks the event loop for; it answers each frame with an `AttractGrid` for the app's `AttractWork`, and writes to the app's `FrameProbe`. An app implements `AttractHost` to carry it, naming the app pane ids its `MovingBandPane`, `MovingTextPane` and `PixelatePane` scopes register under (`MovingBandAction`, `MovingTextAction` and `PixelateAction`, in the `attract_moving_band`, `attract_moving_text` and `attract_pixelate` tables); `dispatch_attract_key` is the attract hook, `undo_attract_replacement` the undo global's toast and `attract_pane_id` the id for a mode. `draw_attract_layers` draws the attract screen's share of a frame: the advance, the app's panes as the `AttractGrid` calls for, the animation over them and the notice. `draw_backdrop_notice` writes the `BackdropNotice` line where there is no desktop to draw, saying capture is unavailable in the words of the app probe's `FrameProbe::BACKDROP_UNAVAILABLE_NOTICE`. The attract favorites moved from `cargo-tile` too, kept in `favorites.toml` beside the app's `config.toml` and read without dropping anything the running version cannot read; a load answers a `FavoritesFileState` holding `FavoriteRows`, each recognized row a `Favorite`. The favorites overlay moved from `cargo-tile` as well: an app implements `FavoritesHost` to keep a `FavoritesOverlay` and name the app pane id its `FavoritesOverlayPane` scope (`FavoritesOverlayAction`, in the `favorites` table) registers under, calls `dispatch_favorites_key`, `favorites_resize_settled` and `poll_favorites` from its modal-key, resize-settled and poll hooks, and dispatches its save, open and random-favorite globals to `save_favorite`, `open_favorites` and `show_random_favorite`. The overlay finds the save and open keys it names by their TOML names, `save_favorite` and `open_favorites`.
- `kwin_evaluate`, with the `backdrop` feature on Linux: evaluates one JavaScript expression inside `KWin` through the session bus and answers its text, or `None` where there is no bus, `KWin` refuses the script, or no answer comes back within five seconds. The backdrop reads the stacking order through it.
- KDE Plasma: the backdrop draws the windows really standing under the terminal, over the real wallpaper, assembled from `KWin`'s stacking order and one `ScreenShot2` capture per window. Without the desktop entry `KWin` requires, the wallpaper reconstruction stands as before.
- `ResolvingPixels`, a third attract animation: a travelling wave of coarseness over the backdrop, clumping cells into blocks that share a colour. `PixelResolve` and `PixelFill` say how a block hands its cells back and what a cell is drawn with.
- `DriftingText`, a second attract animation: each line a ring of characters drifting the way a `BandDirection` names, in the backdrop's colours. `TextDrift`, `spread_wider` and `spread_narrower` steer how far the lanes' speeds run apart.
- `BandSettings`, `TextSettings` and `PixelSettings` expose each animation's steerable parameters, restored through its steering transitions or generated from a seed.
- The keymap overlay lays its sections out in as many columns as the popup allows, so a tall keymap is read rather than scrolled; clicks read both axes.
- `BackdropMonitor::identify` settles which of the emulator's windows this app is drawn in, by having the terminal briefly wear a title only this process knows.
- `BandFraying` and `cycle_fraying` step through the four fraying settings one edge at a time; `tail_faster` and `tail_slower` set how fast an edge frays.
- Steer a `TravelingBand` while it runs: `set_direction`, `widen`, `narrow`, `speed_up`, `slow_down`, each clamping in the band so a held key can be handed straight through.
- `kernel_parent` reads a process's parent where sysinfo leaves it unset -- on macOS, any process another user owns, `/usr/bin/login` among them.
- The `backdrop` feature: `BackdropMonitor::current()` answers what is behind a rectangle of the grid, one colour per cell, capturing on a worker thread while the window's position is re-read every frame so the colours follow a drag. Off by default, and `None` off macOS or where Screen Recording is refused.
- `color_distance` answers how far apart two colours look, weighted the redmean way rather than counting channels equally.
- `Pane::cycle_step`, the app-pane counterpart of `Toasts::try_consume_cycle_step`: a pane with a ring of its own gets first refusal on each Tab step.
- `PaneBorders` decides whether neighbouring panes share the cells their borders fall on -- `Shared` is what 0.7.0 did, `Separate` gives each pane a closed box.
- `blend_color` and `pane_background` draw text part of the way between two colours, which a cell needs because it holds three opaque bytes and nowhere to put a fourth.
- `TileFill` is `tiles.fill`, spelled `add_new` or `redistribute` in `config.toml`: whether a new column of the tile grid holds only the cells past the full columns, or the cells are dealt over the same number of columns as evenly as they go, the first `cells % columns` columns one taller. `Redistribute` is the default. `SettingsRows::tile_fill` pushes its `fill` stepper, which `FrameworkSetting::TileFill` steps through `AppConfig::tile_fill_mut`.
- `TileGrowth::widen_summary` is `tiles.widen_summary`: the summary cell widens over the next columns, one at a time, until the widest line the app reports in `TileDemands::summary_width` fits or it reaches the right edge. It keeps the height its own column gives it, the cells of each column it covers divide what is left below it, and a column whose cells would no longer fit below it stops it there. As it widens the cells under its edge move down first and it spreads into the room they leave; narrowing runs the other way round. The arrows treat a widened summary as heading every column it covers. `SettingsRows::widen_summary` pushes its `widen summary` stepper, which `FrameworkSetting::WidenSummary` steps through `AppConfig::widen_summary_mut`.
- `SettingTarget::AppText` and `SettingsRows::text` add a settings row typed in as text: Enter opens an editor on the text `SettingsHost::setting_text` answers, Enter again hands what was typed to `SettingsHost::commit_setting_text`, and Esc, or selecting another row, drops the edit. `parse_list`, `join_list`, `list_display` and `LIST_SEPARATOR` read and write such a row as a list of entries.

### Changed
- Under `PaneBorders::Shared`, the focused pane's border lights whenever no tint is painted, since nothing else is left to mark focus. With the tint painted, every shared line keeps the inactive shade as before.
- **Breaking:** `TileGrid::set_layout`, `sync`, `placements` and `apply`, and `draw_tile_grid`, take a `TileGrowth` -- the `initial_rows` and `fill` of the app's `[tiles]` table -- in place of the bare `initial_rows`. `TileGrowth::default` is what an app's defaults give. `AppConfig` gains the required `tile_fill_mut`.
- **Breaking:** `TileGrowth` gains the `widen_summary` field and `TileDemands` the `summary_width` field, so a struct literal of either names them; `AppConfig` gains the required `widen_summary_mut`, and `FrameworkSetting` the `WidenSummary` variant.
- **Breaking:** `GridLines::add_titled` takes anything that converts into a `Span` rather than into a `String`, and writes the title in the chrome's title style under the pane's focus with the span's own style patched over it. A `&str`, `String` or `Cow<str>` title draws as before; a `char` or `Box<str>` has to be turned into a `String` first.
- `DriftingText`'s lanes merge into one another rather than meeting at an edge: `merged` pulls the smoothstep back toward a straight ramp by `TEXT_LANE_BODY_PERCENT`.
- `DEFAULT_TEXT_SPEED` drops from 12 cells a second to 9.
- The drifting field's lanes are dealt uneven thicknesses within `TEXT_LANE_SPREAD_PERCENT` of the nominal; bands all one size read as a ruled grid.
- `DriftingText` and `TravelingBand` paint the cell behind each character as well as the character, `TEXT_BEHIND_FADE` and `BAND_BEHIND_FADE` apart, so the picture lines up with itself.
- `DriftingText`'s lane speeds travel along the field instead of standing where they were dealt, read as a ring so the pattern has no edge to cross.
- `DriftingText` deals each line a ring of numbers rather than characters and `TextFill` says how they are drawn, so sub-cell travel is no longer discarded; `set_direction` carries the field over instead of re-dealing it.
- `TravelingBand` staggers where each offset begins its lap, so a shallow strip no longer leaves the same run of grid empty on every offset.
- The keymap overlay sizes its description column to the widest description and widens the popup to fit, rather than padding to a fixed 25 columns.
- A band standing as deep as the grid lights every line: both edges are read as runs on the ring it travels.
- A band turned between the sideways and the up-and-down axis keeps the depth a ruler would measure rather than the count of cells, which a cell twice as tall as it is wide doubled.
- A band is never deeper than the grid it crosses, rather than stopping at a fixed two hundred.
- Both of a band's edges enter and leave a line in proportion to how far across it they are; whole-line steps read as hesitation.
- Poll frames every eight milliseconds rather than sixteen, which is under the refresh interval of the displays these apps run on.
- Work the band's travel out in microseconds rather than milliseconds, which rounded a twenty-millisecond frame down to nineteen.
- Ask the window server where the terminal stands from a thread of its own, not the render loop, where a capture in flight ahead of it cost tens of milliseconds.
- Every cell a `TravelingBand` covers is drawn in exactly the backdrop's colour there, front to back, since a terminal cell carries no alpha to spend.
- A `TravelingBand` wraps rather than clearing the far edge and starting over, so the grid is never empty between passes.
- A band leaving fades toward whatever each cell is already painted on; `ground` stands in only where a cell is painted on nothing.
- The bar's `Tab pane` row is drawn only where the step has somewhere to land.
- **Breaking:** `render_panes` and `GridLines::render` take a `PaneBorders`, and `render_panes` asks `PaneBorders::pane_area` rather than calling `share_borders` itself.
- Restore the focused-border colour 0.7.0 removed -- `PaneChromeTheme::active_border`, `PaneChrome::active_border`, `active_border_color()` and `border_style(focused)` -- since the reasoning for dropping it holds only under `PaneBorders::Shared`.
- `PaneChromeTheme::active_border` is `Option<StyleSpec>` and defaults to the focused title's colour, so a theme written while the key was ignored still loads.
- Narrow `SECTION_HEADER_INDENT` to one space from two and `SECTION_ITEM_INDENT` to one from four, so a header and its items start in the same column.
- A custom theme variant takes any `[variants.roles]` key its file leaves out from the built-in it replaces, or, under a new name, from the first built-in of its appearance.
- `Attract` has no hidden state: giving the grid back returns the screen to the roster, which brings the attract screen back over an idle grid after the same quiet seconds it waits out when work ends.

### Fixed
- A toast with an entrance duration of zero is drawn at its full height from the start. The duration was clamped to one millisecond per line, so a draw just after the push showed the toast cut short.
- An unfocused pane's cursor row keeps its selection colour while the mouse rests on it. Hover outranked the remembered selection, so pointing at the row hid where the pane's selection was.
- `tui_pane` builds with default features off: the clipboard imports now sit behind the `clipboard` feature like the code that uses them.
- KDE backdrop: a window underneath is drawn at its `frameGeometry`, with `include-shadow: false` so the capture covers exactly that. Placed by `bufferGeometry` -- which `KWin` reports as the client area inside the title bar, or the shadowed frame on a window that decorates itself -- every window stood tens of pixels right of and below where it really was, while the wallpaper lined up exactly.
- KDE backdrop: the window stack is read on every capture and a picture kept only while its arrangement stands, so a window that moved or closed no longer lingers for the whole `COMPOSITE_HOLD`. The read costs five milliseconds against a capture per window.
- `Desktop::placement` reads the terminal's current cell count rather than the capture's, which after a resize gave a negative padding and placed a halved window 86 columns off the display. The cell *size* still comes from the capture.
- KDE backdrop: a window the user has dragged keeps working. `KWin` reports its geometry with a fraction on the end, which parsed as no whole coordinate and dropped the window from the stack, silently giving the composite back to the wallpaper.
- The backdrop captures with CoreGraphics `CGWindowListCreateImage` rather than ScreenCaptureKit, whose screenshot and shareable-content calls block one another across processes.
- `CaptureFailure::CaptureWorkerReplaced` distinguishes a worker abandoned after a second consecutive missed deadline from a single missed attempt.
- The backdrop monitor replaces a capture worker only after a second consecutive missed deadline, and a returned result restores its replacement allowance.
- `window_titles`, `window_titled` and `window_at` ask CoreGraphics rather than `SCShareableContent` -- seventy milliseconds against a few hundred microseconds, paid on the thread that draws.
- The marker title `identify` sets stays on until a pass finds it or the passes run out; taken off within its own pass, no window was ever caught wearing it.
- `named_emulator_windows` takes the `.app` extension off `TERM_PROGRAM` before folding it, so `iTerm.app` no longer folds to `itermapp` and matches nothing.
- `display_under` settles for the display nearest the window's centre rather than the first, which is the primary -- the display a window standing elsewhere is least likely to be on.
- The backdrop divides the terminal's reported text area by the display's backing scale factor, since `TIOCGWINSZ` answers in pixels where everything it is measured against is in points.
- The grid a capture is reduced to rounds up to cover the whole display, rather than leaving the bottom row of a full-height window unpainted.
- `BackdropMonitor::identify` asks the terminal outright where its window stands, with the xterm position report, before falling back to a marker title the reader may have pinned over.
- `BackdropMonitor::identify` is retried on a pace until it settles; one unpaced burst covered milliseconds where the marker needed hundreds to cross the pty.
- The backdrop finds the emulator's windows by `TERM_PROGRAM` where the parent chain does not reach it -- an emulator hosting its sessions in a server process is in nobody's parent chain.
- `BackdropMonitor` chooses and places its display by `CGDisplayBounds`, the coordinate space window frames are read in; `SCDisplay::frame` is not, so a window off the primary matched none.
- `BackdropMonitor` finds its own window by the number `identify` pinned to it, and the capture leaves out every window standing in front of this one.

## [0.7.0] - 2026-08-21

### Added
- Add the shared border grid: `GridLines`, `PaneFrame`, `PaneFrameLabel`, `PaneFrameChrome`, `share_borders`, `draw_clipped`, `frame_inner`, `rule_title_label`, and `overflow_affordance_label`. `GridLines` collects every pane's four edges into a per-cell side bitset and derives the box-drawing glyph from it, so a boundary two panes share is drawn once and the crossing where four meet resolves without any caller naming a junction character. A pane body now returns `PaneFrameChrome` rather than drawing its own `Block`, and a rule that crossed a pane border moves into `chrome.rules` with its title becoming a label.
- Add `KeymapEditContext` and the keymap-editor controller, so the framework now owns the whole keymap overlay rather than only its rendering and state machine: selection movement, Enter-to-edit, capture validation against every binding in force, conflict detection across scopes, and the `keymap.toml` write and reload. An embedding app supplies where the file lives, the TOML header, inline-error get/set, how to rebuild its keymap, and its globals type. Previously each app had to write this itself.
- Make `Keymap::scope_toml_name_for` public: the pane-id to TOML-scope-name mapping the keymap already holds, which apps were re-deriving by hand.

### Changed
- **Breaking:** theme *content* now belongs to the embedding app, not to this crate. The four compiled-in palettes (`default_dark`, `default_light`, `high_contrast_dark`, `high_contrast_light`), the `BUILTIN_*_NAME` id constants, and the `themes/*.toml` templates are gone; an app defines its own variants and passes them in. `ThemeRegistry::new_with_builtins` takes a `Vec<ThemeVariant>` and `ThemeRegistry::from_dir_with_builtins` takes one after `dir`. Two apps built on the framework can now be retuned independently. `fallback_theme(appearance)` replaces the old built-ins wherever the crate itself needs a palette: an empty registry, or a `ThemeState` installed before startup ran.
- **Breaking:** a `resolve_active` miss now falls back to the first registered variant of the resolved appearance — the app's own default — rather than to a framework palette. `fallback_theme` stands in only when the registry holds nothing for that appearance.
- **Breaking:** remove the focused-border colour. `PaneChromeTheme::active_border`, `PaneChrome::active_border`, and `active_border_color()` are gone, and `GridLines` draws every line in the inactive shade. A border is a cell two panes share, so lighting it for the focused one took the boundary away from its neighbour and left the focused box's corners fighting the junctions they really sit on -- a `T` or a crossing could be closed into a corner or left leaking a lit arm, but not both. Focus is now carried by the background tint alone. Themes may keep an `active_border` key; it is ignored.
- Every pane now paints its own background, unfocused ones included, rather than only the focused one. A cell with no background of its own is the terminal's *default* background, and a transparent terminal window composites that cell differently from a painted one, so leaving unfocused panes bare made focus read as a difference in opacity: under iTerm2 with "Only the default background color uses transparency" ticked, the focused pane went solid while its neighbours showed the desktop. Painting both puts them on the same footing, and the window's own transparency then applies to the grid evenly, with focus carried by how far each pane's tint is pushed. Untick that iTerm2 option to see it; leaving it ticked makes the whole grid opaque instead. `focused_pane_tint_enabled()` still switches the tint off entirely, which restores unpainted panes.
- **Breaking:** remove `PaneChrome::with_inactive_border`, which had no remaining consumer once cargo-tile stopped forcing its grid to the focused shade.
- **Breaking:** remove `PaneRule`, `render_rules`, and `render_horizontal_rule`. Every rule that crossed a pane border moved into `PaneFrameChrome::rules`, which the shared border grid draws, and the three lost their last consumer in that move.
- Move development into the `natepiano/cargo-liner` workspace, where `tui_pane` now lives at `crates/tui_pane` as a peer of the tools built on it rather than as a subdirectory of cargo-port. The published crate is unchanged.

## [0.6.0] - 2026-08-19

### Added
- Add `StatusLineNote` and `status_line_note_spans`: right-side status-line segments that carry no key binding, render before the global shortcut slots, and stay visible while the focused pane is in `Mode::TextInput`.
- Add `AltModifierLabel` and `KeyBind::platform_label`, so an Alt binding displays as `Option-K` on macOS and `Alt-K` elsewhere.
- Add `CoreCluster` (macOS), reporting whether a core belongs to the Apple Silicon performance or efficiency cluster.

### Changed
- **Breaking:** `StatusLine::new` takes a `notes: &[StatusLineNote]` argument before `globals`, and `StatusLine` gains the matching public field.
- **Breaking (macOS):** `CpuCoreUsage` gains a `cluster: Option<CoreCluster>` field, so struct-literal construction must supply it.

## [0.5.0] - 2026-07-30

### Added
- Add `TrackedItemActivity` to `TrackedItem`/`TrackedItemView` so a caller can report a tracked item as stalled and have its toast spinner render in the palette's error color, plus `Toasts::refresh_tracked_item_activity` to push activity changes onto items a toast already holds.

## [0.4.3] - 2026-07-27

### Changed
- Version bump to 0.4.3 to maintain workspace version synchronization.

## [0.4.2] - 2026-07-27

### Fixed
- Gate the `bounded_percent_u8` and `GpuUsage` re-exports in the CPU diagnostics module to the platforms whose readers use them, clearing the remaining unused-import warnings in a Windows build.

## [0.4.1] - 2026-07-27

### Fixed
- Gate the CPU/GPU platform imports that only the macOS and Linux readers use, so a Windows build compiles without unused-import warnings.

## [0.4.0] - 2026-07-27

### Changed
- Version bump to 0.4.0 to maintain workspace version synchronization.

## [0.3.0] - 2026-07-10

### Changed
- Change `Modifiers` from a public bool-field struct to a `ratatui::style::Modifier` bitflags alias; theme TOML still accepts `bold`, `italic`, `dim`, and `underline`.
- Make `GlobalShortcutsPane` selectable and add stable scope/action identifiers to `GlobalShortcutRow` for remapping integrations.

### Fixed
- Fit the default Global Shortcuts list while retaining navigation and scrolling on smaller terminals.

## [0.2.1] - 2026-06-23

### Changed
- Version bump to 0.2.1 to maintain workspace version synchronization.

## [0.2.0] - 2026-06-23

### Added
- Add `ToastStyle::Success` and fallback success-toast palette/rendering support.

## [0.1.5] - 2026-06-22

### Changed
- Change key bindings to use `From<KeyEvent>` for key-event normalization.
- Change framework render-state APIs to use named state enums for keymap rows, settings focus, toast focus, and pane focus.
- Change toast settings callers to use `toasts_enabled()` and `set_toasts_enabled()`.
- Split status bar rendering, toast management, theme state, settings-store errors, and layout grid code into focused modules.

## [0.1.4] - 2026-06-14

### Changed
- Rename `StatusLineGlobal.state` and `RenderedSlot.state` to `shortcut_state`, and `RenderFocus.state` to `pane_focus_state`.

### Fixed
- Normalize framework keymap parsing so `+` and `=` can resolve the same bound action key
