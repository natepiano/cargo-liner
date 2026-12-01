# cargo-liner-handler

> **Status: IMPLEMENTATION PLAN — phased, delegate-ready.** The handler unit's running plan for cargo-handler. Each new user request becomes a phase here. The [as-built docs](../cargo-handler/as-built/hierarchy.md) describe the current code. Approved items that wait for a place are in [the next-items file](remove-running-section-handler-footer-colors-next.md).


## Delegation Context

- **Project:** `cargo-handler`, the terminal agent watcher. It shows one tile per top-level agent and a summary tile.
- **Project started:** 2026-11-11T07:40:00-05:00
- **Stack:** Rust 2024, ratatui 0.30, cargo-nextest.
- **Worktree:** `/home/natepiano/rust/cargo-liner-handler`, branch `cargo-liner-handler`.
- **As-built docs:** `docs/cargo-handler/as-built/` — `hierarchy.md` (tile tree), `interaction.md` (keys and clicks), `accounts.md` (accounts table), `activity.md`, `colors.md`, `startup.md`, `tile-layout.md`.
- **Build:** `bash ~/.claude/scripts/direct/verify.sh check cargo-handler`
- **Test:** `bash ~/.claude/scripts/direct/verify.sh test cargo-handler`
- **Lint:** `bash ~/.claude/scripts/direct/verify.sh lint cargo-handler`
- **Invariants:**
  - Nothing on the UI thread runs a command or reads a file.
  - Tests run with nextest. Format only with `cargo +nightly fmt`. No test takes one second or more.
  - Invalid states are unrepresentable: use types (checked constructors, enums, type state), never procedural guards. No bare `Option` in new domain types.
  - No configuration value in code.
  - A folder that a process makes for its own use goes in a `tempfile::TempDir` (Rust) or `tempfile.TemporaryDirectory` (Python) with block under TMPDIR.
- **Live checks:** a live check uses only terminals and handler processes the worker starts, with each pid from its own launch chain. Captures open as split panes in the unit tab, never as new tabs, and each pane closes when its capture ends. A scratch `XDG_CONFIG_HOME` holds a symlink `herdr` → `~/.config/herdr`, or the handler loses the herdr socket and draws a broken screen.
- **Status source:** sdlc owns the accounts session list and the detached-run status rule. A row with no entry draws an empty status cell. cargo-handler never makes a status word of its own. Draw, expansion and display deadlines all take `app.accounts.table.session_states()`.

## Phases

<!-- PHASE NUMBERING — binds every command that edits this doc.
     N is a bare integer, numbered from 1, contiguous, in execution order.
     Never a letter suffix. Any spine edit resequences from the edit point to
     the end and updates every cross-reference.
     Full procedure: /plan:to_phased_plan → <PhaseNumbering/>. -->

### Phase 1 — Showrunner cells show account first, a role, a status word and an activity; age moves to a details view  · status: done

#### As-built

- A tile tree draws account, session (with its tree guides), role, activity, status, then branch and the optional columns. The top-level agents table draws pid, account, session, status, directory. Neither draws an age column.
- Role is `unit`, `showrunner`, `worker`, `producer`, or empty. Subagents and threads are `worker`; a shell or an unlabeled session has an empty role. A row is `producer` only when its hierarchy source says so.
- Activity names the job: `impl`, `test`, `fix`, `reviewer`, `astra designer`, `astra reviewer`, `timer <countdown>`, or the subagent's or thread's work. Any agent session row shows `compacting` while it compacts. A timer row's status is `busy`.
- Status is `busy`, `idle`, `paused` or `exited`, read each scan from the accounts report's per-session list (`ReportedSessionState`), which `session_state.py` `classify` produces. A row with no entry draws an empty status cell. `AgentHeading::new(entry, account_column, footer_colors)` draws the reported word in status ink. The detailed state words (writing, reading, thinking, waiting) show only on the details view `state:` line.
- Age stays computed and keeps the default order, oldest first, with no header marker; the unassigned and showrunner tiles keep session name ascending.
- `d` opens a Row details view (tui_pane overlay pattern) for the selected row in a tile tree or the top-level agents table. It lists each property as `name: value` in drawn order, then the undrawn values (pid, directory, branch, model, effort), then `age:` in the long form `32 days, 14 hours, 44 minutes`, with leading zero units dropped and `0 minutes` under one minute. `Esc` closes it.
- The census finds detached runs under `<session>/detached_runs/` with a live `detached_runs.py supervise <record>` process, from `DETACHED_RUNS_DIRECTORY` and `DETACHED_RUNS_SCRIPT` in `constants.rs`. The run's step shows on the details view `state:` line.

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — `TreeColumn`, `TreeColumns`, `ColumnDrop::ORDER` and `GroupFitStep::ORDER` (drop Directory, Branch, Activity, Account), `AgentHeading`
- `crates/cargo-handler/src/details.rs` — the Row details view; tests in `src/render/details_tests.rs`
- `crates/cargo-handler/src/summary/age.rs` — the long age form
- `crates/cargo-handler/src/census/activity.rs`, `census/worker_dispatch/sessions.rs`, `constants.rs` — detached run records and supervisors
- `crates/cargo-handler/src/expansion.rs`, `terminal.rs` — `AgentPlacement` built with session states
- `crates/cargo-handler/src/keymap.rs`, `globals.rs`, `app.rs` — the `d` binding, action and overlay state
- `docs/cargo-handler/as-built/hierarchy.md`, `interaction.md`, `activity.md` — columns, the `d` key, detached run names

**Binds later work:** the producers tile uses the same columns, column order and drop order as the other tiles (Phase 3: session, account, role, activity, status, branch), with role `producer` and status from the accounts session list, and the same `d` view. The `d` view lists model and effort when a tile drops them.

**Gotchas:**
- Draw, expansion and display deadlines all build `AgentPlacement` with `app.accounts.table.session_states()`; empty states make a status-sorted tile expand the wrong row.
- Some Codex producers (brain, morty) have no entry in the accounts session list, so their status cell is empty until sdlc exports them.
- A worker whose turn ended reads `idle` while its detached run lives until sdlc's `classify` makes such a session `busy`; cargo-handler adds no rule of its own.

**Ruled out:** a copy of `classify` in cargo-handler (the tile and the accounts table must not disagree); the old `mesh_runs/` names (`mesh_runs.py` is deleted); producers in the top-level agents table (not asked).

### Phase 2 — Word highlight strength is a setting, and the default is easier to see  · status: done

#### As-built

- The `[word_highlight] emphasis` setting in the cargo-handler config takes `subtle`, `clear` or `strong`. The default is `clear`. `subtle` is the earlier look. `clear` doubles the distance of the match ground from the focus ground. `strong` uses the `clear` ground and makes matched cells bold; `subtle` and `clear` add no modifier.
- `WordHighlightEmphasisVisitor` names the three values for any wrong TOML type.
- `config_watch.rs` runs a notify reader thread on the config directory. It sends `WordHighlightUpdate`, and the UI loop drains it and repaints the retained bodies. `ConfigReaderThread` joins on drop.
- `WordHighlightConfigStatus { Current, Rejected(String) }` in `app.rs`: an invalid value keeps the last emphasis. The settings pane shows `Rejected` and `ConfigError::Write`. A later valid file clears the error.
- `MatchGroundsCache` and `MatchPaletteState` key on the theme, the ground, the selected word and the emphasis. `WordMatchGrounds` keeps separate grounds for plain rows, focused selections and unfocused selections, under the `MatchInk::resolve` readability rules.
- tui_pane `LoadedConfig.error` is an `Option<ConfigError>` with `Parse` and `Write` cases, so a startup parse error clears when a valid file arrives. `load_from` is public.

**Files:**
- `crates/cargo-handler/src/config_watch.rs` — the config reader thread
- `crates/cargo-handler/src/config.rs` — the emphasis setting and its visitor
- `crates/cargo-handler/src/theme/word_match.rs` — the `clear` and `strong` grounds
- `crates/cargo-handler/src/app.rs` — `WordHighlightConfigStatus`
- `crates/tui_pane/src/app_config/loaded.rs` — `ConfigError`

**Binds later work:** `WordHighlightConfigStatus::Current` hides the handler notice and `Rejected` shows it; a `ConfigError::Write` shows on its own; cargo-tile shows both `ConfigError` cases. A new ink keeps readability and its color difference at every emphasis, tested in `render/word_contrast_tests.rs`. A change to the highlight keeps the retained-body repaint.

**Gotchas:**
- A symlinked `config.toml` whose target is outside the config directory gets no live update.
- A reader setup failure shows its cause and ends the reader. Recovery needs a restart.

### Phase 3 — Tile columns read session, account, role, activity, status, branch; a long session name is cut before those columns drop; the details view groups its lines into sections, aligns them and copies a value with y  · status: done

#### As-built

- The tile tree column order is session (with tree guides), account, role, activity, status, branch, then type, model, effort and directory. The top-level agents table did not change.
- A narrow tile drops effort, model, directory and type, then branch. Then it cuts long session names with `…` on grapheme boundaries, down to the session minimum (the deepest tree guides or the header). Only then does it drop account, role, activity and status, in that order. `ColumnDrop::ORDER` and `GroupFitStep::ORDER` hold this order.
- Each screen x lays out from the union of its tiles' column sets. A tile that lacks a column keeps a blank slot. `TreeColumnAlignment::Fitted { widths, spacing, slots }` carries the drawn widths; `TreeMetrics.widths` keeps the measured demand widths. `tree_header` calls `fill_tree_width` only for `TreeSizing::Local`; `align_screen_columns` fills shared tiles at the smallest tile width at that x.
- The `d` view groups its lines into `agent`, `hierarchy`, `location` and `now` sections, each with a heading line and one blank line between sections. `program` is now `family`, and `effort:` always shows (`—` with no value). Values start in one column after the longest label, with a one-space margin each side.
- `hierarchy_details` maps `RoleLabel::Stated` and `Inferred` through `RowRole::from_hierarchy` to `showrunner:`, `unit:` and `worker:` lines. Only `Unlabeled` and `ReviewFallback` rows show `name:`.
- Up and Down move a selected line and skip headings and blank lines. `y` copies the value only. The generic copy outcome and its notice moved from cargo-port into tui_pane, with no copy. `DetailsOverlay` registers its own copy target, and copy notices draw above an open overlay.

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — column order, drop order, session cut, union slots, `TreeColumnAlignment`
- `crates/cargo-handler/src/details.rs` — sections, `family`, value column, selection and `y`
- `crates/cargo-handler/src/render/mod.rs` — copy notices above the overlay
- `crates/tui_pane/src/copy.rs` — the shared copy outcome and notice
- `crates/cargo-port/src/` — the yank path now calls tui_pane
- `docs/cargo-handler/as-built/interaction.md`, `hierarchy.md`, `tile-layout.md` — the `d` layout, `y`, column and drop order

**Binds later work:** a layout change keeps the union slots and the Fitted widths, and keeps `converging_column_groups_share_every_drawn_header_and_age_right_edge` and `different_tile_columns_share_core_positions_and_click_the_drawn_headers` green. A new copy surface keeps `details_navigation_skips_headings_and_y_copies_only_the_value` and `assert_full_frame_copy_notice`. A producer row shows `name:` and `role: producer` in its `d` view. A shell row never sets the preferred session width.

**Gotchas:**
- Measured demand widths and fitted drawing widths differ. Exclude a row from measurement before fitting, not after.
- `Framework::copy_selection` resolves the Main focus, and `DetailsOverlay` does not change that focus. A new overlay with `y` must register its own copy target.

**Ruled out:** an alphabetical `d` order (the user replaced it with sections); a cargo-handler copy of cargo-port's yank code; one shared session width without union slots (it misaligned tiles with different column sets).

### Phase 4 — Long and short tiles share a column, so the long ones show more rows  · status: done

#### As-built

- The shared tui_pane grid places detail tiles by a rule that the app selects. `TileColumnOrder<Id>` has `SourceOrder` and `LongestWithShortest(Vec<(Id, usize)>)`. `TileCells::column_order()` returns `SourceOrder` by default, so cargo-tile keeps source order.
- cargo-handler returns `LongestWithShortest` from each tile's full tree rows (`full_tree_rows`): every row with every row open, plus the root row, taken before expansion removes closed rows. Collapse, scroll and pane height do not change it.
- `TileGrid` holds `ColumnRanks`. `ColumnRanks::arrange(slots, column_capacities, depth)` deals the ranks, longest first, over the columns in snake order (`SweepDirection`). A full column is skipped. The summary tile and empty cells keep their slots. Inside a column, tiles keep source order. A tie keeps the previous rank.
- `CompleteColumnRanks::for_slots` builds one unique rank list against the admitted slots: it drops duplicates and ids without a slot, and puts slot ids absent from the order last, in source order.
- `ColumnLayout::column_capacities(detail_slots, columns)` is the one capacity calculation.
- Grid geometry is pane size, column count and summary depth. With the same membership and geometry, a tile moves only when the ranking changes. A change to membership or geometry re-deals the unchanged ranks over the new slot shape. Grid motion animates each move.

**Files:**
- `crates/tui_pane/src/tiles/grid/column_order.rs` — `TileColumnOrder`, `ColumnRanks`, `CompleteColumnRanks`, `SweepDirection`
- `crates/tui_pane/src/tiles/grid/tile_grid.rs` — holds `ColumnRanks` and applies it at layout
- `crates/tui_pane/src/tiles/grid/layout.rs` — `ColumnLayout::column_capacities`
- `crates/cargo-handler/src/agent_cell.rs`, `crates/cargo-handler/src/render/mod.rs` — full tree rows and the rule selection
- `crates/tui_pane/src/tiles/grid/column_order_tests.rs`, `ranked_column_grid_tests.rs`, `crates/cargo-handler/src/render/ranked_column_tests.rs` — placement tests
- `docs/cargo-handler/as-built/tile-layout.md` — the column assignment

**Binds later work:** the full-screen tile keeps `ColumnRanks` across expand and collapse; it does not clear or rebuild them. A new detail tile, such as the producers tile, takes part in the ranking.

**Gotchas:** the summary depth is part of the grid geometry. A collapse that changes the summary depth changes the column capacities, so tiles can move with unchanged ranks.

### Phase 5 — The word "waiting" draws in bright yellow in every tile  · status: done

#### As-built

- The theme role `waiting` (`Role::Waiting`, `SessionRowInk::Waiting`, `WAITING_ROLE` in `constants.rs`) sits under `[variants.roles]` in each bundled theme file. Dark themes set (255, 255, 0). Light themes set (122, 122, 0). No color value is in code.
- `ReportedSessionState::color_role` (`census/accounts.rs`) maps `Reported(SessionState::Waiting)` to `Role::Waiting`. Tree status cells, summary cells and headings take the ink from it. The status word stays the accounts-board word. All other words keep their inks.
- `files::bundled_role_styles()` is one `LazyLock` over the bundled TOMLs. It keeps `mauve`, `astra_reviewer` and `waiting`. `bundled_roles()` in `theme/mod.rs` reads it. `RolePalette::spec` is not `const`, because `Role::Waiting` reads the `LazyLock`.
- A custom theme without `waiting` takes the value of the built-in theme it extends. A custom theme can set `waiting` under `[variants.roles]`.

**Files:**
- `crates/cargo-handler/themes/*.toml` — the `waiting` values
- `crates/cargo-handler/src/theme/mod.rs` — `Role::Waiting`, `bundled_roles`, the theme tests
- `crates/cargo-handler/src/theme/files.rs` — `bundled_role_styles`
- `crates/cargo-handler/src/theme/files_tests.rs` — the inherit and override test
- `crates/cargo-handler/src/census/accounts.rs` — `color_role` maps a waiting status
- `docs/cargo-handler/as-built/colors.md` — the waiting status ink

**Binds later work:** the details view takes the status ink through `ReportedSessionState::color_role` and `Role::style()`, as the tile does. `census --json` prints the status word `waiting`, with no ink.

**Gotchas:** a configured status ink is not the drawn ink on light themes. `footer_colors::readable_status_style` measures antialiased glyph contrast over the base, unfocused and focused grounds. It draws the light `waiting` as (75, 75, 0) and the light `busy` as (0, 89, 0). A test compares rendered buffers, never TOML values.

**Ruled out:** an activity-text or exact-text `waiting` ink rule. The role enums have no waiting variant, so the status cell is the one path.

### Phase 6 — The details view shows activity and status, drops family, and uses the tile colors  · status: done

#### As-built

- The `d` view has four sections. `agent` shows account, model, effort and type; it has no family line. `now` shows `activity:`, `status:` and `age:`, in that order; it has no state line.
- `activity:` joins the job text (`TreeLine::activity_text`) and the live word (`AgentActivity::text`) with `HEADING_SEPARATOR`, for example `impl · clippy`. Equal parts show once (`compacting`). The live word is left out when it is `idle` or `—`. No job and no live word gives `—`. The tile activity cell does not join the live word.
- `row_details_with_inks` (`agent_cell.rs`) draws each value with a tile cell through `tree_value_line` and the tile column, so a `d` value has its tile ink, the `waiting` ink included. A selected line goes through `footer_colors::SelectedGroundInk::resolve`. Values with no tile cell (pid, desktop, age, hierarchy names) keep the default ink.
- `DetailsOverlay::click` (`details.rs`) selects a value line through `tui_pane::table_row_at` on the rendered viewport and the painted value rows. A click on a heading, a blank line, a border or outside the overlay changes nothing. `y` copies the value text only.
- `FavoritesOverlay::click` and `scroll` (`tui_pane` `favorites_overlay/mod.rs`) select and scroll rows as the arrow keys do. `App::click` and `App::scroll` route to the details view, then the favorites overlay, then the tiles. Tiles, summary agents and accounts, settings and keymap already used the shared mouse path.

**Files:**
- `crates/cargo-handler/src/details.rs` — the properties, the `now` order, the click and the painted rows
- `crates/cargo-handler/src/agent_cell.rs` — `TreeLine::details`, `row_details_with_inks`
- `crates/cargo-handler/src/app.rs`, `crates/cargo-handler/src/interaction.rs` — click and wheel routing; an open details view is modal
- `crates/tui_pane/src/favorites_overlay/mod.rs` — favorites click and scroll
- `crates/cargo-handler/src/render/details_tests.rs`, `crates/cargo-handler/src/render/favorites_tests.rs` — the `d` view, ink and click tests
- `docs/cargo-handler/as-built/hierarchy.md`, `docs/cargo-handler/as-built/interaction.md` — the `d` lines, inks and mouse parity

**Binds later work:** the full-screen tile keeps the overlay order for clicks and the wheel: the details view, then the favorites overlay, then the tiles. `census --json` prints the tile activity text, not the joined `d` view text.

**Gotchas:** `table_row_at` treats the details table's top border as its header row. The details tests read non-ASCII cells (`·`), so a buffer helper compares symbols, never bytes.

### Phase 7 — The census keeps each worker's current run, pane state, run states and activity start, and names what it cannot read  · status: done

#### As-built

- `StaffFields` (`census/hierarchy.rs`) reads the staff row's run pointer as `StaffRunPointer::{Current(RunId), NoRun}`. A unit lists only the workers of its current run. The run's pass map (`progress_history_state.json`, `PROGRESS_HISTORY_STATE_FILE`) names them: a pass object with `instance_id` is one record, else its values are the records. The newest active pass gives a worker's start.
- `DetachedRunFact` (`census/activity.rs`) keeps each current-run record with `DetachedRunState::{Running, FinishedQueued, Missing}`. The tile activity text comes only from validated running records. One malformed record does not hide its siblings; the runs fact is unknown with the first failure.
- `PaneState::{Open, Stopped, Closed}` (`census/herdr.rs`) keeps the pane lifecycle apart from the tile status; an unread pane is `Observed::Unknown`.
- `Observed<T>::{Known(T), Unknown(UnknownReason)}` and `SourceRead<T>::{Loaded, Absent, Unreadable}` (`census/mod.rs`) keep failure apart from empty. `CensusFacts` on `HierarchySnapshot.facts` holds `staff` and `accounts` as `Observed<SourceHealth>` and `workers` as a map of `WorkerFacts` (`current_run`, `pane`, `runs`, `activity_started`, epoch seconds).
- The probe report carries the facts with serde defaults. An older remote gives its rows, with each fact unknown as "remote probe has no ...". A local snapshot built before its read says "this snapshot has no ...".
- `terminal.rs` passes the accounts monitor's table to `Census::record_local_accounts`; until then the accounts fact reads "the accounts monitor has not answered".

**Files:**
- `crates/cargo-handler/src/census/hierarchy.rs` — `StaffRunPointer`, the typed staff read
- `crates/cargo-handler/src/census/activity.rs` — run states, the activity start, run record ownership
- `crates/cargo-handler/src/census/herdr.rs` — pane states
- `crates/cargo-handler/src/census/scan.rs` — `CurrentRunObservations`, the pass map, the current-run rule
- `crates/cargo-handler/src/census/mod.rs`, `crates/cargo-handler/src/census/probe.rs` — `Observed`, `CensusFacts`, the probe fields, `record_local_accounts`
- `crates/cargo-handler/src/census/accounts.rs` — the typed accounts read
- `crates/cargo-handler/src/terminal.rs` — records the accounts outcome
- `docs/cargo-handler/as-built/hierarchy.md` — the current-run rule, the pass map and the facts

**Binds later work:** `census --json` reads `CensusFacts` and `WorkerFacts` inside `census`, calls `record_local_accounts` with its own accounts read, and prints each unknown reason. The accounts `login ends` value goes into `AccountsReading`.

**Gotchas:** a missing or unreadable pass map gives a director no workers and an unknown start with the reason; it never restores workers from older runs. Remote snapshots expect `CensusFacts::older_probe()` reasons, local ones the `Default` reasons.

### Phase 8 — `cargo-handler census --json` prints the census the TUI shows, so other tools read the same worker facts  · status: done

#### As-built

- `cargo-handler census --json` (`cli.rs`, `CENSUS_COMMAND`) scans once, prints one JSON document on stdout and exits 0. A bad configuration or a failed local process scan exits non-zero with the error on stderr.
- `census/report.rs` holds the serde contract: `CensusReport { schema, machines, directors, workers }` with `MachineReport`, `DirectorReport`, `WorkerReport`, `PassReport`, `PaneReport`, `RunReport` and `UnknownReport`. `schema` is 1. Times are epoch seconds; a field with no value is null, never a missing key. A field rename or removal increments `schema`.
- The report lists only the unit directors and current-run workers that a tile shows, keyed by staff id. A staff row with no tile line is not listed. Name, machine, status and activity come from `agent_cell::session_cells`, so they equal the tile text. `status` is null with no accounts entry.
- `print_to` runs the remote probes and `AccountsTable::read_once` in threads beside `probe::scan_local`, then applies them through `Census::record_local_accounts` and `RemoteHierarchyAnswers::answer`. The probe and the TUI use the same three functions.
- An unreachable remote gives its `machines` entry `reachable: false` and its error, with no rows. An unreadable staff file or a failed accounts read gives the local entry its error and keeps the remaining rows. Both exit 0.
- `WorkerFacts` adds `listing` (`StaffListing::{Director { id }, Worker { id, parent }, Other}`) and `pass` (`PassFact::{Open(PassAssignment), Closed}`, `PassRole::{Impl, Test, Fix, Review}`).
- A Phase 7 `Unknown` fact prints as `unknown: { reason }` on its director, worker or run, never as an empty list.

**Files:**
- `crates/cargo-handler/src/census/report.rs`, `crates/cargo-handler/src/census/report_tests.rs` — the command, the JSON types and their tests
- `crates/cargo-handler/src/cli.rs`, `crates/cargo-handler/src/constants.rs` — the subcommand
- `crates/cargo-handler/src/census/mod.rs`, `crates/cargo-handler/src/census/scan.rs`, `crates/cargo-handler/src/census/hierarchy.rs`, `crates/cargo-handler/src/census/worker_dispatch/` — the staff listing and pass facts
- `crates/cargo-handler/src/census/accounts.rs`, `crates/cargo-handler/src/census/probe.rs`, `crates/cargo-handler/src/census/schedule.rs` — the shared accounts read, local scan and remote answer
- `crates/cargo-handler/src/census/session_identity.rs` — `SessionIdentity::ids`, the session ids the tile cells use
- `crates/cargo-handler/src/agent_cell.rs` — `session_cells`
- `crates/cargo-handler/README.md` — the `census --json` section and example, checked by a test
- `docs/cargo-handler/as-built/hierarchy.md` — the command and its source

**Binds later work:** `AccountsTable::read_once` and the accounts monitor share one `AccountsReading` parse. `census --json` takes status and activity only from `agent_cell::session_cells`, so a session that does not reach `session_cells` is absent from the JSON, and `session_cells` copies the full line name. A new top-level JSON list or a field rename increments `schema`.

**Gotchas:** live run time is 2.95 to 8.66 s; the first run of a series is the slowest. Listing every staff row of a current run gives far more rows than the tiles (72 directors and 202 workers against 37 and 0); the tile-shown filter is what makes the JSON and the tiles agree.

**Ruled out:** a second reader or a copy of a tile rule in the command; wait holders and wait reasons in the JSON (they stay in the run records).

### Phase 9 — The accounts table shows the date each Claude login ends  · status: done

#### As-built

- `AccountWire::login_ends_at: Option<String>` has `#[serde(default)]`, so an older report without the key parses. `AccountUsage::login_ends_at: Reading<DateTime<Utc>>` uses the `resets_at` timestamp parse; a malformed value fails the reading.
- `AccountsColumn::LoginEnds` sits after `Resets`, header `login ends`, right aligned. It sorts through `compare_readings`, as `resets` does.
- The cell text is `reset_label` through `date_cell`, which also serves `resets`. An unavailable reading gives an empty cell. `row_cells` sets the cell to the `numeric` style, the default table ink.
- Narrow panes drop `enabled`, then `login ends`, then `credits` (`AccountsColumnDrop::ORDER`). The stacked layout shows a `login ends` fact.
- `terminal.rs` `next_body_change`: the midnight redraw also fires for a known login end date.
- `census --json` does not print the date.

**Files:**
- `crates/cargo-handler/src/census/accounts.rs` — the wire and usage field
- `crates/cargo-handler/src/sort.rs` — `AccountsColumn::LoginEnds` and its header
- `crates/cargo-handler/src/summary/accounts.rs` — value, sort, ink, drop order, stacked fact
- `crates/cargo-handler/src/terminal.rs` — the date redraw
- `crates/cargo-handler/src/census/accounts_wire_tests.rs`, `crates/cargo-handler/src/summary/accounts_tests.rs`, `crates/cargo-handler/src/summary/accounts_header_sort_tests.rs` — the tests
- `docs/cargo-handler/as-built/accounts.md` — the column

**Binds later work:** the header lists in `summary/mod.rs` and `summary/accounts_tests.rs` name every column; a column change edits both. `AccountsColumn::index` values follow the column order.

**Gotchas:** `row_cells` sets each column's style; a new column takes the row freshness ink unless it is set. The accounts report writes `login_ends_at` with fractional seconds and `+00:00`, which the RFC 3339 parse accepts.

**Ruled out:** a rank color for the column; a `census --json` field for the date.

### Phase 10 — Status reads busy, idle, paused or exited; starting and waiting are activities, the same in the accounts board and cargo-handler  · status: done

#### As-built

- One owner for each field. `status` comes from `session_state.py` through `accounts.py status --json`; cargo-handler makes no status word. `activity` comes from the census in Rust, and the accounts board reads it from `cargo-handler census --json`.
- `SessionState` (`census/accounts.rs`) has `Busy`, `Idle`, `Paused` and `Exited`. An old `starting` or `waiting` report value decodes as `Busy`. The status cell shows only these four words.
- A busy row's activity cell joins the job and the live word (`impl · thinking`), as the details view does. Other rows show the job only. `TreeLine::activity_parts` (`agent_cell.rs`) gives the parts.
- `ActivityFit` (`Whole` | `Cut`) cuts the job by the overflow before the role column drops. The cut never goes below the live-word floor, so the live word stays whole. Aligned tiles merge the narrower cut.
- The `waiting` ink (`Role::Waiting`) is on the activity word `waiting` only. It replaces the status-cell `waiting` text in the as-built of "The word "waiting" draws in bright yellow in every tile" and "A worker that waits on a detached run reads "waiting" in its status cell".
- `census --json` is schema 2. It adds a top-level `sessions` list: one `{session, machine, status, activity}` entry for each session that a tile shows, built from `agent_cell::session_cells`. `activity` is null on a row that is not busy. The `directors` and `workers` lists keep their fields.
- The accounts table has no `starting` or `waiting` column. `RoleCountsWire` has no `starting` or `waiting` field.

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — activity parts, `ActivityFit`, `session_cells`
- `crates/cargo-handler/src/census/accounts.rs` — the four status values
- `crates/cargo-handler/src/census/report.rs` — the `sessions` list, schema 2
- `crates/cargo-handler/src/summary/accounts.rs`, `crates/cargo-handler/src/sort.rs` — the removed columns
- `crates/cargo-handler/README.md` — the `census` section and its example document
- `crates/cargo-handler/src/census/accounts_wire_tests.rs`, `crates/cargo-handler/src/summary/accounts_tests.rs`, `crates/cargo-handler/src/census/report_tests.rs`, `crates/cargo-handler/src/agent_cell/tests/column_visibility_tests.rs` — the tests
- `docs/cargo-handler/as-built/accounts.md`, `docs/cargo-handler/as-built/hierarchy.md`, `docs/cargo-handler/as-built/colors.md` — status, activity and ink

**Binds later work:** `report.rs` `print_to` runs `AccountsTable::read_once(config.census.accounts_command)` on its own thread beside `probe::scan_local`, then `CensusReport::build` fills `sessions` through `agent_cell::session_cells`. A session that a tile shows reaches `sessions` only through `session_cells`. A narrow tile keeps `ActivityFit` and the live-word floor.

**Gotchas:**
- `census --json` waits on the accounts command, so its wall time is at least that command's time.
- The live word `waiting` comes from `VerificationProgress::Waiting` (a queued verify run) in `census/activity.rs`. The `job · word` form needs a worker, subagent or reviewer line kind.

### Phase 11 — One `cargo-handler census --json` on natedev takes about one second or less  · status: done

#### As-built

No crate code changed. On natedev, the crate's own stages of one `cargo-handler census --json` (the local scan and `CensusReport::build`) take 0.19 s median in a release build. The accounts command runs beside the local scan, so the full wall time is the larger of the two. With the devtools accounts command fix on `~/.claude` main, the full median is 1.05 s (five runs: 1.23 1.05 0.96 0.89 1.20 s at load average 68-78), and `accounts.py status --json --stored` takes 0.90 s median.

**Files:** none.

**Gotchas:** time the crate stages on a `--release` build; a debug build makes them about seven times slower. A `cat` of a saved accounts answer as `accounts_command` times the crate stages apart from the accounts command.

**Ruled out:** crate changes to the detached-run record reads; the scan of about 9500 records is inside the 0.19 s crate median.

### Phase 12 — Every busy row shows what the session does  · status: done

#### As-built

A busy row draws an activity word from `census/activity.rs` `Activity`. Two causes left the cell empty, and each has its own fix:

1. The Claude session record stays `busy` while the Stop hooks run after the last answer. `census/scan.rs` `attach_activity_with_runs` takes the open turn from the record status: a record `idle` keeps the row idle, and in an open turn the transcript names the work, with `thinking` after an `end_turn` answer.
2. The accounts report reads the session record at a different time than the census scan, so at turn start it can say `busy` while the scan row says `idle`. `agent_cell.rs` `TreeLine::conversation_activity`, called from `live_activity`, gives a `SessionState::Busy` session, worker or unassigned line with a scanned `Idle` or `Unreported` activity `Activity::Thinking`. Shell and subagent work lines keep their scanned activity, and `activity_parts` takes no line-kind branch.

The status still comes from the accounts report. Census samples on natedev, 15 s apart: 7 empty busy cells in 30 samples before, 2 of 293 in 60 after cause 1, 0 of 344 in 60 after cause 2.

**Files:** `crates/cargo-handler/src/census/scan.rs`, `census/scan/activity_scan_tests.rs`, `agent_cell.rs`, `census/report_tests.rs`, `docs/cargo-handler/as-built/activity.md`.

**Binds later work:** a busy conversation line can show `thinking` for one census interval while its turn already runs a tool.

**Ruled out:** one read of the session record for both status and activity; Phase 10 keeps the status from the accounts report.

### Phase 13 — Enter shows the focused tile on the full screen, shared with cargo-tile through tui_pane  · status: done

#### As-built

`tui_pane::FullScreenView<Id, P>` (`crates/tui_pane/src/tiles/full_screen.rs`) owns the shown tile identity, the motion clock and the travel between the grid allocation and the pane. Its states are `Grid`, `Opening`, `Expanding`, `Expanded` and `Collapsing`. `P` is the app policy state: cargo-tile `CellScroll`, cargo-handler `()`. Each frame the app calls `resolve_opening`, `travel` (`FullScreenStep::Inactive | ContentLeft | Travel`), `TileGrid::draw_cell_view` and `settle` (`FullScreenSettle::Shown | Closed`). Each app's `terminal.rs` calls `advance` in the poll.

`TileGrid::draw_cell_view` takes `&mut self` and records the drawn tile as `FullScreenPiece`. `cell_hit` and `pointer_regions` read that piece first, and each body paint resets it.

In cargo-handler, Enter (`global.expand`) opens the focused tile on the full pane, and `toggle_row` has no default key. Esc closes the details view, then the full-screen tile, then the word highlight. Row keys, `d`, header clicks and word clicks work in the full-screen tile. The focus keys do nothing while it shows. A shown tile that leaves the census closes the view at once. cargo-tile keeps its Enter, Esc, scroll and motion behavior.

**Files:**
- `crates/tui_pane/src/tiles/full_screen.rs` — the shared full-screen state, with `full_screen_tests.rs`
- `crates/tui_pane/src/tiles/grid/tile_grid.rs`, `grid/visual.rs` — `draw_cell_view` and `FullScreenPiece`
- `crates/cargo-tile/src/grid_view.rs` — `GridView` alias, `CellScroll`, `key` and `scroll`
- `crates/cargo-tile/src/render.rs` — the cargo-tile content side of the full-screen draw
- `crates/cargo-handler/src/render/mod.rs` — `draw_full_screen`, `redraw_grid`, `FullScreenPane`; tests in `render/full_screen_tests.rs`
- `crates/cargo-handler/src/app.rs`, `globals.rs`, `keymap.rs`, `terminal.rs` — `App::full_screen`, Esc, `Expand`, `move_focus`, the motion clock
- `docs/cargo-handler/as-built/interaction.md` — the full-screen tile section

**Binds later work:** `App::full_screen` keys the shown tile by `TileKey`; a new tile key opens on the full screen with no change there.

**Gotchas:**
- While the tile is expanded, `TileGrid::prepare_covered` keeps the grid geometry without a paint; `redraw_grid` resets the pane before the grid draws again.
- Word-click tests need `Renderer::new`: the fixed-time renderer does not keep `painted_frame`.

### Phase 14 — The cargo-handler status bar shows `enter expand` and `esc collapse`, as cargo-tile does  · status: done

#### As-built

`tui_pane::FullScreenView::status_hint(expand)` gives the status slot for the full-screen view: the app's expand action (`enter expand`) in the grid, and the fixed `esc collapse` (`FULL_SCREEN_COLLAPSE_KEY`, `FULL_SCREEN_COLLAPSE_LABEL` in `tiles/constants.rs`) while a tile shows. Both are `after_uptime`. cargo-tile and cargo-handler call it in `draw_status_line`; cargo-tile has no collapse constants of its own.

`fitted_right_spans` counts the navigation hints before it shows an `after_uptime` slot, so at a narrow width or under the details view the expand hint gives way first and the navigation hints keep their place.

**Files:**
- `crates/tui_pane/src/tiles/full_screen.rs` — `status_hint`
- `crates/tui_pane/src/tiles/constants.rs` — the collapse key and label
- `crates/tui_pane/src/bar/status_line.rs` — the fit rule for an `after_uptime` slot, with `an_after_uptime_hint_gives_way_before_the_navigation`
- `crates/cargo-tile/src/render.rs`, `crates/cargo-handler/src/render/mod.rs` — the status line calls `status_hint`
- `crates/cargo-handler/src/render/full_screen_tests.rs` — the grid, full-screen and narrow-width status tests
- `docs/cargo-handler/as-built/interaction.md` — the status-bar hints

**Binds later work:** the golden frames in cargo-handler `render/mod.rs` take a `StatusEnds`: `GRID_STATUS` over the grid, `OVERLAY_STATUS` under the details view.

**Ruled out:** public collapse constants — no consumer outside `FullScreenView`.

### Phase 15 — Producers get their own tile, titled "producers"; they leave the unassigned tile  · status: done

#### As-built

A session whose staff role is `producer` (`RoleLabel::Stated(Producer)`) draws as a root row of one `producers` tile (`PRODUCERS_CELL_TITLE`), with its subagents and threads under it. The tile holds the producers of every machine, draws before the first unassigned tile, and leaves the grid with its last producer. A producer with no status entry still draws. A producer row shows `name · machine` only when the pool spans more than one machine; row identities keep the machine.

`TileKey::Producers` keys the tile, so its sort, expansion, selection, full-screen view and `d` view (`name:` and `role: producer`) work as in other tiles and stay when the producers change. `TilePool { Producers, Unassigned { machine } }` names the flat pools; `PooledEntry` (field `pool`) draws both through `draw_pooled`, `pooled_line` and `pooled_header_spans`; `AgentTile::Pooled` holds it. `root_tile` maps a root to `RootTile::Own` or `RootTile::Pooled(TilePool)`. The summary membership (`RootPresentation`) and the `census --json` sessions do not change.

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — `TilePool`, `RootTile`, `root_tile`, `PooledEntry`, `group_tiles`, `pooled_tile`
- `crates/cargo-handler/src/tiles.rs` — `TileKey::Producers`
- `crates/cargo-handler/src/constants.rs` — `PRODUCERS_CELL_TITLE`
- `crates/cargo-handler/src/render/mod.rs` — the pooled tile title
- `crates/cargo-handler/src/agent_cell/tests/producers_tests.rs`, `crates/cargo-handler/src/render/producers_tile_tests.rs`, `crates/cargo-handler/src/render/full_screen_tests.rs` — the producers tile tests
- `docs/cargo-handler/as-built/hierarchy.md`, `docs/cargo-handler/as-built/tile-layout.md` — the producers tile

**Binds later work:** the producers tile and the unassigned tiles draw through `draw_pooled` (`PooledEntry`), and producer rows carry their shell work.

**Gotchas:** the fixed-clock test paint (`ranked_column_tests::paint`) leaves out the details overlay; a `d` test paints through `App::draw` (`word_click_tests::Renderer`).

### Phase 16 — Claude rows show their effort, and a long shell command does not widen the session column  · status: done

#### As-built

`ConversationModel::take_claude` takes the model from `message.model` and the effort from the top level of an assistant record, then from the nested effort fields. System-record metadata and the effort aliases still apply, and a later record with no effort keeps the recorded one.

The column fitter keeps the drop order as the priority order. `GroupFitStep::Restore` runs after the five optional drops (`ColumnDrop::is_optional`: effort, model, directory, type, branch) and before `CutSession`. `TreeMetrics::restore_columns` adds back each dropped optional column in reverse drop order while it fits, then the fill gives the rest to the session column. Added-back columns keep their display positions, and the column set depends only on the tile width and the row data. Each tile adds back only columns its own rows fill (`TreeMetrics::measured_columns`); the shared fit at one x adds back only columns that one of its tiles keeps.

A shell command row draws `shell_command::short_command`, which cuts each path argument to its file name and keeps quotes, redirections and other arguments. `TreeLine::display_name` holds the drawn text; `TreeLine::name` keeps the full command for the `d` view `name:` line, `y`, and selection identity. A shell row adds only its tree lead to the session demand, so the agent rows set the session width and a longer shell row ends in `…` at the column edge. `AgentEntry::root_identity` and `TreeLineContent::row_identity` are the one way to read a row's `RowIdentity`.

**Files:**
- `crates/cargo-handler/src/census/model.rs` — the Claude effort and model reader
- `crates/cargo-handler/src/agent_cell.rs` — the restore step, `measured_columns`, the shell row width and display text
- `crates/cargo-handler/src/shell_command.rs` — the short command form
- `crates/cargo-handler/src/agent_cell/tests/shell_command_tests.rs`, `crates/cargo-handler/src/agent_cell/tests/column_visibility_tests.rs`, `crates/cargo-handler/src/render/details_tests.rs`, `crates/cargo-handler/src/census/transcript.rs` — the tests
- `docs/cargo-handler/as-built/hierarchy.md`, `docs/cargo-handler/as-built/tile-layout.md`, `docs/cargo-handler/as-built/startup.md` — the effort source, the restore step and the shell row text

**Binds later work:** `render/details_tests.rs` holds `long_shell_application` and its two tests (the drawn short command, and `d` and `y` on the full command).

**Gotchas:**
- The restore uses the uncut session width: a long session name keeps its room, and the session cut comes after.
- A tile draws only its own fitted columns. If the shared fit adds a column that none of its tiles keeps, the tiles draw empty slots and the session falls short.

**Ruled out:** moving effort later in the drop order, and deferring the column rule.

### Phase 17 — Reset times in the accounts footer take three clearly different colors  · status: done

#### As-built

Three theme roles set the reset times in the accounts footer: `reset_soonest`, `reset_middle` and `reset_latest`. Every built-in theme file sets all three, a custom theme can override each one, and a theme without them takes the Default Dark colors. `reset_nearest` and `reset_farthest` are gone. The steps are different hue families: soonest green (the quota comes back soon), middle blue, latest violet; no step is red.

`ResetStep` (`Soonest`, `Middle`, `Latest`) holds the rank rule through `From<ResetRank>`: the first quarter of distinct ranks is `Soonest`, the last quarter is `Latest`, and the rest are `Middle`; a single reset is `Soonest`. `ResetRank` stays the checked rank type, with strict quarter edges. `ResetRank::color` reads the step's role from the active theme.

- Dark themes: soonest (0,203,123), middle (10,191,255), latest (204,158,255). Light themes: soonest (0,88,13), middle (2,78,124), latest (130,0,206).
- Every pair of drawn steps is at least 20 CIEDE2000 apart after `readable_status_style`, in every built-in theme, with the pane tint on and off. On light themes each reset ink keeps 17 CIEDE2000 from the low-quota warning ink.
- The footer color tests measure with `tui_pane::contrast_ratio`; `footer_colors/tests.rs` keeps `contrast_ratio` as a thin wrapper that names the two colors when the measure fails.

**Files:**
- `crates/cargo-handler/src/theme/mod.rs` — `ResetStep`, `ResetRank`
- `crates/cargo-handler/src/theme/files.rs` — the loader reads the three roles
- `crates/cargo-handler/src/constants.rs` — `RESET_SOONEST_ROLE`, `RESET_MIDDLE_ROLE`, `RESET_LATEST_ROLE`
- `crates/cargo-handler/themes/*.toml` — the three role colors in each built-in theme
- `crates/cargo-handler/src/theme/files_tests.rs` — role load, override, distance and contrast floors
- `crates/cargo-handler/src/summary/accounts_gradient_tests.rs` — rank order and the drawn footer colors
- `crates/cargo-handler/src/render/word_contrast_tests.rs` — reset step word matches at every emphasis
- `crates/cargo-handler/src/footer_colors/tests.rs` — the shared contrast measure
- `docs/cargo-handler/as-built/accounts.md`, `docs/cargo-handler/as-built/colors.md` — the reset roles

**Binds later work:** `render/word_contrast_tests.rs` holds the reset step cases (`check_reset_step_match`, `RESET_STEP_RANKS`, `EMPHASES`); the slow tests phase keeps them.

**Gotchas:**
- On a selected row the 4.5 lift takes every matched ink near white, so the 20 CIEDE2000 step distance holds on plain matches only.
- The session and reset color floors (14.7, 15.3) are in `render/role_title_tests.rs`.
- No readable light green keeps 20 CIEDE2000 from the olive low-quota warning and 15 from the Astra reviewer green; the light floor is 17.

**Ruled out:** a sRGB midpoint between two end roles; a gold step (it fails the chroma and warning floors on light themes); the 5.0 step floor of the earlier gradient, which the user could not see.

### Phase 18 — A worker that waits on a detached run reads "waiting" in its status cell  · status: done (accounts merge ce37d0e40)

**Numbering:** this phase was Phase 17 until 2026-11-14, when the new Phase 14 moved Phases 14-18 to 15-19.

**As-built:** the accounts unit built C324 on branch `accounts-board-states` (fix 7c85370c3), merged into main as ce37d0e40 and into this branch at the Phase 4 start. `SessionState::Waiting` reads the accounts report word `waiting`, and the status cell draws it. The `waiting` bright yellow ink for the status word is in Phase 5.

### Phase 19 — Every busy shell row shows what it does  · status: done

#### As-built

A shell command row is always `busy`. With no scanned word, its activity cell reads `running`; a scanned word, such as a verification step or `waiting`, shows alone. Subagent rows follow the showrunner ruling of 2026-11-15: a subagent whose scan says `idle` has ended its turn and reads `idle`; a subagent with no role word and an unreported scan stays `busy` and reads `running`; a subagent with a role keeps its role text. So no busy row draws an empty activity cell.

- `TreeLine::activity_text` gives the shell command job and the role-less unreported subagent job the one `RUNNING_JOB` text. `RUNNING_JOB` is the `Activity::Running` text, in the agent cells section of `constants.rs`.
- `TreeLine::session_status` gives an idle-scan subagent `SessionState::Idle`. The status cell, status sort, status ink and summary width all read it.
- Work lines still take no `thinking`; `conversation_activity` serves conversation lines only.
- Status sorting uses the displayed text, so shell rows sort under `running`.

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — `TreeLine::activity_text`, `TreeLine::session_status`
- `crates/cargo-handler/src/constants.rs` — `RUNNING_JOB`
- `crates/cargo-handler/src/agent_cell/tests/activity_tests.rs` — shell rows, the busy-row tile, `activity_at`, `shell_command_owner`
- `crates/cargo-handler/src/agent_cell/tests/subagent_row_tests.rs` — `subagent_rows_show_their_scanned_activity_and_status`
- `crates/cargo-handler/src/agent_cell/tests/{sort,tree,unassigned}_tests.rs` — expectations for the new cells
- `docs/cargo-handler/as-built/activity.md` — the shell and subagent row activity

**Binds later work:** Phase 20 cuts only a live `running` after a job; `RUNNING_JOB` is a job, so it stays.

**Gotchas:**
- The test `child()` helper defaults to `AgentActivity::Idle`, so a fixture subagent reads `idle` unless the test sets `Unreported` or an active word.
- The tile root is the cell header, not a tree row; a busy-row scan of the tree rows does not include it.

### Phase 20 — The activity cell drops "· running", and long names take "…" before model and effort drop  · status: done

#### As-built

A worker row whose job runs shows its job alone, such as `reviewer`, not `reviewer · running`; other live words stay (`reviewer · waiting`). A row with no job and the live word `running` draws `running`, so a busy row never draws an empty cell. On a narrow tile, long session and branch names end in `…` before the effort and model columns drop. At 125 and 127 columns the hana, cargo-liner and natedev tiles show model and effort on every Claude row.

- `TreeLine::job_and_live_word` drops the live `running` word after a job. `RUNNING_JOB` is a job, so a busy shell row still reads `running`.
- `GroupFitStep::ORDER` has 13 steps: `CutNames`, five optional drops (effort, model, directory, type, branch), `Restore`, `CutSession`, four required drops (account, role, activity, status), `FinalMerge`. `CutNames` cuts the session and branch columns to their floors (`NameCut`, `NameLimit`, `cut_names`, `uncut_names`, `name_limits`). `restore_columns` adds back each dropped optional column, most important first, while it fits, then gives free width back to the cut names.
- A name cut never makes room for the directory: `ColumnDrop::fits_beside_cut_names` and `TreeMetrics::fits` let the directory fit only beside the uncut names, while branch, type, model and effort fit beside the cut names. So on a long-named tree the directory drops before effort and model; on a tree whose names fit, the order is unchanged.
- `TilesConfig` keys `session_cut_floor` (default 24) and `branch_cut_floor` (default 16), defaults `DEFAULT_SESSION_CUT_FLOOR` and `DEFAULT_BRANCH_CUT_FLOOR` in `constants.rs`. The fields are private and read through `TilesConfig::name_cut_floors() -> NameCutFloors`. `Cells::with_name_cut_floors` passes them to every agent cell and tile in `render/mod.rs` and `render/painted_surface.rs`.
- The activity column width follows the widest drawn activity cell (`visible_widths`).

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — `TreeLine::job_and_live_word`, `GroupFitStep::CutNames`, `NameCut`, `TreeMetrics::fits`, `ColumnDrop::fits_beside_cut_names`, `restore_columns`
- `crates/cargo-handler/src/config.rs` — `TilesConfig` floor keys, `NameCutFloors`
- `crates/cargo-handler/src/constants.rs` — the two default floors
- `crates/cargo-handler/src/render/mod.rs`, `crates/cargo-handler/src/render/painted_surface.rs` — pass the floors to the tiles
- `crates/cargo-handler/src/agent_cell/tests/activity_tests.rs` — the activity text without `· running`
- `crates/cargo-handler/src/agent_cell/tests/column_visibility_tests.rs` — `with_c352_cells`, `a_name_cut_makes_room_for_model_and_effort_but_not_the_directory`, `long_names_take_an_ellipsis_before_model_and_effort_drop`, the drop order with the directory first on a long-named tree
- `crates/cargo-handler/README.md`, `crates/cargo-handler/CHANGELOG.md` — the two config keys and the fixes
- `docs/cargo-handler/as-built/tile-layout.md`, `docs/cargo-handler/as-built/activity.md` — the fit order and the activity text

**Gotchas:**
- A shell row adds only its tree lead to the session demand, so shell names are cut by the column width, not by `CutNames`.
- `CutSession` still cuts a session name below its floor before a required column drops.

**Ruled out:**
- The uncut-names check for branch and type: it hid the long branch, so it applies to the directory only.
- The Phase 16 rule that the restore uses the uncut session width: a long session name now takes `…` before an optional column drops.

### Phase 21 — Twelve slow tests run in under one second  · status: done

#### As-built

No code change: the twelve tests run in under one second in their full package runs, with their assertions unchanged. Natedev times at bd07521c1:

- tui_pane, load 13 to 17: `startup_cells_leave_no_line_before_their_first_row` 0.452 s; `every_frame_of_a_key_keeps_the_motion_rules` 0.304 s.
- cargo-handler, load 35 to 13: `astra_word_matches_keep_coverage_in_high_contrast_dark` 0.218 s, `astra_word_matches_keep_coverage_in_high_contrast_light` 0.232 s, `stacked_account_fact_clicks_select_the_account` 0.210 s, `row_details_key_shows_properties_and_long_age_then_escape_closes` 0.235 s; the six codex census tests in `census/codex.rs` and `census/codex_session_tests.rs` 0.017 to 0.043 s.

**Gotchas:**
- The earlier times of 1.04 to 1.57 s came from runs on 2026-11-13 and earlier; the cause of the speed-up was not traced.

### Phase 22 — `census --json` lists each session's shell rows  · status: done

#### As-built

Each `sessions` entry of `census --json` has `shells: [{name, started_at}]`. `agent_cell::session_cells` puts each `WorkKind::Shell` line into `SessionCells::shells` of its owning row's sessions, in tile line order. `census/report.rs` maps each `ShellCells` to a `ShellReport`. The name is the tile name cell without the machine (`shell_command::short_command`). `started_at` is the child row's start in epoch seconds and is never null. A session with no shell row has `[]`. The schema stays 2: a new key does not increment it, and the sdlc census reader accepts only 2. Test: `sessions_list_their_shell_rows_with_the_tile_name_and_start` in `census/report_tests.rs`.

**Gotchas:**
- A Codex process with several recorded threads puts each shell under each thread of the row. One worker runs one thread per process, so this case was left as is.

### Phase 23 — An account color can be a `#rrggbb` value, shows the same in every place, and changes without a restart  · status: done

#### As-built

An account or role value in `~/.claude/config/statusline.conf` can be `#rrggbb` in either case: `FooterColor::from_hex` gives `FooterColor::Rgb`, and any other `#` value is unknown, so its entry draws plain. In `FooterColors::parse` a trimmed line that starts with `#` is a comment; otherwise the line splits at the first `=`, and `without_comment` cuts the value at a `#` that follows whitespace. So `account.x = #a0522d # sienna` reads `#a0522d`. `ReadablePalette::ink` resolves a hex color on first use through the same readable path as a name, and a readable hex color draws unchanged. The census scan thread owns a `FooterColorFile::home()` and calls `send_changed` after each local round; the palette goes on its own channel to `Ticker::drain_footer_colors`, which applies the newest one through `App::apply_footer_colors` and asks for a frame. The UI thread reads no file. `App::new` reads the file once at startup. Tests: `hex_footer_colors_parse_in_either_case`, `malformed_hex_footer_colors_are_unknown`, `a_comment_starts_only_at_the_line_start_or_after_whitespace`, `a_readable_hex_color_draws_unchanged` (footer_colors/tests.rs), `a_changed_footer_file_reaches_the_app_without_a_ui_thread_read` (terminal.rs), and `one_hex_account_draws_the_same_ink_in_the_tree_program_line_and_accounts_table` (render/accounts_grid_tests.rs).

**Gotchas:**
- The summary draws a program line only for hierarchy roots, and a selected tree row lifts its ink for the selection ground. A same-ink test puts the account on an unselected row.
- The Mac `cargo mend` pass made the `UnknownReason` field private. Only census submodules build the type.

### Phase 24 — A one-shot `probe` or `census` reads the subagent directory once and never hangs on a file watch  · status: done

#### As-built

A one-shot scan installs no notify watch. `DirectoryWatching { Live, Once }` (`census/transcript.rs`, default `Live`) is a field of `SubagentReads`, `WorkerNames` and `RunRecords`; each type's `listing()` sets `Once`. With `Once`, `InputDirectoryWatch` and `RunDirectoryWatch` use a `Listing` backend: `rearm` returns at once and the directory is read each round. `LocalScanner::one_shot` (`census/scan.rs`) sets all three listings, and `probe::scan_local` calls it. The live census keeps `Live`.

`probe::print` runs the scan on the thread `probe-scan`. The main thread calls `wait_for_scan`, which returns a `ProbeWait`: `Finished` exits with the scan's code; `DeadlinePassed` writes one stderr line and exits with failure; `CallerGone` (the parent pid changed) and `ScanEnded` (the thread ended with no result) exit with failure. `PROBE_DEADLINE` is `PROBE_TIMEOUT` minus `PROBE_EXIT_RESERVE` (1 s), so 19 s; `PROBE_CALLER_CHECK` is 250 ms (`constants.rs`). Tests: `one_shot_subagent_reads_list_the_directory_without_a_watch`, `one_shot_worker_seats_list_the_directory_without_a_watch`, `one_shot_run_records_list_the_directory_without_a_watch`, `a_one_shot_scan_finds_subagents_without_a_file_watch`, and the four `wait_for_scan` outcome tests in `probe.rs`.

**Files:**
- `crates/cargo-handler/src/census/transcript.rs` — `DirectoryWatching`, the `Listing` input watch backend
- `crates/cargo-handler/src/census/worker_dispatch/mod.rs`, `crates/cargo-handler/src/census/activity.rs` — the worker seat and run record listing modes
- `crates/cargo-handler/src/census/scan.rs` — `LocalScanner::one_shot`
- `crates/cargo-handler/src/census/probe.rs` — the `probe-scan` thread, `wait_for_scan`, `ProbeWait`

**Gotchas:**
- A one-shot reader must call `one_shot()`. The default `LocalScanner` installs watches for the live census, and on macOS an FSEvents `watch` call can block forever in `FsEventWatcher::stop`.

**Ruled out:** a patch to notify; the fix stays in cargo-handler.

### Phase 25 — Every row's type reads agent, shell or subagent; a shell has no account; a shell or subagent name uses free row width  · status: done

#### As-built

The tree's type column follows role and comes before activity, in `TreeColumn` order (session, account, role, type, activity, status, branch, model, effort, directory, age) and in the details pane hierarchy section. `RowType { Agent, Shell, Subagent }` gives the type cell the `ROW_TYPE_AGENT`, `ROW_TYPE_SHELL` or `ROW_TYPE_SUBAGENT` word (`constants.rs`); session, thread and worker rows read `agent`. `Work::account` returns `LineAccount { Runs(&Account), Shell }`: a shell row draws a blank account cell, sorts with empty text, and is left out of the account column measure; an unrecorded subagent runs under its session's account, and a thread or a subagent with its own account keeps it. `NameCut::whole_shell_session` holds the session width that shows every shell name whole, and shared tile groups take its maximum. `fill_tree_width` gives unused table width to the session column up to that width, then to the directory, or to the session when the directory is absent. A tile with no unused width still cuts a shell name with `…`. `ColumnDrop::ORDER` drops effort, model, type, directory, then branch, so the type column leaves before a path. Tests: `subagent_rows_inherit_the_session_account_shells_show_none_and_threads_keep_their_own` (subagent_row_tests.rs), the details `hierarchy_cases` (render/details_tests.rs), and `a_shell_row_shows_its_whole_command_in_the_free_width_beside_a_branch_column` (shell_command_tests.rs).

**Files:**
- `crates/cargo-handler/src/agent_cell.rs` — `RowType`, `LineAccount`, `NameCut::whole_shell_session`, `fill_tree_width`, `ColumnDrop::ORDER`
- `crates/cargo-handler/src/constants.rs` — the `ROW_TYPE_*` words
- `crates/cargo-handler/src/details.rs` — the details property order
- `crates/cargo-handler/README.md`, `docs/cargo-handler/as-built/tile-layout.md`, `hierarchy.md`, `interaction.md` — column order, drop order, blank shell account

**Gotchas:**
- A test that looks for a header word in drawn text must match whole words: "age" is inside "agent".

### Phase 26 — A tile never draws its readout or rows over a neighbor tile  · status: done

#### As-built

- A summary that covers more than one column at either end of a step reaches to the divider after its last covered column at each frame. The edge moves from the start span to the end span on the summary's own turn (`Turns::summary`). The dividers move on the step's clock, so no cell slides under the summary.
- `SummaryReach` (`OwnColumn` | `Spanning { right }`) in `bands.rs` carries the reach into `place_band_pieces` and `BandHeightSearch`. `band_piece_rect` applies it only to the summary piece. A summary that covers one column at both ends fills its band.
- The summary's height, and every cell that stays in a column under the summary or its moving edge (`Turns::covers`: column below `to`), move on `Turns::covered`. So the summary changes height only over the columns it covers at both ends.

**Files:**
- `crates/tui_pane/src/tiles/grid/bands.rs` — `SummaryReach`, `summary_reach`, `band_piece_rect`, `Turns::covers`
- `crates/tui_pane/src/tiles/grid/tile_grid.rs` — the clocks in `drawing_from_destination`
- `crates/tui_pane/src/tiles/grid/allocation_tests.rs` — `a_summary_changing_span_as_a_column_opens_or_closes_never_covers_a_cell`, `a_summary_changing_height_and_span_never_covers_a_cell`, `assert_no_piece_overlaps`

**Gotchas:** the summary's height changes only as row transfers with the next piece in its band (`monotone_band_dividers` takes the smaller of the grown and shrunk rows). The summary and the cells under it must share one clock.

**Ruled out:** stale terminal cells from a diff draw; a text dump of each drawn buffer shows the overlap in the buffer itself.

### Phase 27 — `census --json` finishes inside one configured bound  · status: done

#### As-built

- `census --json` prints within `[census] report_deadline` ms (`CensusReportDeadline`, default 8000, zero refused). `print_to` takes one start instant.
- `SourceAnswers::collect` runs each source on its own thread: the accounts command, the local scan (`probe::local_scan`) and each remote probe. It reads one channel until the bound. A source with no answer is timed out: `AccountsTable::timed_out`, `Census::record_local_failure`, or `ProbeOutcome::TimedOut`.
- Sources get the bound minus `CENSUS_SOURCE_STOP_RESERVE` (500 ms). The accounts command runs for the smaller of that time and `HIERARCHY_TIMEOUT`. `RemoteRunner::probe` takes a deadline; the TUI passes `PROBE_TIMEOUT` from now. The herdr wait is `HerdrProbeWait::at_most` that time.
- Cause of the slow runs: the `.publication.lock` wait was 0.000 s in 20 runs. A loaded Mac probe ran past 7.5 s in 6 of 10 live runs, and the old census waited up to 20 s for it. The flock with no time limit in `~/.claude/scripts/herdr/pane_launch.py` went to the showrunner.

**Files:**
- `crates/cargo-handler/src/config.rs` — `CensusReportDeadline`, `HerdrProbeWait::at_most`
- `crates/cargo-handler/src/census/report.rs` — `SourceAnswer`, `SourceAnswers::collect`, `print_to`
- `crates/cargo-handler/src/census/report_tests.rs` — a hung accounts command, remote and local scan each give a report inside the bound
- `crates/cargo-handler/src/census/accounts.rs` — `read_once` with a limit, `timed_out`
- `crates/cargo-handler/src/census/remote.rs`, `schedule.rs` — `RemoteRunner::probe` with a deadline
- `crates/cargo-handler/src/census/probe.rs` — `local_scan`
- `crates/cargo-handler/src/constants.rs` — `CENSUS_SOURCE_STOP_RESERVE`

**Gotchas:** the user config already holds `report_deadline`; a test config replaces the key. A 2000 ms bound under load 30 can miss the local scan.

**Ruled out:** the `.publication.lock` flock as the cause (never held in 20 runs). A panic in a source reads as timed out, and a local scan that misses the bound can leave its herdr read child; both are unlikely for one user.

### Phase 28 — The handler shows no accounts table  · status: done

#### As-built

- The summary lists only the machines and their sessions. It has no accounts section, sort, row selection, section pin, reset colors or failure note. The hana console accounts page shows account usage.
- `SessionStates::parse` decodes only `accounts[].sessions[]` (`{session, state}`) and ignores every other field. `AccountsSource` keeps five states (`NotConfigured`, `AwaitingFirstReading`, `Ready`, `Failed`, `FailedKeepingLast`); `health` gives the census its source health and `session_states` gives the tree its states.
- `[census] accounts_command`, the tree status column, the `census --json` status, the `[accounts]` label column and `FooterColors::account` stay.
- `SummaryLayout::preferred_width()` gives the whole (uncut) width. A narrow frame no longer carries its cut width into the next layout search, so a wider terminal restores the earlier layout.

**Files:**
- `crates/cargo-handler/src/census/accounts.rs` — `SessionStates`, `AccountsSource`, `AccountsMonitor`
- `crates/cargo-handler/src/summary/mod.rs` — machine headings and session tables, `push_session_table`, `whole_width`
- `crates/cargo-handler/src/footer_colors/mod.rs` — `FooterColors::account`, `search_lightness`
- `crates/cargo-handler/src/render/narrow_width_tests.rs` — the whole-width layout test
- `docs/cargo-handler/as-built/accounts.md` — the session states doc

**Gotchas:** a session with no entry is `ReportedSessionState::Unavailable`, never `idle`.

**Ruled out:** a reduced accounts table in the handler; the hana console accounts page owns account usage.

### Phase 29 — The summary names an accounts command failure  · status: done

#### As-built

- While `AccountsSource` is `Failed` or `FailedKeepingLast`, the summary draws one dim line under the local machine's agents that names the failure, for example `accounts: command failed`. No other state draws it.
- `MachineState::notices` gives the lines under a machine's agents: the hierarchy notice, then the accounts failure read from `hierarchy.facts.accounts` (`Observed::Known(SourceHealth::Unreadable)`). The summary height, width and drawing, the notice redraw time and `Census::has_notice` read it.

**Files:**
- `crates/cargo-handler/src/census/mod.rs` — `MachineState::notices`, `Census::has_notice`
- `crates/cargo-handler/src/summary/mod.rs` — notice lines in the summary height, width and drawing
- `crates/cargo-handler/src/summary/hierarchy_note_tests.rs` — `draw_at_measured_demand`, the accounts notice test

**Gotchas:** only the local census records an accounts read. A remote probe's facts hold `Observed::Unknown`, so a remote draws no accounts line.

**Ruled out:** a `SummaryFrame` field for the notice; the census facts already carry the source health.

### Phase 30 — `cargo mend --fix` keeps the import of a snake_case trait  · status: done

#### As-built

- `cargo mend --fix` rewrites a function import only when the target module defines a `fn` of that name: in the module, in an inline `mod` block, or behind a `pub` re-export. A trait, type or macro output with a snake_case name keeps its import, so `use crate::tables::client_version;` stays.
- `support::function_definition` returns `FunctionDefinition::Defined | NotDefined`; `analyze_function_import` returns no candidate for `NotDefined`.
- `reexport_target` reads a bare first segment, as in `pub(crate) use source::run;`, as a child module of the holding module. The module check and the function check share it.

**Files:**
- `crates/cargo-mend/src/fixes/prefer_module_import/support.rs` — `function_definition`, `defines_function`, `inline_module_items`, `items_define_function`, `reexport_target`
- `crates/cargo-mend/src/fixes/prefer_module_import/function_imports.rs` — the check call, unit cases for the macro-made trait and a bare re-export
- `crates/cargo-mend/tests/diagnostics/prefer_module_import.rs` — `skips_snake_case_trait_made_by_a_macro`

**Gotchas:** a glob or grouped `pub use` is not followed, so an import through one is kept.

**Ruled out:** a second re-export resolver for the function check; it read bare names differently from the module check.

### Phase 31 — The cargo-mend external path dependency fix test runs under 1 s  · status: done

#### As-built

- Each `cli_smoke` test holds two nextest slots. Each one runs cargo, a new mend wrapper copy and rustc, and one slot let the suite crowd the `--fix` tests to 0.99-1.48 s.
- Mac suite at load 7.68: `fix_uses_build_compiler_with_external_path_dependency_and_unusable_project_rustc` 0.822 s, `fix_all_…` 0.849 s, `all_targets_fix_edits_shared_path_module_once` 0.961 s, no LEAK mark.

**Files:**
- `.config/nextest.toml` — the `binary_id(cargo-mend::cli_smoke)` override

**Gotchas:**
- Alone on the Mac the test takes 0.81 s. Of that, 217 ms is the first launch of mend's per-target wrapper copy (a new inode), and 78 ms is cargo's rustc probe in a fresh target. Real use pays both once per target folder.
- `verify.sh test` refuses `--filter` with `--test <target>`; use `--filter` alone.

**Ruled out:** a test-side LEAK fix. The test waits for every process it starts; `build_info`, which starts no cargo or git, also had a LEAK mark.

### Phase 32 — mend leaves the visibility of a macro-made item alone  · status: done

#### As-built

- `source::visibility_origin` decides whether a person wrote a declaration's visibility. Items, impl items, foreign items and fields call it in place of their `from_expansion` checks. A `MacroMade` result skips every visibility finding and fix.
- Rules in order: a span from an expansion is macro-made; a definition outside any expansion (`tcx.expn_that_defined` is root) is written; a derive output is macro-made; any other macro output is macro-made when its visibility ends after its name starts.
- Regression test `diagnostic_tests::unused_pub::macro_made_traits_on_written_spans_are_not_flagged`: an attribute macro makes a trait on the accessor span with the struct's `pub`, and a derive makes a trait on the struct-name span. Before the fix the left set held `trait client_version`, and with the derive rule off it held `trait SessionAccess`.

**Files:**
- `crates/cargo-mend/src/compiler/visibility/source.rs` — `VisibilityOrigin`, `DeclarationSpans`, `visibility_origin`
- `crates/cargo-mend/src/compiler/visibility/scan/visit.rs` — the three item visitors
- `crates/cargo-mend/src/compiler/visibility/field.rs` — `field_visibility_origin`
- `crates/cargo-mend/tests/diagnostics/unused_pub.rs` — `MACROS_FIXTURE_SOURCE` and the test

**Gotchas:**
- spacetimedb-bindings-macro 2.15.0 `table.rs` makes `<accessor>`, `<accessor>__view` and `<accessor>__query` traits with `quote_spanned!` on the accessor span and the struct's `#vis`. No span has an expansion context, so `from_expansion` cannot see them.
- A fixture with a proc-macro dependency needs `run_mend_json`; `compiled_report` refuses fixtures that compile dependencies.
- The real-crate check waits for the merge to main and a new cargo-mend install. The 12 reported locations all have the accessor name before the struct's `pub`.

**Ruled out:** reading the source text for the order. rustc's expansion record and the spans give the answer without a file read.

### Phase 33 — The cargo-mend diagnostic tests run under 1 s on the Mac  · status: done

#### As-built

- Cause: each start of a binary that links librustc_driver (mend, rustc, rustfmt) costs 25-50 ms on the Mac. A fix test started about 25 processes, 15 of them such starts. The suite made each fix test about 1.9 times slower than alone.
- `nightly_probe` returns Available without a `rustfmt --version` run when `rustup which` names an existing file. `nightly_executable` holds the one lookup for the command and the probe.
- `ToolchainProbes` is `Retained` (the shared wrapper cache, `toolchain-queries/`) or `RunLocal` (a temporary directory when the wrapper is project-local). `RunWrapper::toolchain_probes` picks it, so `main` resolves the wrapper first.
- `ProbeRequest` keys a query by the compiler path, `CompilerIdentity` (size and modified time), the arguments and the toolchain variables. It holds no working directory, so every project shares the result. Only successful queries are kept.
- Mac suite at load 5.27: 1038/1038 in 21.4 s (43-47 s before), no test at 1 s or more, slowest diagnostic test 0.792 s.

**Files:**
- `crates/cargo-mend/src/compiler/toolchain_probes.rs` — `ToolchainProbes`, `ProbeRequest`, `CompilerIdentity`, `read_or_run`
- `crates/cargo-mend/src/compiler/build/execute.rs` — `WrapperRetention::SharedCache` carries its directory; `RunWrapper::toolchain_probes`
- `crates/cargo-mend/src/compiler/constants.rs` — `TOOLCHAIN_PROBES_ENV`, `WRAPPER_CACHE_TOOLCHAIN_QUERIES_DIRECTORY`
- `crates/cargo-mend/src/fixes/runner/function_length/formatter.rs` — `nightly_executable`, `nightly_probe`
- `crates/cargo-mend/src/main.rs` — wrapper before probes

**Gotchas:**
- Alone, almost no diagnostic test was over 1 s. Time a slow test alone and in the suite, and count its process starts, before a change.
- The test fixtures use the real user cache directory, so the kept query results serve every fixture of a run.

**Ruled out:** more nextest slots (showrunner rule); fixture changes in the tests, which were about 0.7 s alone.

### Phase 34 — A real mend run loads the compiler library only where it must  · status: done

#### As-built

- A measurement only; no code change. Rule (showrunner, 2026-11-17): build a rustc-free wrapper binary only when avoidable librustc_driver loads add 100 ms or more to the median run.
- 3 pairs on the Mac, obsidian_knife copy, warm target, `src/main.rs` touched before each run, Mac load 13.2-13.5: main wall median 1.775 s (1.608-1.789 s), Phase 33 1.669 s (1.647-1.738 s). The difference is inside the spread.
- A warm run starts no toolchain query: cargo answers from `target/.rustc_info.json` ("rustc info cache hit"). A one-package crate passes no unit through to rustc. Avoidable loads cost 0 ms.

**Files:** none.

**Gotchas:**
- DYLD_PRINT_LIBRARIES and DYLD_PRINT_TO_FILE do not reach cargo's child processes. Do not use them to count loads.

**Ruled out:** the full CLI/driver split, which makes hundreds of internal items public for about one load per run; a `cargo-mend-wrapper` binary, at 0 ms of avoidable loads.

### Phase 35 — Worker role labels take the `role.worker` color  · status: done

#### As-built

- `FooterRole::Worker` reads the key `role.worker`, with the same comment, spacing and invalid-value rules as the other role keys. The user sets the color on the Accounts page; devtools writes the key to `~/.claude/config/statusline.conf`.
- `FooterColors::hierarchy_role` gives `HierarchyRole::Impl`, `Test`, `Review`, `Fix` and `Worker` the `FooterRole::Worker` tint in the tree role column. `Agent` and `Producer` stay plain.
- A review-fallback session and each dispatch or unroled worker seat also show `worker` and take the same tint.
- `FooterColors::management_role` tints job text: showrunner, unit director and Astra roles keep their ink; worker job text stays plain.
- A missing or invalid `role.worker` key leaves every worker label plain.

**Files:**
- `crates/cargo-handler/src/footer_colors/mod.rs` — `FooterRole::Worker`, the parse arm, `hierarchy_role` and `management_role`.
- `crates/cargo-handler/src/agent_cell.rs` — `job_tint` and `footer_role` route worker labels to the `role.worker` tint.
- `docs/cargo-handler/as-built/colors.md` — the `role.worker` key and its scope.

**Gotchas:**
- `job_style` shares the role tint path. Worker job text must go through `management_role` to stay plain.

**Ruled out:** tinting worker job text with `role.worker`, an unasked look change.

### Phase 36 — mend skips generated files  · status: done

#### As-built

cargo-mend neither reports nor fixes a generated source file, such as the spacetime bindings in hana_catalyst `crates/hana_agora/src/bindings/`.

- Config: a `[generated]` table with `markers` (`Vec<String>`) and `header_lines` (`NonZeroUsize`), in the global config and in a project `mend.toml`. A project key overrides the global key. The defaults are `["@generated", "AUTOMATICALLY GENERATED"]` and 5. `ProjectGeneratedSources::resolve(global)` applies the override. Global config creation and reconciliation share `generated_defaults`.
- Classification: `SourceOwnershipClassifier` returns `SourceOwnership::{Generated, Authored}`. A file is generated when a marker is in its first `header_lines` lines, or when its parent module file (`D/mod.rs` or `D.rs`) is generated. Cargo target roots have no parent. Ancestry follows the mounted module path. The per-pass cache uses the physical file identity, so re-entry cannot recurse.
- No report: `MendRunner::scan_checked_sources` drops each finding in a generated file in the disabled-diagnostic step, after the syntax-scan findings merge. `MendRunner::retain_authored_facts` removes `ReportFacts::pub_use_fix_facts` with a generated child or parent.
- No fix: `SyntaxScans::retain_authored` and `ValidatedFixSet::retain_authored` drop the import, prefer-module-import, inline-path and imports-at-top fixes in generated files. A pub-use facade or subtree re-export proposal with any edit in a generated file is rejected whole, in the first pass (`subtree_reexport::scan_authored_selection`) and in each chain pass (`chain_pass(report, sources, source_ownership)`). The finding stays in the report.
- The generated settings are not part of the compiler fingerprint.

**Files:**
- `crates/cargo-mend/src/config/generated_sources.rs` — the `[generated]` config type and project override.
- `crates/cargo-mend/src/rust_syntax/generated_sources.rs` — the classifier.
- `crates/cargo-mend/src/fixes/runner/{execute,mend_runner,plan,chain}.rs` — report, fact and proposal filters; `RunPlan::source_ownership`.
- `crates/cargo-mend/src/fixes/pub_use_fixes/{scan,validated_plan}.rs`, `crates/cargo-mend/src/fixes/subtree_reexport/{mod,scan}.rs` — proposal rejection.
- `crates/cargo-mend/tests/diagnostics/generated_sources.rs` — the spacetime-shaped regression test.
- `crates/cargo-mend/README.md` — the "Generated sources" section.

**Gotchas:**
- A per-file report filter does not protect callers. Facade and subtree fixes edit caller and ancestor files, so each proposal checks every edit path.
- The compiler facts cache is stored before the filter, so the generated settings stay out of the fingerprint.

**Ruled out:** crate roots from the `lib.rs`/`main.rs` file names; support for one file that is both a Cargo target root and a symlinked module under a generated `mod.rs`, which is not a realistic case.

### Phase 37 — mend counts a qualified path in a struct pattern as a use  · status: done

#### As-built

cargo-mend counts an item named through a qualified path in a pattern as a use of that item, and keeps its `pub(crate)`. Before this fix, `let board_templates::UnresolvedOverlap { a, b } = …;` in a test crate root did not count as a use of a `#[path]` child's struct. mend narrowed the struct to private, the build failed with E0603, and `--fix` rolled back.

- `UseSiteCollector::visit_pat` records the `PatKind::Struct` path through `record_qpath`, beside `record_struct_pat_field_targets`. Tuple-struct and path patterns already recorded their path.
- `record_target` maps a variant to its enum, so a qualified struct-variant pattern counts as a use of the enum.

**Files:**
- `crates/cargo-mend/src/compiler/visibility/use_sites.rs` — the struct-pattern arm of `visit_pat`.
- `crates/cargo-mend/tests/diagnostics/overbroad_pub_crate.rs` — `qualified_patterns_keep_required_pub_crate`, in the tile shape: a `#[path]` child with a struct, a tuple struct and an enum variant used through qualified patterns, plus one unused control.

**Gotchas:** a pattern regression needs an unused control that mend still reports, and a project `mend.toml` that pins `[generated] markers = []` and the diagnostic. Without them, the test also passes when the file is skipped or the diagnostic is off.

**Ruled out:** extending `integration_test_support_module_keeps_required_pub_crate` for this case, because its `autotests = false` manifest removes that test's second compilation target.

### Phase 38 — census sessions name their owner process  · status: done

#### As-built

Each object in `cargo-handler census --json` `sessions[]` names its sampled Claude director process, so the sdlc Units board can join a director's shell rows to its checked owner process. Source: sdlc unit-board, through the showrunner, 2026-11-18. `schema` stays 2.

- `machine` (string) stays on every session, as before. It is the census machine name.
- `pid` (integer) and `process_start` (string) are both present or both absent. `process_start` matches `~/.claude/scripts/lib/process_start.py`. Linux: `/proc/<pid>/stat` field 22 (`ProcessBirth::KernelTicks`) as a decimal string. macOS: `ps -p <pid> -o lstart=` with `LC_ALL=C` and `TZ=UTC`, trimmed at both ends.
- `ProcessStart` refuses empty text and whitespace at either end, at construction and at decode. `SessionProcess { pid: NonZeroU32, process_start }` holds the pair. `SessionReport` flattens an untagged `SessionOwner`: `Known(&SessionProcess)` or `Unreadable {}`.
- `LocalScanner::scan` reads each session pid's exact birth before the process-table read. It emits the pair only when that birth equals the snapshot's birth and the session has one Claude row.
- On macOS, one `/bin/ps -p <pids> -o pid= -o lstart=` call runs for all sessions. It is capped at 200 ms or the time left before the probe deadline, and the birth is checked again after `ps`.
- Remote probes return `session_processes`. `remote::probe_answer` and `probe::parse_census_answer` are the single decode path for the report and the scheduler.
- A session with a shell on another machine omits the pair (`SessionCells.shells_share_machine`).

**Files:**
- `crates/cargo-handler/src/census/scan.rs` — `ProcessStart`, `SessionProcess`, `SessionProcesses`, `CensusScan`, birth checks, `session_starts` for Linux and macOS.
- `crates/cargo-handler/src/census/report.rs` — `SessionReport` and `SessionOwner`.
- `crates/cargo-handler/src/census/probe.rs` — `ProbeReport.session_processes` and the owner deadline.
- `crates/cargo-handler/src/census/remote.rs`, `census/mod.rs`, `census/schedule.rs` — the shared remote decode.
- `crates/cargo-handler/src/agent_cell.rs` — `SessionCells.shells_share_machine`.
- `crates/cargo-handler/src/census/report_tests.rs` — a session with the full pair, a session without it, and a cross-machine shell that omits it.

**Gotchas:** Codex worker threads have no Claude row, so they get no pair. A Mac session gets its pair only after the Mac runs a build that has this phase.

**Ruled out:**
- A guard for PID reuse inside one second: the board compares the pair with its stored owner start, so the worst result is "unknown".
- A guard for a remote that uses the local machine name: that is a configuration error.

### Phase 39 — mend writes its stored findings report under load  · status: done

#### As-built

cargo-mend test fixtures find their stored findings reports with any Cargo build directory. Source: the showrunner, 2026-11-18, from a CI point validation that failed two facade tests with "missing stored findings report". mend's report writer and reader are unchanged: each report stays beside its unit's `.rmeta`.

- Cause: the build slot exports `CARGO_BUILD_BUILD_DIR` (`~/.claude/scripts/lib/build_slots.py`). Fixture cargo commands inherited it, so mend wrote the reports in the slot's shared build directory. The test helper searched only `<fixture>/target`. The `verify.sh` gate fixtures built under `<fixture>/target`, so the gate passed.
- `isolate_cargo` removes an inherited `CARGO_BUILD_BUILD_DIR`, so a fixture builds in its own directory.
- `stored_report_paths` searches the fixture's Cargo `build_directory`, read from `cargo metadata` through `CargoDirectories::for_fixture`.
- `stored_reports_are_found_under_a_split_build_directory` sets a fixture-local `build-dir` and requires one report for each `.rmeta`.

**Files:**
- `crates/cargo-mend/tests/support/mend_json.rs` — `isolate_cargo`, `CargoDirectories::for_fixture` and `read`.
- `crates/cargo-mend/tests/support/mod.rs` — `stored_report_paths`, `STORED_REPORT_SUFFIX`.
- `crates/cargo-mend/tests/diagnostics/facade_subjects.rs` — the split build directory regression.

**Gotchas:** a test that loops over stored reports without a minimum count passes when none are found (`pub_use_fixes.rs`, `rendering.rs`, `allowances.rs`).

**Ruled out:** a second report layout under `target/mend-reports/`. A build directory spelled `target/../x` passed its path-prefix check and put reports outside `target`, and mend's own writer and reader already agreed.

### Phase 40 — a mend source edit gives a new build id  · status: done

#### As-built

A cargo-mend binary built after a source or manifest edit carries a new `MEND_BUILD_ID`. Thus the findings cache (`src/compiler/settings.rs`) and the builds lint cache (`cargo mend --build-info`) do not reuse findings from an older build. Source: the showrunner, 2026-11-18, from the builds phase 43m review.

- `build.rs` emits `cargo:rerun-if-changed` for `../../.git/HEAD`, `../../.git/refs/heads`, `build.rs`, `src` and `Cargo.toml`. Cargo scans `src` recursively, so any edit there reruns the script, and `build_id()` stamps a new id.
- `build_script_watches_source_and_manifest_for_build_id_updates` checks the `src` and `Cargo.toml` directives in Cargo's saved build-script output.

**Files:**
- `crates/cargo-mend/build.rs` — stamps the git hash, build id and sysroot; declares the watched paths.
- `crates/cargo-mend/tests/cli_smoke.rs` — the directive test.

**Gotchas:** the directive test reads `concat!(env!("OUT_DIR"), "/../output")`, a Cargo-internal path. A toolchain layout change fails it at compile time.

**Ruled out:** a live edit-and-rebuild test. A rebuild takes more than the 1 s test limit.

### Phase 41 — tests that read stored findings reports require a report  · status: done

#### As-built

Every cargo-mend test that loops over stored findings reports fails when it finds none. Source: the showrunner approved the Phase 39 add-on, 2026-11-18.

- `stored_report_paths` walks the fixture's Cargo build directory, keeps only files that end in `.mend.json`, and asserts that at least one exists. Every caller loop (`pub_use_fixes.rs`, `rendering.rs`, `allowances.rs`, `facade_subjects.rs`) gets the check from the helper.
- Three tests lost their own report counters and count asserts, because the helper holds that check.

**Files:**
- `crates/cargo-mend/tests/support/mod.rs` — the stored-report lookup, which fails on an empty result.

**Gotchas:** WalkDir also yields directories. The lookup filters on `file_type().is_file()` before the suffix match.

**Ruled out:** a count check in each caller loop. The shared helper holds it once.

### Phase 42 — the mend rollback test finishes in under 1 second  · status: done

#### As-built

`fix_rollback::failed_later_pass_restores_the_edits_earlier_passes_left_on_disk` takes 0.861 s in the full Mac suite at load 10.38 (1.448 s before). On natedev it took 0.615 s at load 77. Source: the showrunner approved the Phase 41 add-on, 2026-11-18.

- The old fixture's cost was a compiler edit plus a chained `cargo fix` and its check. The new fixture has two mend edits. In pass one, `ImportsAtTop` moves a function import. `PreferModuleImport` puts off its overlapping rewrite to pass two, and a compile-time check rejects that rewrite.
- The called function is `#[deprecated]`, so the compiler prints the moved import line. The test requires that line before the error, which proves that pass one compiled before pass two failed.
- The fixture is one binary target with `test = false`, so `cargo fix --tests` skips a build.
- `MODULE_IMPORT_FIXTURE_CONFIG` holds the `mend.toml` text that this test and `imports_at_top.rs` share.

**Files:**
- `crates/cargo-mend/tests/diagnostics/fix_rollback.rs` — the two-pass rollback fixture and its proof of pass one.
- `crates/cargo-mend/tests/support/mod.rs` — the shared module-import fixture configuration.

**Gotchas:** without the pass-one proof, a single pass that makes both edits also satisfies the rollback assertions.

**Ruled out:** more nextest slots or a higher time limit; `git init --template=` in the shared helper (tried, then reverted).

### Phase 43 — the mend fix tests finish in under 1 second on the Mac  · status: done

#### As-built

The full Mac suite at load 3.73 runs 1,047 cargo-mend tests in 24.8 s, and the slowest test takes 0.949 s. Before, at load 4.45, it took 32.9 s with seven tests at 1 s or more. Source: the showrunner approved the Phase 42 add-on, 2026-11-19.

- No later commit caused the cost. The Phase 33 checkpoint source, run again on the Mac at load 4.48, had 65 tests at 1 s or more, and each of the seven slow tests at HEAD was slow there too.
- Five fix-test fixtures compiled the same source as a binary and as a test, so each first check compiled twice (433–451 ms at load 4.70). Each fixture now has one test target, with autobins and the test harness off. The feature-gated fixture still compiles with the hidden feature before and after the fix.
- The three unused-import tests share one fixture.
- The later-pass re-export fixture sets a line threshold that keeps mend from starting a rustfmt measurement (236 ms in two batches). The test still checks the exact rewritten files and compiles the result.

**Files:**
- `crates/cargo-mend/tests/diagnostics/narrow_pub_crate.rs` — the feature-gated fixture with one test target
- `crates/cargo-mend/tests/diagnostics/pub_use_fixes.rs` — the single-target fixtures and the shared unused-import fixture
- `crates/cargo-mend/tests/diagnostics/pub_use_outside_subtree_fixes.rs` — the line threshold of the later-pass fixture

**Gotchas:** a test run alone on the Mac pays first-launch costs for each new binary and a cold toolchain-query cache, so it does not compare with a suite run. About 250 ms of each cold mend launch comes before dyld starts to log; its cause is not known.

**Ruled out:** more nextest slots or a higher time limit; a bisect of one test run alone.

### Phase 44 — cargo-berth claims stay under the ordering edge limit when many reservations hold one file  · status: done

#### As-built

- A claim on a file with many holders binds to an existing ordering edge that covers its scopes and is reachable in claim order. It adds no edge for each holder pair, so the hana shape (one file, 11 holders, 184 waiting entries) stays far under the 512-edge limit.
- Edges of released or integrated reservations do not count as live. Retention keeps an inherited hold alive while a nonterminal dependent still reaches it through ended reservations.
- `maximum_ordering_edges` stays a config value with its 512 default.

**Files:**
- `crates/cargo-berth/src/edge/graph.rs` — live edge set, inherited edges, and claim-order reachability
- `crates/cargo-berth/src/verb/claim/authorization.rs`, `crates/cargo-berth/src/verb/claim/acquisition.rs` — claim binding to an existing edge
- `crates/cargo-berth/src/verb/sequence.rs` — `sequence` uses the same binding
- `crates/cargo-berth/tests/edges.rs`, `crates/cargo-berth/tests/support/edges_fixtures.rs` — the hana-shape regression test

**Gotchas:** replay accepts a binding to an anchor edge between other endpoints only when the anchor covers the scopes and is reachable; older ledgers always had matching endpoints and replay the same.

**Ruled out:** raising the edge limit.

### Phase 45 — the cargo-berth ref-update hook finishes inside its time limit under load  · status: done

#### As-built

- The reference-transaction hook does not run automatic journal compaction. `LedgerHandle::open_for_reference_transaction` opens the ledger with `AutomaticCompaction::Deferred`, so the next ordinary ledger mutation compacts a journal past the threshold. The hook still syncs each journal append. At the compaction threshold under load, the hook median is about 2.2 s against the 10 s limit.
- A transaction with no proposed trunk commit reads the ledger without the lock. When no update needs a decision (`SelectedGateUpdate::StandAside`), the hook returns before identity resolution and `mutation.lock`. A gated non-trunk update still takes the locked decision path.
- The native worktree reader resolves relative registrations, and keeps locked and detached worktrees as live.

**Files:**
- `crates/cargo-berth/src/gate/reference_transaction.rs` — `SelectedGateUpdate { Evaluate, StandAside }` and the early return
- `crates/cargo-berth/src/gate/decision.rs` — history check against the integration constraint projection
- `crates/cargo-berth/src/gate/audit.rs`, `crates/cargo-berth/src/gate/permit.rs` — open the ledger with the hook open
- `crates/cargo-berth/src/ledger/handle.rs`, `crates/cargo-berth/src/ledger/compaction.rs` — deferred compaction and its test
- `crates/cargo-berth/src/git/worktree.rs` — native worktree reader and its parity tests
- `crates/cargo-berth/tests/gate.rs` — trunk-deletion rows with `mutation.lock` held, and the multi-ref test with a separate trunk history

**Gotchas:** a test that proves the hook skips the lock holds `mutation.lock` with a 50 ms contention tolerance, so a hook that takes the lock fails the row.

**Ruled out:** a retry in the merge tool, and a longer hook time limit.

### Phase 46 — the Phase 44 claim fix holds on a copy of hana's real claim records  · status: done

#### As-built

A scratch copy of hana's cargo-berth records (`.git/cargo-berth`, `.git/refs/cargo-berth`, `.git/cargo-berth-worktree-id`) holds 512 stored ordering edges, 153 of them live. On that copy, a claim on `crates/hana/tests/assembly_face/frame_time_assembly/mod.rs` after all 14 current holders:

- The cargo-berth build before Phase 44 refuses it with `ordering_edge_limit_reached`, because it charges all 512 stored edges.
- The Phase 44 build accepts it. The copy then holds 526 stored and 167 live edges, and the limit charges 79 of 512.

The copies are deleted. No source changes.

**Gotchas:** an outstanding reservation cannot continue under either build, so a replay of a refused claim uses a new claim on the same path against the current holders.

### Phase 47 — mend leaves a path when a block binding can bring in its first name  · status: done

#### As-built

- The `inline_path_qualified_type` fix leaves a qualified path and writes no import when a binding in an enclosing block can bind the path's first segment. A block binding is a `use`, an item, a glob or a macro. Syntax cannot tell a module from a type or a fn there, so mend does not guess.
- `BlockBindings::collect` returns `Named` with the names that a block binds, or `Unknown` when a statement macro, an item macro, a glob or an attribute that is not built in can add a name. `BlockBindings::lookup` returns `BlockBinding::MayBind` or `Absent` for a first segment across the enclosing block scopes. A `macro_rules` definition binds only a macro name, and an `extern` block binds its declared names.
- `BUILT_IN_ATTRIBUTES` lists the attributes and derives that never add a name. An attribute that is not on the list counts as a possible macro.

**Files:**
- `crates/cargo-mend/src/fixes/inline_path_qualified_type/block_bindings.rs` — `BlockBindings`, `BlockBinding`, `BUILT_IN_ATTRIBUTES` and the attribute and macro unit table
- `crates/cargo-mend/src/fixes/inline_path_qualified_type/visitor.rs`, `scope.rs`, `process.rs`, `mod.rs` — block scopes and the leave-the-site check
- `crates/cargo-mend/tests/diagnostics/import_fixes.rs` — the hana fixture and the six expansion cases, through `rewrite_inline_path_fixture`

**Gotchas:** a fixture that builds a proc-macro crate takes over 1 s on the Mac; the attribute and derive macro cases live in the `BlockBindings` unit table instead.

### Phase 48 — the handler installs its theme through tui_pane  · status: done

#### As-built

- `tui_pane::install_theme_with_parser(appearance, builtins, source, parser)` builds the `ThemeRegistry` with the caller's parser, resolves the active theme, installs the `ThemeState` and returns a `ThemeInstallation { active: ActiveThemeOutcome, rejected: Vec<RejectedThemeFile> }`. It takes no remembered-appearance argument: it uses the appearance that the registry load observed.
- `tui_pane::install_theme` and `install_theme_with_parser` share the body `install_from_source`. The private `RememberedAppearancePolicy` enum selects `Use` for `install_theme` and `Ignore` for the parser install. The handler calls `install_theme_with_parser`. No copy of the registry build, resolve or install steps stays in either crate.
- `ActiveThemeOutcome::MissingName` names a configured theme that the registry lacks. The handler shows the same theme and the same notes as before, and its message text stays in `files.rs`.

**Files:**
- `crates/tui_pane/src/app_config/theme_install.rs` — `install_theme_with_parser`, `install_from_source`, the install types and their tests
- `crates/tui_pane/src/app_config/mod.rs`, `crates/tui_pane/src/lib.rs` — re-exports of the install function and types
- `crates/cargo-handler/src/theme/files.rs` — the handler install call and its theme notes

### Phase 49 — a tree-scope claim on a folder that does not exist yet holds that folder  · status: done

#### As-built

- `cargo-berth claim` records tree scopes for absent folders. The board shows the scopes even when the claim records a default answer.
- A claim with no new scope or answer exits nonzero with `scope_acquisition_refused`. A retry succeeds when the requested ordering is already recorded.
- `check --reservation <id>` adds every requested path to the named reservation, including paths a sibling reservation holds. A session without a run identity can select an active reservation in its worktree and save that selection.
- `claim` and `check` parse each argument as a `ReservationScopePath`. A bare path with spaces is valid if it exists. A new bare path with spaces requires an existing parent and no whitespace-separated part that names an existing path.
- `--path` accepts one literal path. Printed recovery commands use this flag for each path and preserve `argv[0]`.

**Files:**

- `crates/cargo-berth/src/verb/check.rs` and `crates/cargo-berth/src/verb/claim/acquisition.rs` decide and acquire scopes. `NamedClaimIntent` distinguishes scope acquisition from explicit answers.
- `crates/cargo-berth/src/session/reservation_command.rs` and `crates/cargo-berth/src/session/mod.rs` select and publish the session mapping.
- `crates/cargo-berth/src/scope/path_parser.rs`, `crates/cargo-berth/src/scope/mod.rs`, and `crates/cargo-berth/src/cli.rs` parse scope arguments.
- `crates/cargo-berth/src/coordination_identity.rs`, `crates/cargo-berth/src/output.rs`, and `crates/cargo-berth/src/verb/claim/recovery_command.rs` render recovery commands.
- `crates/cargo-berth/tests/answers.rs` and `crates/cargo-berth/tests/hooks.rs` cover acquisition, attribution, and recovery.

**Binds later work:** `edit_hook_authorization` selects the owner by declared scope. It reports the candidates when several reservations own the path and the session selects none of them. `locked_first_touch_selection` validates the selection under the lock.

**Gotchas:** A bare joined argument reports the existing part that caused refusal. The literal recovery flag accepts paths with such parts.

**Ruled out:** Using a sibling's scope to satisfy a named acquisition.

### Phase 50 — mend shortens a path beside a built-in attribute it does not list  · status: done

#### As-built

- `BUILT_IN_ATTRIBUTES.names` in `block_bindings.rs` is the full Rust Reference built-in attributes index, in one constant.
- `diagnostic::on_unimplemented` and `diagnostic::do_not_recommend` match on the full path. Every other multi-segment path gives `MayBind`.
- `meta_binding` checks the inner attribute of `#[unsafe(...)]`, for example `#[unsafe(no_mangle)]`.
- `derive` and `cfg_attr` keep their own checks.

**Files:**
- `crates/cargo-mend/src/fixes/inline_path_qualified_type/block_bindings.rs` — the full list, the `unsafe(...)` inner check, and the unit table `built_in_attributes_leave_the_first_path_segment_unbound`.
- `crates/cargo-mend/tests/diagnostics/import_fixes.rs` — `#[link(name = "c")]` on the `unsafe extern "C"` block of `BLOCK_BINDINGS_SOURCE`, the positive control.

**Ruled out:** a crate can rename an extern crate to `diagnostic` under `#![no_implicit_prelude]`. Mend still treats `diagnostic::*` as built-in. This case is unlikely for a single user, so it stays.

### Phase 51 — a release of merged work frees its board slot  · status: done

#### As-built

- A release of a reservation whose own work is on its target frees the slot. The first release and a resnapshot never move the protected tip onto a commit that recorded boundaries prove is another reservation's work.
- A reservation whose protected tip reaches its target releases itself in the reconciliation transaction, with no 24 h activity wait. The edit retry sees the release in the retained replay.
- Ownership uses the current journal: claim starts at the observed HEAD, checkpoints, protected tips and Git ancestry. There is no commit ownership record. Ambiguous ownership (two claims at one start, a mixed history) keeps the reservation protected.
- Pending work that a later live reservation holds does not keep an earlier reservation outstanding. A missing target never settles a partial landing.
- By ruling 3, an uncheckpointed commit outside the reservation's scope does not hold the slot once the protected tip is on the target.

**Files:**
- `crates/cargo-berth/src/reservation/phase_boundary.rs` — ownership boundaries from the journal and ancestry.
- `crates/cargo-berth/src/verb/release.rs` — first-release tip choice and the resnapshot guard.
- `crates/cargo-berth/src/reconcile.rs`, `crates/cargo-berth/src/reservation/evidence.rs` — self-release on an integrated tip and pending-work settlement.
- `crates/cargo-berth/tests/lifecycle.rs`, `crates/cargo-berth/tests/board.rs` — the `01a1e826` and `01a1e968` rows and the ownership rows.

**Binds later work:** Phase 51b owns the remaining interleaved-history cases. Never release a reservation on ambiguous ownership.

**Gotchas:** Declined as unlikely for one user: B rebases a commit that A already merged; A's next release can then retain B's original commit.

### Phase 51b — a release never takes another reservation's work in an interleaved history  · status: done

#### As-built

- A first release checks the commit range from the holder's observed claim HEAD to the candidate tip. A path in an earlier live reservation's scope, or pending work of an outstanding or kept checkpoint from the same checkout, makes the candidate ambiguous, and the reservation stays active.
- The foreign-commit check starts at the observed claim HEAD, also when the claim used `--head`. Direct release and reconciliation use the same selector. An import proof (`git/paths.rs`) admits a merged foreign commit only on a linear candidate with the correct merge-parent direction.
- A later claim proves ownership of a suffix only when it owns the suffix paths exclusively. A claim at the protected tip alone proves nothing.
- Kept work after a checkpoint is the typed `KeptWork` state (`reservation/lifecycle.rs`): a known tip, a plan hold transfer, or unknown. Fold format 9 rebuilds older replay checkpoints; legacy replay finds a hold transfer only from a `PlanShrink` claim with a `Reconciliation` release.
- A known kept tip gets its own Git ref before the release appends; a failed ref write aborts the append. Reconciliation deletes the ref after it sees the kept tip on its target.
- A plan hold transfer does not block the next phase checkpoint. Unknown kept work, or a missing kept object, blocks the same-checkout checkpoint.
- A full landing with a missing target still settles against `main` (baseline, `tests/board.rs:200`).

**Files:**
- `crates/cargo-berth/src/reservation/phase_boundary.rs` — first-checkpoint tip, same-checkout guard, suffix ownership.
- `crates/cargo-berth/src/reservation/lifecycle.rs`, `crates/cargo-berth/src/reservation/retention.rs` — `KeptWork` and its replay.
- `crates/cargo-berth/src/verb/release.rs`, `crates/cargo-berth/src/ledger/handle.rs`, `crates/cargo-berth/src/git/refs.rs` — kept-tip record and ref.
- `crates/cargo-berth/src/reconcile.rs` — kept-tip ref cleanup and the shared selector.
- `crates/cargo-berth/tests/lifecycle.rs`, `crates/cargo-berth/tests/hooks.rs`, `crates/cargo-berth/tests/gate.rs` — interleaved-history, hold-transfer, pruned-tip and gate-retry rows.

**Binds later work:** Never treat an absent object as excluded work. A kept-tip ref lives until its tip is on the target.

**Gotchas:** Gate fixtures run refusal, predecessor release, landing and retry in one repository; Nextest starts the fixture cache empty.

**Ruled out:** a checkpoint fallback when the kept tip is missing (it can include foreign work); declined as unlikely for one user: a branch switch with a `--no-ff` merge of the holder's commit, and shared rebases.

### Phase 51c — repository fixtures and kept releases leave no stale state  · status: done

#### As-built

- Repository fixtures never reuse a recorded gate result outside Nextest; a standalone run builds fresh observations.
- The other-checkout first-checkpoint guard checks the recorded checkpoint and the kept tip (identical tips once). A missing kept object still blocks the checkpoint.
- Compaction keeps a kept release while a live reservation has a different or unrecorded target. It drops one only when the kept ref is absent and Git proves the kept tip and any recorded checkpoint reached the release target (`ledger/history.rs`).
- The journal separates an open failure from a write or sync failure. A kept release whose append fails at open deletes its kept-tip ref, if the ref still points to the prepared tip. After a write or sync failure the ref stays, because replay can still accept the release.

**Files:**
- `crates/cargo-berth/src/reservation/phase_boundary.rs` — the other-checkout guard.
- `crates/cargo-berth/src/ledger/history.rs`, `crates/cargo-berth/src/ledger/compaction/` — kept-release retention.
- `crates/cargo-berth/src/ledger/handle.rs`, `crates/cargo-berth/src/ledger/journal/mod.rs`, `crates/cargo-berth/src/git/refs.rs` — append failure kinds and ref cleanup.
- `crates/cargo-berth/tests/lifecycle.rs`, `crates/cargo-berth/tests/gate.rs`, `crates/cargo-berth/tests/recorded_templates.rs` — the regression rows.

**Gotchas:** A kept ref with no recorded release only keeps a commit alive; deleting a ref whose release replay can accept strands the release.

**Ruled out:** declined as unlikely for one user: a fetch that rewrites the upstream while compaction runs.

### Phase 52 — a Mac handler sees each config change at once, also under load  · status: done

#### As-built

- On macOS, `config_watch/macos.rs` watches the config file through kqueue directly (`kqueue` 1.2.1, a macOS-only handler dependency). It registers the new inode before it reads a replacement. The workspace `notify` features do not change, so cargo-port keeps its notify backend.
- A symlink entry keeps its directory watches when the target is missing. The file watch re-arms when the target returns.
- `config_watch/word_highlight_updates.rs` keeps the parser and the delivery channel. On drop it closes a stop socket that wakes kqueue, then joins the reader.
- The native watcher tests in `render/word_click_tests.rs` run by default on macOS: 16 atomic replacements, symlink target replacements, a target moved aside and restored, and a moved config directory. The slowest takes 0.058 s.
- Main failed only for a symlink target outside the watched directory. The plain path passed 192 stressed replacements.
- Cost: idle Mac handler CPU rose by a median of 0.00476 percentage points over three pairs (range +0.00237 to +0.00793).

**Files:**
- `Cargo.toml`, `Cargo.lock`, `crates/cargo-handler/Cargo.toml` — the kqueue dependency
- `crates/cargo-handler/src/config_watch/mod.rs`, `macos.rs` (new), `word_highlight_updates.rs` (was `config_watch.rs`)
- `crates/cargo-handler/src/render/word_click_tests.rs`

**Ruled out:** two replacements that revert the file before the reader runs publish no change. The final contents are correct.

### Phase 53 — cargo-berth hooks stop rewriting the whole replay checkpoint  · status: done

#### As-built

- A replay refreshes the checkpoint after the 256 KiB or 256 record interval only when `WriteBudget` admits it: at most `REPLAY_CHECKPOINT_MAXIMUM_WRITE_RATIO` (8) checkpoint bytes per journal byte appended since the checkpoint. A replay from byte 0 has no limit.
- One writer publishes: it takes `try_lock` on the journal, and `publication_decision` writes only over the header the replay read, or over none. A failed write never fails the replay. Tests count writes through the `write_temporary` field.
- `Ledger::maintain_compaction` runs at most one check per 60 s under the `history-compaction-checked` lock. It removes abandoned temporary files, then compacts. A history plan that removes nothing waits 15 min or a threshold of journal growth. Automatic compaction gives up when the mutation lock or the original journal lock is held.
- Cleanup removes `journal.ndjson.compact.tmp.<uuid>` with its `.checkpoint` and `.checkpoint.<uuid>.tmp` sidecars, and `replay-checkpoint.json.<uuid>.tmp`, after 24 h when no writer holds the owner lock.
- Mac hook cycle at Hana size (79 calls): mean CPU 2144 ms against 2548 ms; checkpoint bytes written 43 MB against 842 MB.

**Files:**
- `crates/cargo-berth/src/ledger/replay_checkpoint.rs` — checkpoint format, write budget, publication
- `crates/cargo-berth/src/ledger/constants.rs` — intervals, write ratio, maintenance times
- `crates/cargo-berth/src/ledger/compaction/` — `journal_compaction.rs`, `superseded_extents.rs`, `maintenance.rs` (check, history retry, cleanup), `fixtures.rs`

**Binds later work:** a format change bumps `FOLD_FORMAT_VERSION`; compaction writes its checkpoint through `ReplayCheckpoint::store_for_journal_file`.

**Gotchas:** the ratio 8 is calibrated against a full rewrite of about 2 s CPU; a cheaper checkpoint needs a new measure. The Hana journal stays about 240 MB: it has no superseded bytes, and dependencies keep every reservation.

**Ruled out:** an append-only checkpoint; a ratio of 128.

### Phase 54 — mend adds no import that hides a name a glob import brings in  · status: done

#### As-built

- `prefer_module_import` adds no module import that hides a name a glob in the same scope brings in. In a scope with a glob, a new binding of `name` collides only when the file uses `name` outside the paths the fix rewrites, macro bodies included. Mend then leaves the path as written, and the hana `use super::*;` test files keep `fold::fold_faces()` compiling.
- `ModuleImports::collides(offset, name, absolute_module, proposal, rewritten_paths: &RewrittenPaths<'_>)` checks in order: a binding of another target collides; `ScopeGlobs::Absent` does not; an ungated binding of the same target does not; else `RewrittenPaths::name_use(name)` collides on `Present` or `Unparseable`. `ModuleImports::scope_globs` gives `ScopeGlobs { Absent, Unlisted }` to `collides` and `move_import`.
- `drop_colliding_candidates` excludes, for each `absolute_module`, every `use` item span of that module and each inline call's `prefix_start..leaf_start`. The leaf and its turbofish stay in the check. An `ImportTarget::ParentModule` candidate adds no `use`, so it skips `collides`.
- `NamingTokens<'a>` (`From<&str>`) lexes a file once on the first `word_use(&self, excluded: &[Range<usize>], word) -> IdentifierUse`. A token that overlaps an excluded range does not count. A bracket group is a doc body only after `#` or `#!`. `owner_edit::edit_region` and `parent_boundary::locally_used_exports` keep one `NamingTokens` for each loop.
- `inline_path_qualified_type` counts a `PascalCase` path start in a macro body (`GatedInlinePaths::visit_macro`, `record_macro_footprint`) and the second segment of a `self::` path in `bare_type_names`. An identifier after `::` or `.` in a macro body does not count.
- Mac suite: 1059 of 1059.

**Files:**
- `crates/cargo-mend/src/fixes/imports/module_imports.rs` — `collides`, `RewrittenPaths`, `ScopeGlobs`, `scope_globs` and their unit tests; `imports/mod.rs` re-exports `RewrittenPaths`
- `crates/cargo-mend/src/fixes/prefer_module_import/scan.rs` — `drop_colliding_candidates` and the rewritten ranges
- `crates/cargo-mend/src/fixes/facade_redirect/source_text.rs`, `mod.rs` — `NamingTokens`, `NamingToken`, `NamingText`, `WordNeedles`, `GroupOpener`
- `crates/cargo-mend/src/fixes/inline_path_qualified_type/visitor.rs`, `scan.rs` — the macro-body and `self::` footprint and its tests
- `crates/cargo-mend/src/fixes/subtree_reexport/owner_edit.rs`, `crates/cargo-mend/src/fixes/pub_use_fixes/parent_boundary.rs` — one `NamingTokens` for each loop
- `crates/cargo-mend/tests/diagnostics/prefer_module_import.rs` — the glob `fold`, turbofish, `RewriteAt`, parent and bevy-style fixture tests

**Gotchas:** a file-local token scan cannot see a `macro_rules!` from another file that expands to the hidden name; the `cargo check` rollback catches that case. The glob check uses `ImportCondition::Always`, so a gated glob and a gated import that do not overlap still collide.

**Ruled out:** "any glob blocks the import" — it dropped the finding in 1032 of 2344 hana files; a whole-file word scan for the `inline_path_qualified_type` footprint — it blocks `crate::a::Foo::new()` beside an inline `crate::a::Foo`.

### Phase 55 — a cargo-berth hold answer names only paths in the holder's scope  · status: done

#### As-built

- No cargo-berth change. cargo-berth's edit check matches a foreign holder by its merge extent (`Reservation::protection_in_worktree`, `reservation/record.rs`). That extent held no coverage path.
- The fault is in the mac_test write-back filter under `~/.claude`. `scripts/lib/berth_board.py` reads only the declared `scopes` and drops the merge extent. `scripts/mac_test/fix_return.py` `hold_filter` then matched the holder's declared `tree:crates/cargo-style` against the coverage files.
- A read-only probe reproduced the exact message. With the recorded merge scopes, the filter kept all four files.
- Routed to the showrunner on 2026-11-25 for the `~/.claude` owner: read the board's merge extent, match foreign holders by it, and add a regression in `scripts/mac_test/test_fix_return.py`.

**Binds later work:** A tool that reads `cargo-berth board` matches a foreign holder by its merge extent, not by its declared scopes.

### Phase 56 — a cargo-berth hook call no longer decodes the whole replay checkpoint  · status: done

#### As-built

- `RetainedReservationSet::apply_evidence` omits new `target_proof_commits` when it revalidates a released reservation with `ProtectedTipAncestor` evidence. It retains earlier proofs, rewritten witness proofs, and proofs for outstanding reservations.
- `Reservation::record_widen_authorization` stores identical `ExistingAnswersCoverEveryOverlap` bindings once. It keeps bindings for each distinct scope revision.
- `AnswerRecord` stores `worktree` and `Vec<OverlapCoverage>` for edit checks. The coverage rule matches shared scope or an exact scope revision. The coordination event keeps each full `ConflictAuthorization`.
- `FOLD_FORMAT_VERSION` is 4. The reader checks the header before decoding the full `JournalReplay`. A version-3 header causes replay from byte 0.
- On the same Mac release sample, the checkpoint shrank from 40.3 MB to 27.3 MB. Median gate CPU fell from 286 ms to 168 ms. Median CPU for an unreserved edit fell from 5,933 ms to 5,092 ms.
- At ratio 8, the 79-call release cycle used 199 ms mean CPU per call and wrote 28.7 MB of checkpoints. The baseline used 276 ms and wrote 43.4 MB.

**Files:**
- `crates/cargo-berth/src/answer/conflict_authorization.rs` and `crates/cargo-berth/src/answer/mod.rs` — overlap coverage rules and types
- `crates/cargo-berth/src/ledger/constants.rs` — format version and write ratio
- `crates/cargo-berth/src/ledger/replay_checkpoint.rs` — version-3 migration test
- `crates/cargo-berth/src/reconcile.rs` — cross-target proof tests
- `crates/cargo-berth/src/reservation/record.rs` — widen bindings
- `crates/cargo-berth/src/reservation/retention.rs` — proof retention and answer records

**Binds later work** — A format change bumps `FOLD_FORMAT_VERSION` and preserves edit authorization and full coordination events. Cross-target readiness uses the released tip and earlier proof commits.

**Gotchas** — Released tip proof retention assumes stable ancestry. Git replace refs can change ancestry. The measured edit runs reconciliation and decodes the checkpoint five times.

### Phase 56b — a cargo-berth hook call decodes the replay checkpoint once  · status: done

#### As-built

- `Ledger::for_edit_check` retains one `JournalReplay` across the decision, reconciliation, retry, first-touch acquisition, default answer, and refusal audit.
- The ledger advances the replay over complete tail records. Before a write, it validates the generation and session mapping under the mutation lock.
- `JournalReplaySource` keeps the source file open while the replay can be reused. The ledger reloads after replacement or shortening.
- Tests check one decode through `pre_tool_use::execute`, the reload after compaction, and the first-touch, already-held, and refusal answers.
- Mac release median CPU for the unreserved edit fell from 5,381.7 to 4,703.1 ms. Decodes fell from five to one. Reads fell from 378.9 to 267.4 MB.
- Mac release median gate CPU fell from 185.4 to 173.7 ms. The gate decodes the checkpoint once.

**Files:**
- `crates/cargo-berth/src/ledger/handle.rs` — retains, refreshes, and validates the replay.
- `crates/cargo-berth/src/ledger/journal.rs` — compares journal file identities and advances the tail.
- `crates/cargo-berth/src/ledger/mod.rs` — exposes the decode counter to tests.
- `crates/cargo-berth/src/ledger/replay_checkpoint.rs` — returns the replay with its source file.
- `crates/cargo-berth/src/reconcile.rs` — uses the edit check's ledger.
- `crates/cargo-berth/src/verb/check.rs` — shares the ledger and tests hook answers.
- `crates/cargo-berth/src/verb/claim/acquisition.rs` — reuses the ledger for first-touch and default answers.
- `crates/cargo-berth/src/verb/refusal.rs` — uses the supplied ledger for the refusal audit.

**Binds later work:** The unreserved-edit performance work owns the profile and lazy decode. Version 4 still has one header line and one replay line.

**Gotchas:** Journal replacement can require a second decode. The checkpoint reader releases its lock before it returns the source file. The answer fixture calls `execute_at` directly. Its child clears the launcher's session and run identity.

### Phase 56c — a cargo-berth edit check of an unreserved file costs under about 0.5 s  · status: done

#### As-built

- Cause of the 4.5 s edit: a compaction attempt that removed nothing rescanned the 240 MB journal every 15 minutes.
- A no-progress compaction now saves its result with the journal identity and retention facts. The 15-minute retry is removed. The 16 MiB growth threshold stays.
- A small append that keeps the same retention roots reuses the saved result. The reuse check reads only the tail. A new candidate or a changed final-record protection permits a fresh plan.
- The edit and ref hooks defer due compaction to the next ordinary ledger mutation.
- Checkpoint format version 5 stores five parts: core, reservations, incursion incidents, coordination events and maintenance. The header records all five lengths. A version-4 checkpoint rebuilds from byte 0.
- The gate and reservation selection decode only the core and reservations, through `ReservationFacts`, which has no incident query. Edit preparation reads incidents. A transaction loads the other parts from the same open checkpoint.
- Mac release, median of 3: the unreserved edit fell from 4,513.0 to 474.4 ms CPU. The gate fell from 176.7 to 77.8 ms. A check 16 minutes after a no-progress compaction fell from 3,685.7 to 466.2 ms.

**Files:**
- `crates/cargo-berth/src/ledger/replay_checkpoint.rs` — version 5 parts and partial reads.
- `crates/cargo-berth/src/ledger/compaction/maintenance.rs` — saved no-progress result and its reuse check.
- `crates/cargo-berth/src/ledger/compaction/journal_compaction.rs` — records the scanned journal identity and retention facts.
- `crates/cargo-berth/src/ledger/history.rs` — retention tests for the schedule, the full plan and the tail.
- `crates/cargo-berth/src/ledger/handle.rs` — compaction deferral in the hooks and the partial edit replay.
- `crates/cargo-berth/src/reservation/retention.rs` — `ReservationFacts` and the incident split.
- `crates/cargo-berth/src/gate/reference_transaction.rs`, `crates/cargo-berth/src/session/reservation_command.rs` — reservation-only readers.
- `crates/cargo-berth/src/reconcile.rs` — borrows the replayed reservations when no rewrite changes them.
- `crates/cargo-berth/src/verb/check.rs` — edit hook tests.

**Binds later work:** Phase 56d owns the rest of the edit cost. In pass 2, reconciliation used about 320 ms: part decodes about 156 ms, `observe_repository_facts` about 99 ms, `PreparedReconciliationAppend::prepare` about 37 ms.

**Gotchas:** The first ordinary check after a hook-deferred compaction pays the compaction once (3.6 s on the sample). An edit can still cross the superseded-byte threshold and need a full compaction.

### Phase 56d — a cargo-berth edit check of an unreserved file asks Git about the edited path only  · status: done

#### As-built

- The edit hook first observes only the edited path in each foreign worktree. Git status runs with that one pathspec.
- It falls back to full observation for overlap, uncertain identity or scope, a pending rewrite, a possible cover, exact-revision overlap answers, and non-ASCII paths in a case-insensitive repository.
- It also falls back when the unreleased holder count reaches the reservation limit. A checkpointed holder with an empty recorded extent still counts.
- ASCII paths in a case-insensitive repository use `:(top,literal,icase)`. Accepted risk: a non-ASCII foreign name that folds to ASCII (Kelvin sign, long s).
- A scoped observation never settles a holder. Only a successful scoped observation constructs `DisjointEditProof`. The next full reconciliation auto-releases integrated holders, with no new notice.
- The first `decide` reads only `ReservationFacts`. `DeferredReplay` loads incidents and coordination when the replay completes.
- Mac release, default Git setting, median of 3 alternating pairs: the unreserved edit fell from 565.3 to 317.2 ms CPU. On the seeded sample (41 worktrees, 123 reservations) the gate fell from 100.8 to 92.8 ms.

**Files:**
- `crates/cargo-berth/src/reconcile.rs` — `observe_edit_path` and `DisjointEditProof`.
- `crates/cargo-berth/src/git/snapshot.rs`, `crates/cargo-berth/src/git/read.rs` — one status reader for full and path-limited status.
- `crates/cargo-berth/src/verb/claim/acquisition.rs` — scoped first-touch acquisition, its fallbacks and the capacity bound.
- `crates/cargo-berth/src/reservation/retention.rs` — `ReservationFacts` conflict queries and the unreleased holder count.
- `crates/cargo-berth/src/ledger/replay_checkpoint.rs`, `crates/cargo-berth/src/ledger/handle.rs` — `DeferredReplay`.
- `crates/cargo-berth/src/verb/check.rs` — edit hook tests: dirty path, ASCII case, non-ASCII fallback, deferred settlement, capacity, exact answers.

**Binds later work:** Phase 56e owns the rest of the edit cost. One reconciliation path stays. A path-limited observation never settles a holder, and the allow or refuse answer equals the full-status answer.

**Gotchas:** Nextest flagged a process leak in the unchanged gate test `rewrite_marker_progress_preserves_completed_subjects_across_stale_preflights`. Review found no cause in Phase 56d.

### Phase 56e — a cargo-berth edit check and the gate read only live reservations  · status: done

#### As-built

- Replay checkpoint format 6 has seven parts: core, live reservations and answers, settled reservations, incidents, ordering, other coordination and maintenance. A version 5 file, or a version 6 file without `claim_ids`, rebuilds through normal publication.
- The core holds the required `claim_ids` in claim order. Each claim id is stored once. Ordering records take the next core id, and a missing or unused id is refused.
- The edit check and the gate decode only the core and the live part, also with a claim in the journal tail. A tail claim that reuses a checkpoint id goes to complete replay, which refuses it with `DuplicateClaim`.
- The scoped append reads no incidents or maintenance. The scoped validator gets `LiveReservationFacts`, which has only live queries. Planned settlements go to the complete transaction.
- Only the checkpoint decoder builds `CheckpointReservationParts`. It owns the live, settled and incident parts of one checkpoint. Completion consumes it, then replays the tail.
- Trust assumption: a decoded checkpoint holds every settled reservation and incident. A corrupted checkpoint file is out of scope.
- Mac release, seeded sample (41 worktrees, 123 reservations), median of 3 alternating pairs:
  - At load about 18: scoped edit 208.2 → 117.8 ms CPU, gate 76.1 → 37.5 ms. The full edit rose 444.4 → 477.5 ms.
  - At load 21.9–24.2: scoped edit 307.3 → 205.9 ms, gate with a tail claim 105.0 → 59.6 ms.
- Part sizes on that sample: live 3.9 MB, settled 8.3 MB, incidents 7.9 MB, ordering 5.1 MB, other coordination 2.0 MB.

**Files:**
- `crates/cargo-berth/src/ledger/replay_checkpoint.rs` — format 6 parts, `claim_ids`, `CheckpointReservationParts`, the gate and migration tests.
- `crates/cargo-berth/src/ledger/journal/checkpoint_coordination.rs` — ordering records without claim ids, and their restore from the core ids. `ledger/journal.rs` moved to `ledger/journal/mod.rs`.
- `crates/cargo-berth/src/ledger/handle.rs` — the scoped append and the deferred replay.
- `crates/cargo-berth/src/reservation/retention.rs` — `LiveReservationFacts` and its tail fold.
- `crates/cargo-berth/src/verb/claim/acquisition.rs` — the scoped validator on live facts.
- `crates/cargo-berth/src/edge/graph.rs` — the edge graph from the split coordination parts.

**Binds later work:** A query that needs settled reservations or incidents uses complete replay. Never add a settled query to `LiveReservationFacts`. A new checkpoint fact goes into one part only.

**Gotchas:** The full edit costs about 33 ms more, because it rebuilds the reservation and coordination vectors from the parts. Nextest marked `foreign_active_reservation_cannot_checkpoint_the_invoking_head` leaky in the final suite.

### Phase 57 — mend --fix names each fix it applies  · status: done

#### As-built

- After the count notice, `mend --fix` prints one detail line per applied fix: the path, the line, the finding kind, and the short text before and after. A snippet is 80 bytes or less (`reporting/constants.rs`); a snippet with control characters or backticks is left out.
- `reporting/outcome.rs` stores the finding location and the edit text. Each detail pairs a location with the edit made in that same file, so a facade fix shows the caller rewrite, the facade deletion and the visibility change on their own lines.
- `fixes/imports/chain_edits.rs` (new) maps each edit of a re-export chain to the original source. A chain reports only the final edits written to disk.
- `fixes/runner/apply.rs` publishes details after validation. `chain.rs` keeps them across chain steps and drops them for restored proposals.
- Import fixes, annotation rewrites and `pub use` fixes record their finding location. The count notice keeps its format. A run with no applied fix prints no detail line.
- `tests/diagnostics/import_fixes.rs` checks two fixes in two files, one line each. `pub_use_fixes.rs` checks the facade details and the chain deletion.

**Files:**
- `crates/cargo-mend/src/reporting/` — `outcome.rs`, `constants.rs`, `mod.rs`; `src/main.rs`
- `crates/cargo-mend/src/fixes/runner/` — `apply.rs`, `chain.rs`, `combine.rs`, `notices.rs`, `session_snapshot.rs`
- `crates/cargo-mend/src/fixes/imports/` — `chain_edits.rs` (new), `import_scan.rs`, `scan.rs`, `module_imports.rs`, `mod.rs`
- The fix scanners that record locations: `facade_redirect/`, `imports_at_top/`, `inline_path_qualified_type/process.rs`, `prefer_module_import/`, `pub_use_fixes/`, `subtree_reexport/`, `field_visibility.rs`, `narrow_pub_crate.rs`, `restricted_annotation.rs`, `unused_pub.rs`
- `crates/cargo-mend/tests/diagnostics/` — `import_fixes.rs`, `pub_use_fixes.rs`, `pub_use_outside_subtree_fixes.rs`

### Phase 58 — mend keeps its findings in blocks with assert and other macros that bind no name  · status: done

#### As-built

- `inline_path_qualified_type/macro_bindings.rs` lists each standard macro that binds no name once, with its allowed crate roots (`assert*`, `debug_assert*`, `panic`, `unreachable`, `todo`, `print*`, `eprint*`, `format`, `write*`, `vec`, `matches`, and the `log` and `tracing` macros). A block with only these macros keeps its bindings `Known` (`block_bindings.rs`). Any other macro keeps `Unknown`.
- `macro_targets.rs` resolves a name in a macro body through explicit imports, globs, extern crates, and the crate root of the target that owns the file. The name blocks the new import only when it resolves to another item.
- A declaration whose attributes are all built-in inert attributes (`doc`, `derive`, `allow`, `must_use`, `repr` and similar) keeps its known name. An attribute macro or `cfg` makes it unknown.
- `process.rs` checks item names in the module that gets the import, so an inline test module with its own `Widget` gets no second `Widget` import.
- Fixtures in `scan.rs` cover each case. The Phase 47 positive control and the Phase 54 glob tests stay.

**Files:**
- `crates/cargo-mend/src/fixes/inline_path_qualified_type/macro_bindings.rs`, `macro_targets.rs` (new), `block_bindings.rs`, `process.rs`, `scan.rs`, `scope.rs`, `visitor.rs`, `mod.rs`
- `crates/cargo-mend/src/rust_syntax/module_map.rs`

**Ruled out:** a PascalCase name captured by a format string, and a user `assert!` macro defined in another file. Both are unlikely for a single user, so they stay.

### Phase 59 — mend finds rustc after its toolchain folder moves  · status: done

#### As-built

- `build.rs` queries Cargo's `RUSTC` once. The result sets `MEND_BUILD_SYSROOT`, the native link search path, and both rpaths.
- Cargo reruns the script if the recorded `bin/rustc` disappears or has a newer timestamp. It also watches `RUSTC`, `RUSTUP_HOME`, and `RUSTUP_TOOLCHAIN`.
- The build fails if the sysroot query fails. Cargo's `HOST` supplies the host triple for the rustlib rpath.
- `DriverCompiler::for_build` runs `bin/rustc` from the recorded sysroot.

**Files:**
- `crates/cargo-mend/build.rs` — watches toolchain inputs and records the build sysroot.
- `crates/cargo-mend/tests/moved_toolchain.rs` — moves a fake toolchain and checks the watch, sysroot, link search path, and both rpaths.

**Gotchas:** A same-version switch can keep the old build output while the old compiler remains. Mend uses the compiler that matches its linked libraries.

**Ruled out:** Two Cargo builds in the regression test exceed the one-second test limit.

### Phase 60 — a cargo-berth claim retry reports a publication only after it is durable  · status: done

#### As-built

- `ledger/publication.rs` holds the shared durable publication: write and sync a temporary file, replace the destination, then sync the directory.
- The held-path check (`HeldCheckAcquisition::publish`, called from `verb/check.rs`) republishes the coordination-run marker and any required session index before it reports `published`.
- A failed write or sync reports `unavailable` with its diagnostic.
- A `PlanShrink` hold under a harness session reports `left_unmapped`. With no harness session, it reports `published`, because no entry is needed.
- The fast check path takes no ledger mutation lock. `HeldCheckAcquisition` keeps its committed acquisition in a box for Clippy's large-variant lint.
- `docs/cargo-berth/generated/output-contract.json` and the as-built pages `check-under-load.md`, `json-contract.md`, `phase-reservations.md` and `worktree-coordination.md` describe the new behavior.

**Files:**
- `crates/cargo-berth/src/ledger/publication.rs`, `ledger/mod.rs`, `ledger/worktree_context.rs` — durable publication.
- `crates/cargo-berth/src/session/mod.rs` — session index publication and the `left_unmapped` report.
- `crates/cargo-berth/src/verb/check.rs`, `verb/claim/acquisition.rs`, `output.rs` — the held-path publication.

**Ruled out:** a lock-free check can restore the marker while a concurrent release removes the last reservation. The locked path publishes the marker outside the lock too. It is unlikely for a single user, so it stays.

### Phase 61 — no cargo-berth test folder goes into /dev/shm  · status: done

#### As-built

- `crates/cargo-berth/tests/check-test-scratch.sh` has no /dev/shm selection. The scratch parent is the run's own target tmp folder, `${profile%/*}/tmp/cargo-berth-templates/private`. `CARGO_BERTH_TEST_SCRATCH_PARENT` stays as the override.
- `tests/temporary_directories.rs` has no `memory-full` mode and no `shared_shell_scripts_restore_across_filesystems`. The cross-filesystem copy code stays, because the override can name another filesystem.
- `scratch_wrapper_names_leaks_and_preserves_clean_panics` checks the default parent with no override in the `tmp` case, and a distinct override in the other cases. It takes under 0.5 s.
- `git grep -n /dev/shm -- crates/cargo-berth docs/cargo-berth` finds nothing. The shared fixture cache location did not change.

**Files:**
- `crates/cargo-berth/tests/check-test-scratch.sh`
- `crates/cargo-berth/tests/temporary_directories.rs`

### Phase 62 — mend adds no import through a macro import that has the crate's name  · status: done

#### As-built

- `selection/metadata.rs` keeps each package's dependency names and aliases from the Cargo metadata (`PackageMetadata::dependency_names`).
- `inline_path_qualified_type/scan.rs` gives those names to the resolver. `scope.rs` checks whether a named import exists in the module.
- `absolutize_import_path` (`process.rs`) marks a path as ambiguous when a module import has a known crate name as its last segment. The fix leaves an ambiguous path unchanged.
- With `use anyhow::anyhow;`, `anyhow::Error` stays as it is. With `use std::fmt;`, `fmt::Display` still becomes `std::fmt::Display`.
- The fixture `macro_import_does_not_redirect_a_crate_path` in `tests/diagnostics/inline_path_fixes.rs` covers the crate's macro, a local macro with the same name, and the `fmt::Display` control. It failed before the fix and takes about 0.2 s.

**Files:**
- `crates/cargo-mend/src/selection/metadata.rs` — dependency names.
- `crates/cargo-mend/src/fixes/inline_path_qualified_type/process.rs`, `scan.rs`, `scope.rs` — the ambiguity check.
- `crates/cargo-mend/tests/diagnostics/inline_path_fixes.rs` — the regression fixture.

**Ruled out:** the package's own lib name is not in the crate names, and Cargo metadata can omit a dependency's custom lib name. A path through such a name can still get a bad import, and mend then rolls back its fixes. It is unlikely for a single user, so it stays.

### Phase 63 — a cargo-berth reservation move is a journalled rebind with a receipt  · status: done

#### As-built

- Session selections, clears, delegations and rebinds are journal facts (`ledger/journal/mod.rs`, `ledger/history.rs`). The session index is derived from them and records the journal position it holds.
- `session/mod.rs` replays the journal into the index. Index recovery keeps every valid entry: one bad entry drops no other entry, and a legacy index-only selection stays.
- `session/rebind.rs` (new) holds the three new verbs: `identity delegate-phase`, `identity rebind` and `identity rebind-receipt`. A receipt is committed, superseded or uncommitted.
- `ledger/handle.rs` applies a rebind under the ledger lock. It checks authority, lifecycle, checkout and scopes. A run ID or a name suffix alone gives no authority. Different arguments for one operation ID fail.
- Selection and clear retries after a failed index replacement repair the index and append no second record (`verb/claim/acquisition.rs`).
- `ledger/compaction/journal_compaction.rs` keeps the records that hold each current selection and each receipt.
- Known limit: after a failed index replacement, the check fast path for a peer-owned reservation can republish the stale index. It needs an index write failure plus a reselect of a peer-owned reservation.
- Tests: `tests/support/session_rebind.rs` (new), `tests/answers.rs`, `tests/parallel_phases.rs`, `tests/overlap.rs`.

**Files:**
- `crates/cargo-berth/src/session/` — `mod.rs`, `rebind.rs` (new)
- `crates/cargo-berth/src/ledger/` — `handle.rs`, `history.rs`, `mod.rs`, `record_size.rs`, `ordering_repair.rs`, `journal/mod.rs`, `journal/checkpoint_coordination.rs`, `compaction/journal_compaction.rs`
- `crates/cargo-berth/src/` — `cli.rs`, `output.rs`, `board/answers.rs`, `edge/declaration.rs`, `edge/graph.rs`, `reservation/retention.rs`, `verb/check.rs`, `verb/claim/acquisition.rs`, `verb/claim/authorization.rs`
- `docs/cargo-berth/as-built/` — `json-contract.md`, `parallel-phases.md`, `phase-reservations.md`, `worktree-coordination.md`; `docs/cargo-berth/generated/output-contract.json`


### Phase 64 — cargo-liner builds on Rust 1.100.1  · status: done

#### As-built

- `rust-toolchain.toml` and `.github/workflows/ci.yml` pin Rust 1.100.1.
- cargo-mend uses the rustc 1.100.1 compiler API. `compiler/visibility/import.rs` (new) keeps the warning spans of a grouped import and each glob in it, so a grouped `pub use child::{*};` still gives `wildcard_parent_pub_use` on the `pub use` line.
- `fixture_cache_root` (`cargo-berth-test-support/src/repository_template.rs`) finds `target/tmp` for both Cargo 1.100 test binary layouts.
- tui_pane: the public `NoToastAction` is removed. Apps use `std::convert::Infallible` as their `ToastAction`. `NoProbe` is a unit struct. The CHANGELOG marks this as a breaking change.
- Clippy fixes in cargo-mend, tui_pane, cargo-tile, cargo-handler, cargo-port and cargo-berth. No allow or expect line is added.
- Test edits keep their assertions: 3 for the new compiler API and Cargo output paths, 15 for lint, and the cargo-mend fresh-cache fixture (`tests/diagnostics/rendering.rs`), which reads `.rmeta` paths from Cargo's artifact JSON.
- Commits: c90841b67 (early cargo-mend commit for item 673), 3d0048d45 (checkpoint).

**Files:**
- `crates/cargo-mend/` — `compiler/` (visibility, facade, exposure, persistence, build), `fixes/`, `rust_syntax/module_map.rs`, `tests/cli_smoke.rs`, `tests/diagnostics/allowances.rs`, `tests/diagnostics/rendering.rs`
- `crates/tui_pane/` — `app_context.rs`, `runner/app.rs`, `lib.rs`, `CHANGELOG.md`, callers and tests
- `crates/cargo-berth-test-support/src/repository_template.rs`; clippy fixes in `crates/cargo-tile/`, `crates/cargo-handler/`, `crates/cargo-port/`, `crates/cargo-berth/`
- `rust-toolchain.toml`, `.github/workflows/ci.yml`, `Cargo.lock`, `docs/tui_pane/as-built/app-template.md`

### Phase 65 — natedev cargo-mend reports the same findings as CI mend  · status: done

#### As-built

- No cargo-mend change. The showrunner closed the phase at 2026-11-30 03:56 EST.
- bevy_brp case (hana tree b44d1d198e): the natedev "No findings" run was `verify.sh lint` with `--fix`. Mend fixed its lint copy, rescanned the copy and printed "No findings" (correct for the copy).
- verify.sh's return step (`mac_test/fix_return.py`) withheld `crates/hana_conduit/tests/rig/rig_look.rs`, held by reservation 01a1fa52 (spacetime-praxis), printed "not written", and returned success. So the tree kept the 3 prefer-module-import findings under a pass.
- That exit 0 is the tested design (`test_verify_lint_berth_copy.py` `test_foreign_fix_is_reported_and_not_written`). The showrunner routed the change to the builds team; it needs nate's word.
- Stale target state is ruled out: mend accepts a saved report only when build, schema and config match, and `mend-analyzing` holds progress markers only.
- Clean-target run of the installed natedev mend (9254b3a31) on b44d1d198e: `` summary: 3 mend warnings - 3 fixable with `cargo mend --fix` ``, all at `rig_look.rs:59-61`.
- CI case (c0e7beaa67): not reproduced separately before the close.

### Phase 66 — cargo-mend checks each tree with the tree's own rustc  · status: done

#### As-built

- `cargo mend` reads the tree's rustc release with one `rustc -vV` call on PATH (the rustup pin applies; `RUSTC` is not read), before any other work (`src/toolchain_dispatch.rs`, `src/rustc_release.rs`).
- A different release runs `cargo-mend-<release>` from the folder of `current_exe` with the same arguments (exec on Unix). An environment marker stops a second dispatch. Driver and wrapper modes never dispatch.
- A missing `cargo-mend-<release>` runs as before with the build rustc, with the same exit code and findings, and prints one stderr notice with the install command. This keeps the Phase 2l behavior (showrunner 2026-11-30 00:39 EST).
- `build.rs` records `MEND_BUILD_RUSTC_RELEASE`; `--build-info` shows it.
- Install: `cargo-mend` and `cargo-mend-1.100.1` from main; `cargo-mend-1.99.1` from 45362603b (the 1.100.1 source does not build on 1.99.1). README gives the steps.
- Test edit: the `tests/moved_toolchain.rs` rustc shim also answers `-vV`; every assertion stays. The Phase 2l smoke tests are unchanged.
- Commit: 719034e81 (checkpoint), merged to main as c4ad061ac.

**Files:** `crates/cargo-mend/` — `build.rs`, `src/main.rs`, `src/toolchain_dispatch.rs` (new), `src/rustc_release.rs` (new), `src/constants.rs`, `src/compiler/constants.rs`, `tests/moved_toolchain.rs`, `README.md`, `CHANGELOG.md`

### Phase 67 — the cargo-berth tests named slow in the sync runs take under 1 s at normal load  · status: done

#### Work Order

**Goal:** each cargo-berth test named below takes under 1 s at normal load (Mac start load under 12, natedev under 32). Source: cargo-liner (showrunner) 2026-11-30 05:57 EST: "Measure each at normal load ... Fix each test over 1 s at that load; report the rest as load only."

**Facts:**
1. The sync runs named 24 cargo-berth tests over 5 s (51b 2, 58 7, 52 18, 57 8). Those runs started at Mac load 86, 42, 40 and 69, so none of them is valid for the rule.
2. The sync 62 full workspace suite started at Mac load 5.23 (valid). In it, 21 of the 24 took 1.0-3.3 s, and 223 tests in all took 1 s or more (most of them cargo-berth).
3. History (tile Phases 68 and 68b, memory attempts-68-berth-mac-test-time): the cost is Git and hook process starts plus contention. macOS already gives each cargo-berth test 3 slots. Alone on the Mac, most of these tests took 0.4-1.2 s. 68b moved setup into recorded templates and was dropped after review: a template ran the board settlement that the witness test checks.
4. A real-rebase test keeps its real Git work (showrunner 2026-11-13).

**Named tests:**
- `cargo-berth::board a_deferred_comparison_reports_the_rewrite_without_discarding_a_scoped_patch_proof`
- `cargo-berth::board both_unresolved_overlap_endpoints_are_queryable_and_listed_as_waiting`
- `cargo-berth::board cold_proof_subjects_bound_git_evaluation_for_distinct_and_duplicate_reservations`
- `cargo-berth::board comparisons_without_retained_verdicts_advance_through_every_distinct_subject`
- `cargo-berth::board persistent_object_unknown_records_one_attempt_without_starving_other_subjects`
- `cargo-berth::board retained_scoped_patch_verdicts_reuse_both_results_after_process_restart`
- `cargo-berth::board targets_include_the_repository_trunk_and_only_non_released_reservations`
- `cargo-berth::drift mixed_anchor_batch_preserves_two_valid_and_one_independent_history`
- `cargo-berth::edges successor_round_robin_covers_every_head`
- `cargo-berth::edges witness_survives_pruning_and_controls_successors`
- `cargo-berth::gate deferred_gate_observes_closed_stderr_then_enforces_every_entering_reservation`
- `cargo-berth::lifecycle checkpoint_ranges_survive_two_rebases_reconciled_before_fast_forward`
- `cargo-berth::lifecycle dropping_a_split_hunk_keeps_the_retention_checkpoint_outstanding`
- `cargo-berth::lifecycle dropping_a_split_hunk_keeps_the_updated_sibling_checkpoint_outstanding`
- `cargo-berth::lifecycle interactive_split_keeps_both_protected_hunks_in_the_active_phase`
- `cargo-berth::lifecycle merge_extent::an_unlanded_missing_target_alerts_and_shows_an_unresolved_commit`
- `cargo-berth::lifecycle merge_extent::an_unmerged_committed_path_is_covered_even_outside_the_declared_race_scope`
- `cargo-berth::lifecycle merge_extent::checkpoint_after_an_unpushed_merge_uses_the_pushed_tip`
- `cargo-berth::lifecycle split_rebase_captures_an_active_phases_rewritten_retention_ref`
- `cargo-berth::lifecycle split_rebase_captures_stacked_branches_rewritten_with_update_refs`
- `cargo-berth::lifecycle split_rebase_captures_switching_the_issuing_checkout_before_board`
- `cargo-berth::lifecycle unreadable_rebase_onto_errors_capture_without_writing_a_marker`
- `cargo-berth::lifecycle upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_lower_first`
- `cargo-berth::lifecycle upper_checkpoint_keeps_the_full_split_interval_when_update_refs_writes_upper_first`

**Spec:**
1. Time each named test alone on the Mac in one verify placement: a temporary macOS override gives each cargo-berth test every slot, then `verify.sh test cargo-berth --mac` with a filter for the named set. Record the start and end load. Repeat a run whose start or end load is 12 or more. Revert the override before the checkpoint.
2. Time the named set on natedev at load under 32.
3. A test at 1 s or more alone at normal load: cut its own process starts at the source. Keep its real Git work and every assertion. A recorded template must not run the behavior that the test checks.
4. A test under 1 s alone: report it as load or contention only. Make no change.

**Workers:** none (no-worker mode); the director builds it.

**Verification:** check, lint and test for cargo-berth on natedev and the Mac; the alone timing of the named set, with its loads.

### Phase 68 — the edit hook accepts the phase identity that holds the issuing worktree  · status: done

#### Work Order

**Goal:** a director with two worktrees edits a file in either one without a refusal. Source: cargo-liner (showrunner) 2026-11-30 11:24 EST, high priority (it blocks spacetime praxis): "the hook accepts the phase identity that holds the file, or it offers a recovery that works. Never offer clear-session as a recovery here." It ranks before Phase 67.

**Facts:**
1. praxis (director 0edf4098) has its home worktree (Phase 10) and a p11 worktree (Phase 11). Its harness session maps to the p11 reservation.
2. An Edit in the home worktree gives `session_worktree_mismatch` (`coordination_identity.rs` `validate_session_mapping`).
3. The rejection offers two recoveries. `cargo-berth check` rerun in p11 exits 5, because the file is in the home worktree. `identity clear-session` is banned: on 2026-11-26 it opened the duplicate reservation 01a21918.
4. A claim under `CARGO_BERTH_SESSION_ID=<session>.phase-10` succeeds (reservation 01a1fa52). The edit hook gets only the bare harness session id, so it never sees that phase identity.
5. The session store (`session/mod.rs` `SessionIdentityStore`) keeps each identity's mapping and its owned active reservations.

**Spec:**
1. When the session mapping names a reservation that is not active in the issuing worktree (active in another worktree, released or absent), the edit check reads the session's phase identities (`<session>.phase-<id>`) in the session store.
2. If exactly one of them maps to a reservation active for its run in the issuing worktree, the edit check uses that reservation. The edit is recorded against it, not against the session's own mapping.
3. With no such phase identity, the refusal stays. It offers no `clear-session` recovery and no holding-worktree rerun, because an edited path is always in the issuing worktree. Its one recovery is the claim under a phase identity in the issuing worktree.
4. Add tests: the phase identity edit passes and records against the phase reservation; the refusal without a phase identity offers only recoveries that work.

**Workers:** none (no-worker mode); the director builds it.

**Verification:** check, lint and test for cargo-berth on natedev and the Mac.

### Phase 69 — release proves a phase checkpoint beside other live claims of the same checkout  · status: done

#### Work Order

**Goal:** a phase reservation releases at its checkpoint when an older active reservation of the same coordination run, in the same worktree, holds some of the same paths. Source: cargo-liner (showrunner) 2026-11-30 16:36 EST, from spacetime: `cargo-berth release 01a2287a-ffbc-7823-a941-6b887fff42ff --json` exits 5, "Cannot prove a separate checkpoint". lfo needs this checkpoint for item 841. It runs after Phase 68 and before Phase 67.

**Facts (hana ledger, read 2026-11-30 16:45 EST):**
1. 01a2287a (spacetime Phase 13) was claimed 2026-11-29 at head 6a94d5fe. Its checkpoint commit is edf9b4faa5, with 29 changed paths.
2. 01a1f095 was claimed 2026-11-18 in the same worktree under the same coordination run. It is still `Active`. No session maps to it now. Answers and widens kept adding paths to it until 2026-11-30.
3. 8 paths of the Phase 13 range are in the 01a1f095 scope. 7 of them are not in the 01a2287a scope, so they went under the cover of 01a1f095 (a sibling skips held paths). Corrected 2026-11-30 from the earlier count of 18.
4. The Phase 13 claim was `no_conflict` and its widens were `existing_answers_cover_every_overlap`, because claims of one run do not conflict.
5. `phase_boundary.rs` `excludes_earlier_work` refuses any range path that an earlier `Active` claim of the same checkout overlaps, so `first_checkpoint_tip` returns `AmbiguousCheckpoint`.
6. A checkpoint release of 01a1f095 is refused too: it has more than one later live claim in the checkout.
7. Second case (hana, 2026-11-30 17:50 EST, not urgent): 01a22b43 (widget Phase 27) and 01a22b48 (widget Phase 44) in `/home/natepiano/worktrees/hana/widget/faces` both have `phase_start_head` 2208a245aa. The branch then fast-forwarded to init 46bbe517d7, and the checkpoints fce8e379e and 62fb6ad9b sit on top. Release of each exits 5 (`no_facts`, "Cannot prove a separate checkpoint"). `same_checkout_checkpoint_tip` refuses a live claim whose start equals this one's ("A shared start gives no evidence"). Hana closes both with `--integrated-as` after merge, so nothing waits on this case.

**Spec:**
1. Find from the ledger which paths of the range each claim owns, and why the two scopes share them.
2. Make release prove the checkpoint for this case. The proof must still refuse work that the older claim made in the range.
3. If the older reservation has no work left, give a release path for it that records the truth (not `--abandon` or `--keep-work`).
4. Make release prove each checkpoint of two claims with a shared start, when each claim's commits touch only its own scope. Commits brought in by a fast-forward to the target are not phase work.
5. Add tests built from both cases: the spacetime Phase 13 release succeeds; each widget release succeeds; a range with the other claim's own commit is still refused.

**Workers:** none while no-worker mode is on; the director builds it.

**Verification:** check, lint and test for cargo-berth on natedev and the Mac.

### Phase 70 — release proves a checkpoint beside an orphaned claim in another worktree  · status: done

#### Work Order

**Goal:** a phase reservation releases at its checkpoint when a live claim in another worktree has lost its checkout. Source: cargo-liner (showrunner) 2026-11-30 22:23 EST, from hana: `cargo-berth release 01a22b62-0991-7152-bce6-ab9d5950419d --json` (research/p182) exits 5, "Cannot prove a separate checkpoint". It is the only claim in its worktree. It is built on Phase 69 and before Phase 67. Merge order: 68, 69, 70, 67.

**Facts (hana journal and code, read 2026-11-30 22:20 EST):**
1. p182 HEAD 96ae9f7f79 has one non-merge commit over the target init/catalyst 46bbe517d7. Its parent eeeefc224d is the init merge. The claim head is 2208a245aa.
2. `first_checkpoint_tip` calls `checkout_ranges_are_disjoint` for each live claim in another worktree. It returns false when that worktree is not `Live` or `Unavailable`.
3. About 12 hana claims have no release and no checkout, for example 01a2008a (spacetime-server/p9), 01a21dc5 (errors/p6c) and 01a2248d (startup/loadflake). While one stays active, every first-checkpoint release in hana refuses.

**Spec:**
1. An orphaned claim (`OrphanCandidate` or `Orphaned`) proves its work by its last recorded head, not by a live checkout. The release proof checks that range for disjointness as it does for a live head.
2. A claim with no recorded head after its start has no work in the range.
3. `Unknown` liveness still refuses.
4. Add tests: a release beside an orphaned claim with no work succeeds; a release beside an orphaned claim whose recorded work is in the range is still refused.

**Workers:** none while no-worker mode is on; the director builds it.

**Verification:** check, lint and test for cargo-berth on natedev and the Mac.

### Phase 71 — release proves a checkpoint beside a kept release that recorded no tip  · status: done

#### Work Order

**Goal:** a phase reservation releases at its checkpoint when another worktree holds a kept-on-branch release with no recorded kept tip. Source: handler-unit 2026-11-30 23:00 EST, found at the Phase 70 release (exit 5); approved by cargo-liner (showrunner) 23:03 EST. It is built on Phase 70 and before Phase 67. Merge order: 68, 69, 70, 71, 67.

**Facts (journals and code, read 2026-11-30 22:55 EST):**
1. A kept release journaled without `kept_work` and `kept_work_tip` loads as `KeptWork::Unknown` (`JournalRelease::from`).
2. `PendingWork::from` maps `KeptWork::Unknown` to `PendingWork::Unknown`. `first_checkpoint_tip` includes that release as foreign work, and `resolved_tip` returns `AmbiguousCheckpoint`. So one such release in another worktree refuses every first-checkpoint release.
3. cargo-liner has 3 such releases: 01a1d15a, 01a1d40a and 01a1d88f (2026-11-13 and 2026-11-14, handler home worktree). hana has 123 (117 by command, 6 by reconciliation).
4. `ledger/history.rs` retains a `KeptWork::Unknown` release forever, so the refusal does not end by itself.

**Spec:**
1. A kept release with no recorded tip proves its work by the head of its merge extent at release (`MergeExtent::last_observed_key`). With no observation, it uses its claim start. This is the Phase 70 rule for a claim without a checkout.
2. The release proof checks that tip for disjointness as it does for a known kept tip.
3. Add tests: a release beside a tipless kept release with no work in the range succeeds; a release beside one whose recorded work is in the range is still refused.

**Workers:** none while no-worker mode is on; the director builds it.

**Verification:** check, lint and test for cargo-berth on natedev and the Mac.

### Phase 72 — the edit hook adopts the phase identity whose reservation holds the edited path  · status: done

#### Work Order

**Goal:** a director whose worktree holds several phase reservations edits a file of one of them without a refusal. Source: spacetime through cargo-liner (showrunner) 2026-12-01 00:44 EST: after 438badb9e is installed, praxis's Edit in its home worktree is still refused with `session_worktree_mismatch`. Approved by cargo-liner 00:46 EST. Built on main after merge44 (main then holds Phases 68-71). Merge order: 69-71, 72, 67.

**Facts (hana journal and session store, read with jq 2026-12-01 00:45 EST):**
1. Three phase identities of session 0edf4098 map to reservations active in the home worktree 01a1e697, run 01a1e6ba: `.phase-8` (01a1fa52-0b62), `.phase-10` (01a1fa52-284b) and `.phase-11` (01a1fa52-327a). All three were claimed there on 2026-11-20. Phase 68 fact 1 named only one.
2. The bare session maps to 01a21918-...26d5 in the p11 worktree 01a21202.
3. `adopt_phase_session_for_edit` (`session/mod.rs`) adopts only when exactly one phase identity holds the issuing worktree. With three, the refusal stays.
4. The edited path `crates/hana/src/tool/parameter_edits.rs` is in the scope of 01a1fa52-284b (widened 2026-11-24). It is in neither other scope.
5. The offered recovery runs the check under `<session>.phase-<worktree id>`. That adds a fourth holder, so the next edit is refused again.

**Spec:**
1. When several phase identities of the session hold the issuing worktree, the edit check adopts the one whose reservation scope holds the edited path, when exactly one does.
2. When no holder or several holders have the path in scope, the refusal offers one recovery for each holding phase identity: the original check under that identity. After that check, its scope holds the path, so the next edit adopts it.
3. With no holding phase identity, the Phase 68 recovery stays.
4. A recovery check under an unmapped phase identity that finds the path `already_held` maps that identity to the holding reservation. Source: hana demo L708b, 2026-12-01 00:55 EST: the check left the session `left_unmapped`, and the hook looped.
5. Add tests: with two holders, the edit adopts the one whose scope holds the path and records against it; with two holders and the path in neither scope, the refusal offers the check under each holder, and after one runs, the next edit passes.
6. A first checkpoint release accepts a foreign checkout that imported the candidate through merge parents when the candidate range holds sync merges. A candidate commit may have extra parents when each one is on the target. Add a test: the phase merges the target, checkpoints, and a foreign claim merges a branch that holds the checkpoint; the release checkpoints. Source: cargo-liner 2026-12-01 03:16 EST, hana research P182 (01a22b62) and widget P42 (01a22491) refused with `Cannot prove a separate checkpoint`. Each range holds a merge of init/catalyst 46bbe517d7, and trunk/p186 (01a22845, 01a22fe0) merged hana-merges-b13, which holds both checkpoints. `checkout_imported_linear_candidate` (`git/paths.rs`) refuses any candidate commit with two parents.

**Workers:** none while no-worker mode is on; the director builds it.

**Verification:** check, lint and test for cargo-berth on the Mac, else natedev.

### Phase 73 — cargo-mend declares regex only as a dev-dependency  · status: done

#### Work Order

**Goal:** the cargo-mend publish dry-run gives no unused-dependency warning for `regex`. Source: cargo-liner (showrunner) 2026-12-01 08:36 EST: "remove the unused regex dependency from crates/cargo-mend ... It must land before the cargo-mend 0.23.0 publish".

**Facts:**
1. `crates/cargo-mend/Cargo.toml` lists `regex = { workspace = true }` under `[dependencies]`.
2. Only `crates/cargo-mend/tests/support/mend_json.rs` uses `regex`, so the library and binary do not need it.

**Spec:**
1. Move `regex` from `[dependencies]` to `[dev-dependencies]` in `crates/cargo-mend/Cargo.toml`.
2. Lint and test cargo-mend. The tests keep their `regex` use.
