# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- Add file-only `[scan]`, `[watcher]`, `[http]` and `[lint]` operational timing, concurrency and storage thresholds; edit config and restart without rebuilding.

### Removed

- Removed the sccache statistics popup, its Shift+S shortcut and the status line summary.

### Changed

- Use the shared row press operation for project expansion. Preserve row selection and focus-only clicks.
- Render each allowed frame once into the real terminal and reuse the retained screen buffer.
- Draw a frame only when something visible changed; look up project paths through an index and recompute disk totals and column widths only when their inputs change, so an idle cargo-port uses about 0.2% of one core.
- Use the shared `tui_pane` expansion model and keys for the project list; preserve its navigation and saved expansion state.

- The settings, keymap and global shortcuts overlays scroll by the mouse wheel through `tui_pane`; modal capture and scroll inversion stay the same.
- On macOS, reuse recursive watches for overlapping roots while preserving discovery boundaries and failed-parent fallback; resolve watcher Cargo home once and isolate registration tests from the developer's home.

### Fixed

- Remove the extra closing bracket after `+` in the shortened Pull Requests title.
- Show the Git section title on the free divider above a list with one or two rows.
- Show `Member` in the Package pane when the full `Workspace Member` title does not fit.
- Finish the startup disk usage step for trees with large hard-link groups; each new link updates only its own and the counted link's totals.
- Apply background results fast under high load: compare the project rows once per frame, not twice per result, and drop Cargo home events other than its config file at the watcher.
- Keep startup frames short under high load. Build tree prefixes in one pass and match discovery shimmers through the path index. Compare linked worktrees with their primary in background Git work, not in render. Keep the CI table layout until its runs or width change.
- Keep startup frames short at normal load. Build the project rows once per background frame and measure the name column from those rows. Build only the CI and lint run rows that the pane can show. Check for manifest edits and read project Git layouts on worker threads, not on the frame.
- Bind row expand and collapse to plain Right and Left in a new keymap file.
- Stop the timed full walks of every project and target tree in an idle session; file events update disk sizes from the changed paths.
- Find the Git status of a project from its first real change. A checkout with many modified files no longer runs its Git clean filter on each file at each refresh.
- Run `git status` for a worktree only when a branch change can change its status. A commit on one branch no longer reads the files of each other worktree of that repository.
- Ignore Git lock files and ignored file events when scheduling Git refreshes. Keep ignore rules in watcher state. Refresh changed rules and affected checkouts once. Update disk totals from changed files and their hard-link aliases.
- Keep the Worktrees title count at the top of each Git page.
- Keep matched finder letters readable in High Contrast Dark. Preserve readable ink and every theme's match background.

- Give group names the tree mark cells when the count is hidden and only one letter fits.
- Remove CI title suffixes before the run count loses cells.
- Cut Remote URLs from the left. Keep their checkout names visible beside aligned Worktrees columns.

- Hide Source when its whole header cannot fit beside whole Target names. Restore Source when the pane has enough cells.

- Keep the Projects header indent when the name column cuts its label.
- Keep whole CI job headers inside their columns. Align Path values and keep both Disk child labels indented. Keep Disk child values inline when they fit.
- Preserve both title spaces or remove both when the title needs them. Wrap empty Git messages inside both margins.
- Reduce the widest Finder column first. Mark every cut Finder name with `…`. Remove trailing separators before ellipses and give spare Git cells to Sync values.
- Draw Git Sync counts without `ahead` and `behind` when the full text does not fit.

- Readability fixes at 60, 80 and 160 columns: Lint, Git, Package, CI, Lint Runs, sccache and finder values stay whole or cut with `…`, and labels keep one column.
- The Languages and Targets panes take only the Projects cells that no shown name needs. Targets shows whole Source labels and Languages shows whole names when the cells are free.
- Keep the Languages minimum width and shown project names whole. Shorten Targets Source names when the row cannot fit.
- Give Package and Git the rows that the selected Targets entries do not need when CPU and Languages are hidden.
- List every binary target in Targets, including one whose name differs from its package. Run each with `cargo run --bin <name>` and the package flag.
- Show one finder result for each binary target, named for that target. Choosing it selects its Targets row. Package Structure counts binary targets the same way Targets lists them.
- Round Projects Disk values to whole units at 60–80 columns and align the headers when Lint is off.
- Keep Projects columns at 60 cells. Shorten project names before column labels.
- Keep Package labels and pane titles whole. Place counts below labels when the row is narrow.
- Count stacked Git quota rows in the layout and keep usable worktree pages below descriptions.
- Keep Lint Runs headers and dates whole. Draw whole stacked runs and map each visible line to its run.
- Keep stacked Package counts together across pages and count both lines in the layout.
- Drop Git table columns before cutting their headers. Show narrow CI empty messages below the title.
- Keep the CI Total column when the runs have no branch mode.
- Sccache stats uses one thick border in color mode and under NO_COLOR. Every other popup keeps its default border.
- Keep Target names and the visible Source header whole. Drop whole ahead/behind tokens instead of cutting numbers.
- Stack Git rate values when they do not fit inline, and keep the row shape steady as the reset counts down. Keep a name letter after the Package title separator.
- Draw all empty Package values in the dim value colour. Keep Startup page marks readable under every registered theme.
- Restore test themes through the shared Drop fixture after failures.

- Remove spaces and trailing middle-dot separators before cut-value ellipses. Keep the Tracked header and short Worktree Group CI values whole.
- Give quiet CI and lint values a separate theme role with readable contrast on focused and unfocused panes.
- Deliver pull-request results to submodules. Keep cached rows when the remote list cannot be read. Hide empty loading sections without a fetch.
- Keep narrow Git field labels inset and Stars values on their own row.
- Reserve Main comparison width before git data arrives, and reserve pull-request loading rows before their fetch starts.
- Remove the unused on-branch-rows CI state.
- Reserve preferred Targets width before Projects expands. Cut Source text before target names.

- Release each metadata permit after one refresh so other checkouts can run during continuous edits.
- Capture submodule language caches before detail work starts so delayed enrichment cannot restore retired owners.

- Limit GNU/Linux allocator arenas at startup so freed scan buffers do not remain spread across many arenas.

- Reuse the shared source cache for runtime enrichment. Retain submodule counts through rescans until their parent reports removed submodules.

- Release retired watcher projects and their pending disk work.
- Replace each checkout's target-directory membership when metadata removes or changes its members.

- Merge pending metadata refreshes and rescans by owner. Keep the latest metadata generation and release pending work when its worker stops.
- Capture test-count caches before dispatch so a late job cannot restore a removed owner.

- Dismiss the previous Startup toast before a rescan resets its owner.
- Reuse source counts for unchanged files across rescans. Skip Markdown parser buffers for prose-only doc comments, and release removed projects' source and Cargo metadata caches.
- Reuse six file-measurement workers for source counts, rescans and disk polls. Avoid project-tree walks when target exclusions only grow.
- Reuse discovery, watcher and metadata workers across rescans so whole-tree allocations return to the same workers.
- Resolve empty descriptions after a Git probe finds no repository. Add a margin after label-only Package titles when it fits.
- Keep descriptions pending until each source resolves. Keep a blank cell after cut Package titles.
- Hide unknown descriptions until Cargo or GitHub supplies data. Keep known-empty descriptions distinct from pending descriptions.
- Keep the Structure divider fixed when crates.io values arrive. Cut long release values inside their column.
- Draw the CPU page count in the bottom border. Keep unknown Pull Requests counts out of the title.

- Align Disk child labels at narrow widths. Keep their values in the Disk value column.
- Keep the normal Disk child indent when the values need separate rows.
- Keep RON icons, known CI counts, and disk child rows whole. Preserve Package columns and section margins.
- Give spare CI table space to cut commit messages.

- Keep Source columns, whole labels, and whole section titles in narrow panes. Cut names and values first.
- Keep blank margins beside Package, CI, and Languages values. Balance Git Branch and Tracked widths.

- Hide GitHub quota rows until each bucket has data. Retain measured quota after refresh failures.
- Keep the Git pane title unchanged when quota data arrives for a project without a Git repository.
- Label local and GitHub CI counts. Show loading and failure states, retain known counts, and show `No CI runs` for known zero.
- Keep the Git Worktrees columns visible at narrow widths. Cut Name first, preserve the margins, and align wide characters.
- Keep target names whole before Source labels. Remove shared checkout words and preserve distinct ends when Source labels need a cut.

- Refresh GitHub quota after each reset and update the Git pane without input.
- After a reset, fetch the quota again every 10 s, up to 3 times, until GitHub opens the new window.
- Hide expired countdowns and retain quota limits when they fit.
- Show one GitHub outage row and distinguish repository applicability from pending Stars data.
- Wrap Settings paths within the popup margin and use one readable ink on selected rows.
- Keep language names, CI counts, shortened values, and duplicate project names readable.
- Update Disk totals and parts together. Show a loading mark until measurements arrive.
- Keep Workspace statistics, page selections, and column joins visible in Package panes.
- Limit descriptions to two rows in short panes and retain useful target source text.
- Show summed CI job time under Total and show the lint cache limit once.
- Skip empty Deleted language panes during navigation and preserve panes behind startup toasts.

- Show the selected row and focused border without colour. Strike only Deleted row text, and show only its dismiss mark in Disk.
- Fill the selected project row across all columns. Keep unselected Disk cells without a fill and use size-based colours.
- Improve the dark theme contrast for selection, Disk values, and System percentages. Draw CPU bars with continuous backgrounds and readable labels.
- Keep narrow panes useful. Hide panes that cannot fit, preserve focus when they return, and mark shortened Package and CI text.
- Show language names, complete headers, and distinct child rows. Use common words and sentence case in pane labels.
- Correct the sccache page count and selection fill. Explain non-cacheable reasons and name the status value Disk cache.
- Add project margins and a Type heading. Show Deleted package details, use one target name, and show the missing lint state once.

- Clear Deleted rows on a full rescan; keep them struck through until dismissal or rescan.
- Keep text attributes, including strike-through, when `NO_COLOR` suppresses terminal colours.
- Give the widest sccache popup row equal left and right padding.
- Shorten Git pane values at their end with an ellipsis when the value exceeds its column.
- Keep the chosen VS16 glyphs and anchor the cursor after them to prevent shifted text during partial redraws.

- Mark rejected Cargo manifests on their rows and show the selected error in the Package pane across rescans, without repeated error toasts; clear the diagnostic when metadata succeeds or the project is no longer Rust. Launch, I/O and timeout failures keep their error toasts.

- On Linux, recreated external `.cargo` folders need a rescan to regain their config watch when their parent is unwatched; watching every ancestor would add a watch per ancestor folder.

- On Linux, watch project folders and their discovery paths instead of unrelated root trees; projects added inside existing unwatched folders appear on the next full rescan.

- Restore recursive root watches on macOS to keep startup quick; Linux keeps filtered per-folder watches, and both poll build sizes.

- Watch source folders without watching target trees or Git objects; poll build sizes every 30 seconds.

- Settings rows below the first screen can be selected with a click; the painted rows and the click targets match. A wheel move while a setting is edited ends the edit.
- Test HTTP clients skip host proxy discovery, so fixture setup does not wait for the Mac network configuration service.
- Independent Git metadata reads run concurrently on scoped threads, so repository and checkout probes do not wait for unrelated commands or network work in the shared thread pool.
- Git fixtures reuse an empty commit seed, omit unused hook templates and automatic maintenance, and prepare tracking refs without a local push when no transport behavior is tested.
- Project-list ordering no longer allocates for each comparison. Discovery comparison and deletion lookup tests count allocations directly, so machine load no longer causes timing failures.
- A git command that fails is shown as `unreadable` in the Git pane and as `⛔` in the project list, instead of reading as a clean status, an existing branch or remote ref, or a missing value.
- The vs-local comparison no longer assumes the configured main branch exists; it is hidden when no configured main branch exists locally.
- A checkout whose HEAD git cannot read shows `HEAD unreadable` in the Git pane's Branch row instead of reporting the checkout as unborn.
- A broken worktree's `[broken]` suffix in the project list is no longer cut off; the Disk column's width now counts it.
- Broken worktree names and their `[broken]` suffixes use the theme's on-error foreground on the error background, keeping project-list rows readable in both themes. Shipped theme templates now expose `on_error`.
- Broken worktrees no longer show a misleading unborn Branch row, and the Git pane Error row uses a readable foreground in both themes.
- Show the Git pane’s Error row when the selected worktree’s `.git` file points to a missing gitdir, even when no other Git details are available.

## [0.8.0] - 2026-10-06

### Added
- A lint command can defer a run by exiting with status 75 (`EX_TEMPFAIL`), for example while an agent is busy in the worktree. The commands after it do not run, the project keeps its last result and writes no history entry, and the project tree shows 🔵 until the retry, which runs after the longer of **Idle before lint** and 30 seconds.
- `[lint] idle_before_lint_secs`, 120 by default and edited as **Idle before lint** under Lints in the settings: a lint started by a file change waits until the project's files have gone that many seconds without a change, and each new change restarts the wait. An agent editing a worktree no longer gets a lint launched under it 750 ms after every save; the lint runs once the edits stop. `0` lints 750 ms after a change, as before. Startup catch-up lints are not held back.
- `[appearance] transparent`, on by default and toggled as **Transparent** under Appearance in the settings: nothing paints a background under the panes, the focused pane's tint included, so a transparent terminal window shows the desktop behind every pane. Off, the whole screen is painted solid in the theme's background. **Focused pane tint** applies only while it is off. A theme whose appearance disagrees with the terminal's background still paints that background, as before, so its text stays readable.

### Fixed
- `Esc` with the finder or sccache window open now closes that window and leaves a running target going; it used to stop the target too.
- **Focused pane tint** and **Transparent** in the settings draw as `< ON >` like every other on/off setting; they were drawn as plain text. Every setting is now one kind -- toggle, stepper or value -- that decides both how its row draws and how it answers the keys.
- A project whose `direnv` environment cannot be loaded no longer reports every lint command as a failure. direnv exits nonzero before the shell starts -- the same exit Clippy uses for findings -- so the whole project turned red. Such a run is marked `no env` and shown yellow, the commands are recorded as skipped, and direnv's error is in the run's `direnv` log.
- The settings overlay moves with `j`/`k` when `navigation_keys` enables vim keys; it was handed the untranslated key, so only the arrows reached it.
- While a framework overlay is open, `h`/`l` always mean left/right rather than being folded into up/down by the pane underneath.
- A settings key arriving in the same input batch as the key that opened the overlay is no longer dropped.
- Project and target-directory sizes count a hard-linked file once. Cargo hard-links each binary, example, and test executable from `deps/` into the profile directory, and rustc hard-links incremental artifacts between session directories, so every such file was counted once per link: a `target/` that `du` measures at 96 GiB showed as 150 GiB.
- Several cargo-port instances watching the same project no longer lint it once each and fight over cargo's build lock. One instance runs the lint; the others wait and show its result.
- Under Ghostty, moving the mouse no longer walks the project-list selection through the tree. Ghostty answers the focus-reporting request with a focus-in event, and handling that event sent the request again, so the two looped.
- Project roots sort by the directory name the list shows, not by absolute path, so roots from different include directories interleave alphabetically.
- On Linux the first frame no longer waits for the file watcher to register every directory: about 1.3 s with 18,000 directories, now about 0.15 s. Registration runs on the watcher's own thread.

### Removed
- **Breaking:** Remove the Running section of the Targets pane, its `K` kill binding, and the process scan behind them. To see every running cargo process, install [cargo-tile](https://github.com/natepiano/cargo-liner/tree/main/crates/cargo-tile) from GitHub for now: `cargo install --git https://github.com/natepiano/cargo-liner cargo-tile`.
- **Breaking:** Remove the build monitor from the Output pane -- the opt-in view of running Cargo builds (`C`), its columns and activity rows, and the build termination behind `alt-k`/`alt-shift-k`. Use [cargo-tile](https://github.com/natepiano/cargo-liner/tree/main/crates/cargo-tile) instead, installed from GitHub for now. The Output pane stays: it still shows a target launched from the Targets pane, and `Esc` still stops that run.

### Changed
- Restore the pane borders 0.7.0 changed: each pane draws its own box again and the focused one lights its border. Cargo Port's four panes are four separate things to look at, not one lattice. The `active_border` theme key is read again, and a theme written while it was ignored takes the focused title's colour until it names its own.
- Section headers and the items under them start one space in from the pane border rather than two and four, following `tui_pane`'s narrower indents.

## [0.7.0] - 2026-08-21

### Changed
- Draw the pane grid as one shared border rather than each pane drawing its own box. A boundary two panes share is now a single line instead of two adjacent edges, and the crossings where panes meet resolve to the correct box-drawing glyph instead of colliding corners. Section rules in the Git, Package, and Targets panes now run the full width of the pane and meet its borders as proper junctions, with their titles becoming labels on the line.
- Focus no longer lights the pane border. The focused pane is distinguished by its background tint alone. A border is a cell two panes share, so colouring it for the focused pane took that boundary away from its neighbour and left the focused box's corners fighting the junctions they actually sit on. Theme files may keep an `active_border` key; it is now ignored, and the shipped theme TOMLs no longer set one. The finder, sccache, and settings popups now take their border colour from the title colour.
- Every pane paints its own background now, unfocused ones included. A cell with no background of its own is the terminal's default background, which a transparent terminal composites differently from a painted cell -- under iTerm2 with "Only the default background color uses transparency" ticked, the focused pane went solid while its neighbours showed the desktop. Painting all of them puts the grid on the same footing.
- Example theme TOMLs now ship in this crate's own `themes/` directory and mirror the compiled-in built-ins exactly; they previously lived in the framework's directory. The four built-in theme names are unchanged, so an existing theme selection or user theme file keeps working.
- Move development into the `natepiano/cargo-liner` workspace, where cargo-port now lives at `crates/cargo-port` alongside the `tui_pane` framework it is built on. Installation and usage are unchanged: `cargo install cargo-port`.

## [0.6.0] - 2026-08-19

### Added
- Add a build monitor to the Output pane (`C`): an opt-in view of the Cargo builds running under the selected project or workspace, whatever started them, shown as one column per build session with a row per compile activity and a count of any processes it could not attribute to a session.
- Report each monitored session's state: `idle` for a Cargo root consuming no CPU, `active` while it resolves dependencies or compiles, and — when several sessions build into one target directory — `lock holder` for the one holding the build-directory lock, with `waiting on pid N` in red for the rest.
- Terminate builds from the monitor behind a confirmation prompt: `alt-k` for the selected build, `alt-shift-k` for every build in scope. Each process group is signaled leaf-first with process identity revalidated immediately before signaling, and every root reports its own outcome, including roots the transaction refused.
- Add `tui.exclude_dirs`, a directory-name glob denylist applied to both the initial scan and the filesystem watcher, so scratch trees such as a test run's `.tmpXXXXXX` checkouts never enter the Project List.
- Add configurable crates.io release groups so coordinated workspaces such as Bevy keep each crate's version current while emitting one release toast through a representative crate.
- Mark each CPU pane core row with its Apple Silicon cluster (`P` or `E`), read from the IORegistry device tree on macOS.
- Show the sccache cache size and overall hit rate on the right of the status line, re-read every 10 seconds on a background worker; the segment stays hidden when sccache is not installed or does not report both values.

### Fixed
- Pair a priority crates.io fetch's crate name with the path it was selected from, instead of reading the name from the detail pane's previous render, so a fetch fired during a tree rebuild no longer stores one crate's version on another crate's row and then reports the mismatch as a "New release" toast.

## [0.5.0] - 2026-07-30

### Added
- Re-query one publishable crate's crates.io version every minute, oldest-checked first and never the same crate more than once an hour, so a release published while cargo-port is running no longer reads as the version shown at launch. The refresh raises no fetch toast; a version that differs from the one on display raises a "New release on crates.io" toast naming the crate and both versions.
- Turn every lint spinner for a project red while a command in its lint run is stopped waiting for a cargo file lock, and back to the accent color once the lock is acquired.

### Fixed
- Require a `Cargo.toml` to resolve to a real target — a `[package]` with a discoverable or explicitly-pathed target, or a `[workspace]` with a member directory that exists — before scan registers its directory as a project, so stray manifest copies in scratch directories no longer appear in the Project List.

## [0.4.3] - 2026-07-27

### Fixed
- Store canonicalized paths in the conventional `C:\…` form instead of the verbatim `\\?\C:\…` form Windows returns, so the Project List Available row appears again and project paths under the home directory display as `~/…` rather than `\\?\C:\Users\…`.

## [0.4.2] - 2026-07-27

### Fixed
- Fall back to the console's own key reporting when a terminal can't take the kitty keyboard-protocol sequences, so cargo-port starts on Windows instead of exiting with `failed to initialize terminal`.
- Resolve `~/.cargo/bin` through the OS home directory rather than the `HOME` environment variable, so Running Targets still recognizes cargo-installed binaries on Windows.

## [0.4.1] - 2026-07-27

### Fixed
- Import the platform-matching `CommandExt` when spawning lint commands, so `cargo install cargo-port` builds on Windows.

## [0.4.0] - 2026-07-27

### Added
- Show an Available row under the Project List disk total with free space on the projects' volume, refreshed after each disk scan and every two seconds.

### Changed
- Scale Project List Disk column coloring logarithmically by size, so the green→white→red gradient spreads evenly across mixed KiB/MiB/GiB projects instead of ranking rows by position.
- Color the Project List Available row by remaining free space on the projects' volume: green above 100 GiB, yellow from 50–100 GiB, red below 50 GiB. Projects spanning multiple volumes still show `mixed`, uncolored.

### Fixed
- Detect sccache when rust-cache delegates to it, by probing sccache stats each time the pane opens instead of inferring availability from the wrapper name.
- Stop transient startup blips from leaking standalone fetch toasts after panel handoff; failed service data now refetches only after a confirmed outage.

## [0.3.0] - 2026-07-10

### Changed
- Change `tui_pane::Modifiers` from a public bool-field struct to the framework's `ratatui::style::Modifier` bitflags alias; theme TOML still accepts `bold`, `italic`, `dim`, and `underline`.
- Let Space pause or resume lints for the selected workspace/package and Shift+Space pause or resume all lints.
- Make Global Shortcuts selectable: Enter opens the selected binding for remapping, and the popup now fits the default list.

### Fixed
- Distinguish Shift+Space from Space in supported terminals without breaking shifted punctuation shortcuts such as `?`.
- Restore Global Shortcuts navigation and scrolling on smaller terminals.

## [0.2.1] - 2026-06-23

### Added
- Persist the lint pause state across restarts: a session paused when cargo-port exits comes back up paused (sticky warning toast restored, no confirm dialog), and lint triggers that arrive while paused now show the same stale marker as a killed run so they re-run on resume or after the restart.

## [0.2.0] - 2026-06-23

### Added
- Add a lint pause toggle (Space): pausing asks for confirmation, kills running lint jobs, holds new runs, and shows a sticky warning toast; killed runs display as stale (outcome unknown) rather than their prior result. Resuming is immediate, clears the warning, flashes a green toast, and re-runs every lint that was killed or skipped while paused.

## [0.1.5] - 2026-06-22

### Changed
- Change project tree child rows to use two-cell box-drawing indentation and show expand/collapse markers for vendored crates.
- Change framework render-state APIs to use named state enums instead of public boolean fields for keymap rows, scan status, settings focus, and toast focus.
- Change `tui_pane::KeyBind` to use `From<KeyEvent>` for key-event normalization, replacing the custom `KeyBind::from_key_event` helper.
- Change `ToastSettings` callers to use `toasts_enabled()` and `set_toasts_enabled()` instead of reading or writing an `enabled` field.
- Change `RenderFocus` callers to set `pane_focus_state` and read `is_focused()` instead of storing a separate `is_focused` field.

### Fixed
- Fix newly added workspace members appearing in the Project List only after a manual refresh.
- Fix Project List title counts and cursor positions so expanded child rows stay under their top-level project.
- Fix workspace member group headers showing `(0)` instead of the folder name and member count.

## [0.1.4] - 2026-06-14

### Changed
- Show workspace members, vendored crates, and submodules in the Detail pane Structure counts

### Fixed
- Show launched target Project List paths in the Output pane title
- Fix Project List `Expand All` shortcuts so `+` and `=` are treated as equivalent for expansion in cargo-port

## [0.1.3] - 2026-06-09

### Added
- Add click-to-toggle behavior for expandable project tree and Running outline rows

### Changed
- Mark the primary checkout in expanded worktree groups with `(p)`
- Sort expanded worktree-group checkouts alphabetically

### Fixed
- Keep linked worktree lint status visible in the project list after worktree refreshes
- Clear lint history when dismissing deleted project rows
- Let lint include filters match a linked worktree's primary checkout even when the worktree folder has an unrelated name

## [0.1.2] - 2026-06-08

### Added
- Add Rust language-pane child rows for code, unit tests, integration tests, examples, and benches, with distinct subtotal coloring
- Persist the project tree's expand/collapse state (at every nesting depth) alongside the selected project, restored on the next launch and preserved across rescans (stored in `tree_state.toml`)

### Fixed
- Isolate launched examples so stopping them from the Output pane does not also quit cargo-port
- Keep the project-list Lint column showing the running spinner when async lint-history hydration lands during an active lint run
- Avoid rerunning lint commands during rescan; startup now hydrates terminal-only cached lint status instead of feeding the running Lints toast
- Re-lint projects whose source changed since their last run once startup finishes, so a stale lint status is no longer shown as current; never-linted projects still respect the discovery-lint setting
- Prevent Startup from entering its close countdown until startup-owned GitHub and crates.io work is terminal
- Hold the Startup GitHub row open until every spawned repo-fetch worker reports, so a fetch that queues just as startup finishes stays inside the panel instead of leaking a standalone "Retrieving GitHub repo details" toast
- Show incremental Languages startup progress while language stats scan files
- Keep the completed Startup panel green during its close countdown instead of sending it through the task-toast fade path
- Avoid a full terminal clear when stopping a running example from the Output pane
- Fix Esc handling so framework overlays close before the output pane when both are visible

## [0.1.1] - 2026-06-06

### Fixed
- Fix Targets pane Source and Kind column alignment so Kind sits against the pane edge
- Fix workspace-root target Source labels to show package names instead of `workspace`

## [0.1.0] - 2026-06-05

### Added
- Add CPU, GPU, and sccache diagnostics panes with background polling and platform-specific GPU detection
- Add a runtime theme system with built-in dark, light, and high-contrast themes, user theme hot-reload, appearance settings, terminal background matching, and focused-pane tinting
- Add open pull request display, deleted-pull-request toasts, pull request check polling, and animated pull request check status
- Add global shortcuts overlay, vim paging, chord keymaps, tab traversal, edge-scroll navigation, and selection copy support
- Add cargo metadata-backed package and target details, workspace target aggregation, running-target markers, and richer clean-plan confirmation
- Add GitHub rate-limit and service-recovery status in the Git pane, including persistent recovery toasts and automatic refetch after service recovery
- Add richer worktree, submodule, and vendored-package handling, including submodule Git state and vendored workspace member rows
- Add Git pane branch relation labels, bisect progress, aligned remote/worktree sync columns, and clearer `gh` status handling
- Add Package detail test counts, rustdoc doctest counts, and crates.io version, prerelease, and download stats
- Add output-pane line selection, yank, vim visual selection, mouse drag selection, and sanitized copied output
- Add a collapsible Running sub-pane with per-process CPU/memory, process outlines, PID-specific kill controls, and CPU/GPU smoothing
- Add a consolidated startup progress panel and first-run Include dirs hint
- Add cache root editing in Settings and clearer CPU utilization threshold names

### Changed
- Convert the app into a Cargo workspace and extract reusable TUI framework code into the new `tui_pane` crate
- Rework pane rendering, keymaps, overlays, settings, toasts, themes, and hit testing around shared framework APIs
- Replace hand-parsed Cargo target and package fallbacks with `cargo_metadata`-driven records
- Improve app responsiveness with cached scroll hot paths, event-driven rendering, background diagnostics polling, and higher scan concurrency
- Improve clean behavior with target-directory indexing, async re-fingerprinting, affected-sibling confirmation, and target vs non-target disk breakdowns
- Improve startup responsiveness by loading lint history off-thread and persisting archived run sizes
- Resize top-row panes from rendered content so middle-row panes get more usable space

### Fixed
- Fix lint runtime reliability across interrupted runs, deleted worktrees, Windows execution, Linux file-read events, cache pruning, and cloned runtime handles
- Fix CI and pull request rendering edge cases, including skipped vs cancelled runs, manual fetch and clear, pull request snapshot loading, pull request tables, CI column layout, and inherited CI on vendored rows
- Fix finder and keymap behavior for visible-entry indexing, path separator matching, TOML override preservation, keymap popup height, and app-global shortcut registration
- Fix toast lifecycle bugs for cargo clean completion, task countdowns, startup disk scans, duplicate CI toasts, char-boundary panics, and elapsed-time display noise
- Fix live project and worktree state for refreshed worktree groups, deleted project cleanup, inline dirs, newly discovered project metadata, and member vendored details
- Fix CI branch/all filtering, CI header alignment, and vendored/member rows inheriting worktree git deltas
- Fix worktree-group target display, fitted target columns, and launched targets disappearing from the Running pane
- Fix startup crates.io fetch tracking and prevent standalone network toasts from leaking during startup
- Fix detail-pane overflow pagination, keymap popup sizing, language table colors, and terminal-control leakage in target output

## [0.0.3] - 2026-04-16

### Added
- Built-in lint runs with configurable commands, project filters, archived history, and an editor shortcut for opening saved run output
- Customizable `keymap.toml` shortcuts with hot-reload, conflict diagnostics, and an in-app keymap overlay for browsing and rebinding actions
- Vendored crates and Git submodules now appear as child entries in the project tree with their own navigation and detail views
- Workspace worktrees are now grouped under their primary checkout with expandable member hierarchies and rolled-up git and lint state
- A dedicated Languages pane now shows per-project language breakdowns with icons, file counts, code, comments, and blank-line totals
- Git status now includes local-main sync indicators, clearer unpublished-branch states, and a refresh action for fetching newly created CI runs
- A configurable terminal shortcut opens a shell at the selected project, and config/keymap overlays can be opened directly in the editor
- Broken worktrees are detected and highlighted in the tree, and build output now preserves ANSI colors

### Changed
- `cargo-port` is now TUI-only, with the old `list` and `ci` subcommands removed
- Startup, scanning, and CI fetching are substantially faster through background discovery, batched HTTP and GraphQL requests, and decoupled git and disk refreshes
- The TUI layout was reworked into dedicated Package, Type, Languages, Git, Lint Runs, and CI panes with per-pane scrolling, hover, and focus behavior
- Git and CI details are now scoped to the correct branch-owning row, with configurable primary-branch comparisons instead of relying on remote-only state
- Lint data now lives under the shared cache root with stable archived run directories and cache-size-based pruning

### Fixed
- New projects are detected while the app is running, and deleted projects are excluded from project counts and worktree totals
- Workspace membership and worktree grouping now stay correct for nested members, linked worktrees, and vendored children during live updates
- Git state now refreshes correctly after commits, index updates, linked worktree metadata changes, and worktree cleanup events
- Startup and priority background work no longer block the UI thread, improving responsiveness during scans and metadata refreshes
- Lint timestamps, unpublished-branch CI messaging, toast rendering, and pane hover and selection behavior were corrected across the redesigned interface

## [0.0.2] - 2026-03-30

### Added
- Add `Pane` abstraction to preserve last row position when returning to a pane via Tab, with per-pane cursor, length, content area, and scroll offset
- Detect new projects added under the scan root while running
- Strikethrough styling for projects whose directories are deleted from disk

### Changed
- Unify disk and new-project watchers into a single scan-root watcher (macOS FSEvents). Linux users may hit inotify watch limits with large directory trees.

### Fixed
- Expand arrow shown on projects with only vendored crates and no workspace members or worktrees

## [0.0.1] - 2026-03-28

### Project Discovery & Organization
- Recursively scans a directory tree to discover Rust projects and optionally non-Rust git repos
- Organizes projects into a hierarchical tree: workspaces, member groups, and individual packages
- Detects git worktrees and nests them under their primary checkout
- Identifies vendored crates
- Groups workspace members by subdirectory with configurable inline dirs that flatten into the parent
- Configurable directory exclusions

### Per-Project Metadata
- Parses `Cargo.toml` for name, version, description, and workspace status
- Detects project types: binary, library, proc-macro, build script
- Auto-discovers examples (grouped by subdirectory), benchmarks, and test targets
- Computes disk usage per project with percentile-based color gradient (green to red)
- Detects git origin type: local (no remote), clone, or fork (has upstream)
- Extracts branch, owner, repo URL, first commit date, and last commit date
- Fetches latest stable version from crates.io
- Fetches GitHub star count

### GitHub Actions CI Integration
- Fetches recent CI runs per project via `gh` CLI with configurable run count
- Displays per-job status across categorized columns (fmt, taplo, clippy, mend, build, test, bench)
- Shows wall-clock duration for each run
- Disk-based cache with merge strategy that works offline with cached data
- Pagination to load older runs on demand
- Open any run directly in the browser

### Interactive TUI
- **Project list** (left panel): expandable/collapsible tree with columns for disk usage, CI status, origin type, and language icon
- **Detail panel** (right, top): three-column view — Package (name, path, types, disk, version, description, crates.io version, vendored crates), Git (branch, origin, owner, repo, stars, inception/latest dates), and Targets (runnable binaries, examples, benchmarks)
- **CI/Output panel** (right, bottom): CI run history table or live output from a running target
- **Status bar**: context-sensitive keyboard shortcut hints

### Navigation & Search
- Keyboard-driven navigation with expand/collapse, Home/End, Tab to cycle panels
- Universal finder (`/`): fuzzy search popup across all projects, binaries, examples, and benchmarks with color-coded type, project, branch, and directory context
- Project list filtering with real-time fuzzy matching and match count

### Actions
- Open any project in your configured editor
- Open a project's `Cargo.toml` in your editor from any Cargo.toml-derived field in the detail panel
- Run binaries, examples, and benchmarks in debug or release mode with live output streaming
- Kill running processes and view output history
- Run `cargo clean` with confirmation dialog
- Rescan the filesystem
- Clear cached CI data per project

### CLI Modes
- `cargo-port list [--json] [--members]`: table or JSON output of discovered projects
- `cargo-port ci [--branch] [-n count] [--json]`: CI run history for a specific repo
- Default (no subcommand): launches the TUI

### Configuration
- Persistent config at platform-specific path, auto-created on first run
- In-TUI settings popup (`s`) for: invert scroll, CI run count, inline dirs, exclude dirs, include non-Rust, and editor
- All settings persist to `config.toml`

### Resilience
- Offline-first: CI data served from cache when network is unavailable, with a one-time notification
- No panics: `unwrap()` denied project-wide via clippy config
