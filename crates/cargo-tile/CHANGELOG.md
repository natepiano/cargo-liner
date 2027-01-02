# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- On macOS, scans use less CPU time: cargo-tile keeps the account names and does not read all accounts in each scan.
- Shim version 4 uses native capture setup to reduce the cost of each cargo call.

### Removed

- Removed the sccache statistics from the top border of the summary cell.

### Fixed

- The PTY helper now creates its private socket folder beside the account’s run log.
- The shell shim checks stdout and stderr directly and records the fallback cause when either stream is closed.
- The native capture shim checks output streams directly. The fallback cause names the failed check.
- Command cells show the number of hidden processes on the last body row when the processes do not fit.
- Notices and their close buttons keep their place while grid cells change height.
- A notice that opens while the grid moves takes its final place once, when the grid settles.
- Command cells use spare rows between directory groups so the hidden process count follows the last group.
- Hidden process counts keep their last letter when the label fits and use the cell background. Fading process text stays readable. Shortened crate names keep their ellipsis. The compiler options `-L`, `--out-dir`, and `--check-cfg` wrap with their values.
- An unheld capture shim lock file no longer blocks installation.
- Compiler rows retain their crate with all arguments shown. The status bar uses `processes` and hint ink for display modes.
- A nextest run without a terminal shows `testing` from its `Starting N tests` line.
- A command's CPU counts only what its live processes add. A helper that leaves the tree no longer holds the reading at 0%.

### Added

- Enter expands the focused cell over the grid. Esc returns it with focus kept. Navigation keys scroll its rows.

- The `attract` feature enables the attract screen and desktop capture by default.
- The mouse wheel scrolls the global shortcuts, keymap and settings overlays; the tiles behind an open overlay stay still.
- `commands.default_arguments` selects the flags shown beside each subcommand, with a sorted list in Settings; defaults are `all-targets`, `fix`, and `workspace`.
- `h` independently shows or hides all command arguments.
- A panic is appended to `panic.log` beside `config.toml` -- the time, where it was raised, its message and a backtrace -- and the file's path is printed after the terminal is restored, so the report is not lost with the alternate screen.
- `[tiles] view`, stepped under Tiles in the settings overlay, selects `summary` or `cells`; `cells` is the default; a saved `auto` loads as `cells`.
- The summary cell's bottom row shows the memory of running commands, with `+` when only part of the total is readable and no memory entry when none is readable.
- A `mem` column: the command's resident memory, its compilers and tests included, in gibibytes.
- `[appearance] transparent`, on by default and stepped under Appearance in the settings overlay: the grid paints nothing under its tiles, the focused tile's tint included, so a transparent terminal window shows the desktop behind every tile, and the focused tile's border lights to mark focus. Off, the grid is painted solid in the theme's background while its tiles are shown, and focus is the tint as before. The attract screen draws the same either way.
- `[tiles] fill` decides how the grid's cells spread over its columns, stepped under Tiles in the settings overlay. `redistribute`, the default, keeps every column within one cell of the others, the taller ones first: twelve cells stand as three columns of four, thirteen as four, three, three and three, fourteen as four, four, three and three. `add_new` fills a column at a time, so the cell that opens a new column stands in it alone. The number of columns is the same either way.
- `[tiles] widen_summary`, off by default and stepped under Tiles in the settings overlay: the summary widens over the next columns until its widest line -- a directory heading, or a row with its command line unwrapped -- fits or it reaches the right edge, keeping the height its own column gives it. The cells of a column it covers divide what is left below it, and a column whose cells would no longer fit there stops it.
- On KDE Plasma the attract screen animates over what is really behind the window -- the other windows standing there, over the actual wallpaper. `KWin` grants the `org.kde.KWin.ScreenShot2` interface by executable path and prompts for nothing, so `scripts/install-desktop-entry.sh` installs the entry that asks for it; without it the attract screen behaves as before.
- The grid puts the capture shim in front of cargo as it opens, so progress bars work from the first launch and come back after `rustup update`. `[capture] auto_install = false` leaves the shim to the subcommands; removing it is never automatic.
- The shim is written beside `cargo` and renamed across, never over the file already there, so a run part way through keeps the script it opened.
- A saved favorite matching the running attract screen is marked `●`, and the popup's title says how many rows are saved and what the mark means.
- `commands.excluded` names cargo subcommands the scan drops entirely, defaulting to `["berth"]`, whose hook fires several times a second. The capture shim separately skips `berth` and the workspace terminal UIs; it does not read custom exclusions.
- `u` restores the full attract configuration displaced by the latest random draw or favorite load.
- `r` draws a fresh attract mode and all of its parameters at random.
- `m` loads a random saved favorite; unusable ones open the diagnostic overlay instead.
- `enter` loads the selected favorite, reporting terminal-sized adjustments without rewriting the row; `x` deletes, with a fade that finishes even when the overlay closes mid-way.
- `ctrl-o` opens a mode-grouped scrolling favorites table whose key labels follow rebinding, paging parameter columns on narrow terminals.
- `ctrl-s` saves the current attract parameters as a favorite, even while the animation is hidden.
- Attract favorites persist in a lossless `favorites.toml`: UUID-addressed rows, tolerant of newer values, locked mutations, atomic replacement.
- The keymap overlay draws its sections side by side where the terminal is wide enough, since three attract screens no longer fit one column.
- A third attract screen on `3`: the desktop drawn as itself with a band of coarseness sweeping across it, taking the picture to blocks and giving it back. Arrows point the sweep, `>`/`<` pace it, `+`/`-` size the blocks, `[`/`]` narrow and widen the band, `v` cycles how a block hands its cells back, `t` draws cells solid or shaded.
- The drifting attract screen fills its cells with bars, and `t` swaps between those and characters. Bars draw part way into a cell, so slow lines travel rather than step, and turning carries the field over instead of dealing it afresh.
- `p` shows or hides the process hierarchy independently of command arguments.
- A second attract screen on `2`, and the one the app opens with: the window filled with bars or characters in the colours of the desktop behind them, every line drifting on its own. Arrows point the drift, `<`/`>` change speed, `v` lets the lines come apart, `[`/`]` draw their speeds together or apart, dealt in lanes so neighbouring lines travel together.
- The attract band sets off left to right with both edges fraying, so everything the animation does is on screen before a key is pressed. `v` cycles which edges fray and `[`/`]` change how fast.
- The settings overlay moves on the rebindable navigation keys rather than hard-wired arrows, so `[navigation]` in `keymap.toml` says what walks the list.
- Steer the attract band while it is shown: arrows send it, `>`/`<` (or `.`/`,`) change speed, `+`/`-` (or `=`) widen and thin it, further per press while held. The keys live under `[attract_moving_band]` so a later animation binds the same keys to its own meanings, and are live when the screen is fully shown or was asked for with `a`.
- `a` shows the attract screen on demand, replacing the grid rather than drawing over it, with `attract` in the status line; the panes come back once the strip has faded out.
- On macOS, an idle attract screen draws the desktop behind the window, excluding the emulator windows and following window movement, once Screen Recording is allowed.
- When a cell ancestry block is squeezed below three rows, keep the nearest ancestor and mark the omitted prefix; with more room retain its outer head and nearest tail around an elision.
- Rows tied on start time read by pid, so a cargo draws above the cargo it launched.
- A pid with no family is drawn in the ordinary text colour rather than the column headers' own, where it disappeared.
- Family colours stay clear of the column-header and error colours, measured against the theme in force rather than fixed at startup.
- `f` holds the whole display still and lets it go again, with `frozen` in the status line. The scanners keep going and their output is discarded, so letting go shows what is running then.
- A `parent` column beside `pid` names the nearest ancestor the cell actually draws -- never the pty and shim the capture opened. A pid with cargo under it is drawn in a colour of its own, and every `parent` cell pointing at it shares that colour, handed out against the families on screen from the solarized accent set.
- The summary cell's top border reports what sccache is doing -- hit rate, hits and misses, disk against the eviction ceiling -- only where a server is already running, with fields dropping out in order as the cell narrows.
- How far along a compiling invocation is, from cargo's own unit counter, drawn on the working-directory heading so it costs the table no width.
- Capture cargo's output through a shim: `cargo-tile install` moves each toolchain's real cargo aside, runs it under a pty and mirrors output to `/tmp/cargo-tile/`. `status` reports what stands in front of each toolchain, `uninstall` undoes it.
- Answer to `cargo tile` as well as `cargo-tile`.
- Report progress for runs with no terminal, by asking cargo for the bar it would otherwise draw only for a tty.
- Say when a command is `blocked` on another cargo's build-directory lock, which from outside looks like a build that has not reached its first unit.
- `commands.hidden` hides listed cargo commands and their descendants from cells, summary rows and totals, whether idle or busy.
- List `commands.hidden` in the settings overlay, and write the config file at startup where it does not name every setting.
- A `cpu` column: the whole command's share on `top`'s scale, settled over a two-second window and held a second at a time.
- Head a command cell with its retained parent chain, outermost first and indented by level. Leave out pass-through processes except the foot, and use the cell rows left after its table, eliding the chain when allocation is smaller than its full demand.
- Write along each cell's foot what its contents ask for against the size it was given -- `content rows: ##  r/c: ##/##` -- green while it fits, red once it does not.
- Report test progress as well as build progress: `cargo nextest run` counts tests the way cargo counts units, and the heading says which count is on screen. Runs with no terminal read the count from nextest's per-test lines.
- The settings overlay's two Commands lists are typed in: Enter opens `excluded` or `hidden` as text, entries separated by commas or spaces, Enter again writes `config.toml` and applies it on the spot -- the scan picks up `excluded` on its next pass -- and Esc leaves the list as it was.

### Changed

- Space pauses and resumes the display. The status bar shows `paused` while updates are paused.
- Command cells use a plain border. The account and directory occupy body row 1. The optional progress reading follows.
- A command cell names only its account and directory in its top border, as in `┌ [natepiano] ~/rust/hana ─`; its build or test progress is the first body row, above its process table.
- Skip equal tile frames while preserving content fades and appearance changes.
- Hidden cargo commands stay hidden while busy, including nested subtrees and their readings; the setting is renamed to `commands.hidden`, with `hidden_when_idle` accepted as a fallback.
- A nested cargo borrowing an unverified driver capture leaves the reading in the driver's cell heading and on its summary row, once per invocation.
- Command tables choose one column set per frame, reserving any state slot in every table so `cpu`, `mem` and `runs` stay aligned. Optional columns leave before a subcommand is cut, including blocked commands, release profiles and Long view; argument tails yield before resource columns, `start` and `dur` leave together, and state leaves before parent. Short command words and their argument marks wrap within the column, including when the mark needs its own line.
- A command cell keeps its invocation progress in its heading; children sharing an unconfirmed capture never repeat the reading, and summary rows show only their own invocation progress.
- Narrow mixed-account summaries retain complete directory segments, dropping each account's tags together when needed.
- Short commands cut on the last visible row drop whole trailing words and keep the argument mark separated from the subcommand.
- Fully drawn Short command cells retain the two row-end cells when the shared reservation would shorten a whole profiled command name.
- Command cells share continuation clearance before allocation probes and reuse solved layouts and wrapped rows for measurement and painting.
- Narrow Long summaries keep command names ahead of state readings.
- Empty compiler and runs slots give their width to commands that would otherwise be cut.
- Continuation marks remain inside the buffer while panes move.
- A summary that hides directories uses any remaining row for a separator between the directories it draws.
- Tables reserve row-end cells only when their frame grid hides process rows; a cut command and later hidden rows keep separate marks unless a Long command needs their shared edge space to retain memory.
- A narrow summary keeps command names before progress readings when both columns cannot fit.
- Missing memory, compiler and run readings leave blank cells; an unreadable memory total leaves no entry in the summary foot.
- Toasts use room below the summary when their columns overlap it and keep their original area in other columns.
- Empty state slots in command tables reserve the frame's column offsets while their headers stay blank.
- Tables reserve the hidden-row mark's cell before fitting, so adjacent counts remain whole.
- A hidden child's compiler count joins its drawn ancestor before compiler columns are selected.
- Summary progress readings appear once beside their command rows; command cells keep their heading gauges.
- State readings and their title align at the percent sign.
- Short ancestry marks hidden lower levels separately from cut executable names and walk limits, and a wholly hidden ancestry leaves the parent pid in its table.
- A Long ancestry cut fills its final row and places its mark after the last drawn character.
- Short command names keep whole subcommands and spaced argument marks before wrapping between words.
- Readable headings of one account use the same account-tag form within a table; other accounts and unreadable-directory labels retain their identification.
- Driver rows name the dispatched process, and parent pids without a table row use plain ink.
- Hidden process rows are marked at the row's right end in both views.
- Toast placement and its cleared gap preserve the summary foot and count.
- A column's spare rows restore summary separators before remaining unused above a cell's foot.
- CPU cells stay blank until a measurement is available.
- Whole column-width words wrap intact, and a later slash takes the break before an earlier hyphen.
- Summary and command cells show equal numbers when they represent the same contributors.
- CPU, memory and compiler readings include only a row's own contribution and descendants without another drawn row; a cut transfers hidden contributions to their nearest drawn ancestor.
- Commands keep their own progress, profile and parent order; Short view names the session runner, ancestry cuts stay inline, and metadata columns retain their session widths.
- Built-in grid inks meet their contrast floors, pid families use at least five distinct hues clear of table semantic inks in each theme, finished rows stay readable through the first half of their fade, and cell and summary foot readouts fade with their contents.
- The capture toast explains progress reporting in plain words and highlights `cargo tile uninstall` on one line.
- Command cells share column widths across each frame, keep compiler and runs beside the command, leave the right frame clear, and label only columns with visible values. Summary and command tables share column drops that keep command names whole, and shortened directory headings fit their terminal-cell width.
- In `cells`, the grid shows command cells whenever they meet their size floor, and summary rows that do not fit go to its hidden-rows count; `summary` always shows it alone.
- The summary stays at its current grid depth when it is no more than half a position short and the cells in its column can spare the rows, and cells hiding rows receive available column height before a shorter cell gains a blank trailing row.
- Vertically cut tables fill the last command line before its `…`, and use an inter-directory blank row for the next heading and process when those rows would otherwise be hidden.
- Toasts stay inside the tile frame, and shortened ancestry always marks its cut and uses the rows available to it.
- Directory headings keep the project end of the path before its account when both do not fit, retain a whole final component when its marked tail fits exactly, and use `…` whenever text is left out.
- Ancestry and command text use `tui_pane`'s shared boundary-aware wrapper, keeping path and flag punctuation with useful text; a height cut ends in `…`, and an ancestry level too narrow for its command shows its pid alone.
- Command tables tighten their column gaps before wrapping a command that would fit on one line with the recovered cells.
- Toasts stay above the status line, grow to the body wrapped at their drawn width, carry one cell of padding on each side, take the full width when little would remain beside them, and mark a body cut by available height with `…`.
- Default Dark uses an RGB status-bar ground on which its default, title, accent and secondary xterm inks all meet 4.5:1 contrast.
- Default Light uses a darker title ink so status-line text meets 4.5:1 contrast wherever the built-in theme supplies both RGB colours.
- Command cells have a 40-cell floor; a window too narrow for the grid shows the summary alone until the cells fit again.
- Command cells have a six-row floor; commands without room for a full cell stay in the summary until one fits.
- Mark tables when rows or wrapped command lines are cut, and give command text the cells left by empty compiler and runs columns.
- A narrow summary keeps each value whole or marks its cut with `…`; a shortened directory keeps the end of its path, and its memory foot is whole or absent.

### Fixed

- Compiler wrapper rows name their frontend and crate; command rows retain their process, argument pairs, directory, and toggle state.

- Expanded cells keep their column header above scrolled rows. The row range excludes the pinned header.

- Moving command cells keep toast cards clear of the visible summary footer. Global keys work before the first expanded frame.

- Expanded cells retain focus and live commands during resize. The mouse wheel scrolls the expanded cell. Status hints keep their colours and spacing.

- Settings: a key pressed before the first settings draw moves the selection, and a row change ends an open edit.
- Hidden arguments no longer produce `…`; only a real text cut does.
- Numeric summary values align on their right edge, including CPU percent signs.
- Wrapped commands keep a flag and its value together, such as `-D warnings`.
- In `cells`, busy command cells no longer switch the grid to the summary alone; summary rows that do not fit beside them go to its hidden-rows count.
- A tile entering a column waits for its first body row before drawing its border, so the column foot never shows two stacked rules during motion.
- Grid motion no longer leaves an empty row above a cell's foot while that cell hides content.
- Vertically constrained tables either keep every directory gap or yield them all, leaving any spare rows together above the foot.
- A whole command that exactly fills its column keeps its last letter when later table rows do not fit; when a row is free below it, the last word and continuation mark move there.
- `appearance.mode = "auto"` follows the system's light or dark setting from the first frame and while cargo-tile runs, so the summary's memory total and the rest of the light theme stay readable on a light terminal with transparency on or off.
- Cells moving between columns no longer leave an unpainted ring, flash an interior row back to the screen ground, open a blank arrival slot or write their contents over a column border when the background is opaque. Touching cells and columns keep one shared separator throughout every grid motion. A closing column keeps every cell at its starting height while it narrows, including below a widened summary, and every moving cell keeps exactly one title visible.
- With `p` spelling command lines out, a cell whose chain holds a very long command line -- a `python3 -c` script, say -- no longer takes seconds a frame, which held up every key until the frame finished. Fitting the chain to its cell measured the whole chain again once per spare row; it now measures at most once per step of the chain.
- A cargo run with no terminal no longer hangs on macOS once cargo has exited. The shim passed stderr to `tee` through a named FIFO, and now and then `tee` never saw its end-of-file; an anonymous pipe has no such rendezvous to lose. The shim borrows two closed descriptors from 3 to 9 to route around the pipe, leaving any the caller hands cargo open; a caller holding all but one of them, or running cargo with stdout closed, gets cargo uncaptured.
- Running several instances at once no longer kills the desktop backdrop: each display is captured through one persistent multi-client ScreenCaptureKit stream that excludes the terminal's own windows.
- An ordinary start no longer reports a stalled desktop capture -- a first capture of a display can take seconds, so the screen waits. The notice remains for a worker actually abandoned and replaced.
- The attract screen's notice names the real cause: the Settings instruction appears only where Screen Recording is denied.
- A favorites row the parser cannot read can be deleted even when unchanged rows move around it; a row whose contents changed or whose locator became ambiguous is refused with a message rather than deleted wrongly.
- A wedged desktop capture no longer strands the backdrop: an attempt is given up after five seconds and a worker missing a second deadline is replaced, up to three times since its last result.
- Toasts repaint from the framework's next-visual-change deadline, so an expiring toast no longer holds the app awake.
- The attract screen comes on when the grid goes idle: settling which window the app is drawn in asked ScreenCaptureKit from the drawing thread, seventy milliseconds a call, so the first seconds of a run drew no frames at all.
- The display no longer freezes on startup: the window-position query and the keyboard thread both read the terminal, and losing the race for one byte parked the app in a read nothing was coming for.
- Capture logs are deleted once their run ends. The directory had reached 60,872 files and 426 MB, costing a 166 ms `read_dir` per scan and leaving 27% of pids carrying an older run's log.
- The frame log records what the attract screen decided -- roster, reader, whether a capture arrived -- so a screen that never comes on says which it was.
- The attract screen says when it has no desktop to draw after a ten-second grace period, rather than silently drawing nothing; a replaced capture worker is reported immediately.
- A run reads the log named by its verified capture generation rather than whichever the directory listed first; competing generations are reported as ambiguous instead of choosing the newest log for the pid.
- A finished build stops reporting the reading it stopped at: cargo's own `Finished` past the counter retires it, while a counter past that one is a test runner's and still stands.
- A run stops reading as `blocked` once its lock comes free: the wait counts only while it is the last thing written, and waits on the package cache no longer show at all.
- A cell's process chain is drawn to the row count it asked for, shortened only where the grid gave the cell less than it asked for.
- The attract screen finds iTerm2's windows again: `TERM_PROGRAM` names a bundle, `iTerm.app`, and the `.app` was compared as part of the name, matching nothing.
- The attract screen falls back to the nearest display, not the primary, when the window's centre lands on no display.
- The moving-band screen draws the desktop across the whole of each cell rather than through the character's ink alone.
- The attract screen draws at the right scale on a Retina display: the terminal reports its text area in pixels where everything it is measured against is in points, so every cell came out twice its size.
- The attract screen no longer leaves its bottom row unpainted when the window stands the display's full height.
- The attract screen draws the desktop behind its own window rather than a sibling terminal window of the same size, which titling both windows yourself used to defeat.
- The drifting screen no longer reads as grey bars over the desktop: the whole cell carries the desktop's colour, with the character standing brighter in it.
- The attract screen no longer draws the desktop from behind another application's window, which an emulator hosting its sessions in a server process used to leave it doing.
- The grid no longer re-reads the whole capture directory several times a second: a registration whose process is gone is cleared away, where one stale file had every log since the last reboot read on every scan.
- The attract screen draws the display the terminal is on rather than the primary: window and display positions were being read in two different coordinate spaces.
- The attract screen no longer follows another application onto its display. The window is found by the number it was pinned at startup, and the terminal emulator's own windows are left out of the capture.
- The attract band no longer leaves a run of empty grid down the window while both edges fray: every offset begins its lap somewhere else.
- The attract screen finishes handing the terminal over instead of turning around part way, and comes back only once the grid has stood empty for a few seconds.
- The attract screen takes its steering keys once it is what the display is showing, not only when asked for with `a`; an arrow used to reach a focus ring nobody could see.
- A cell no longer asks for rows it goes on to elide: the demand measures through the same fit the draw uses.
- A command too wide for its cell wraps down the process chain instead of being cut at the edge, breaking at whitespace and indenting to the column the command started at.
- Cells no longer exchange places when the order changes: an overtaken cell closes and comes back in behind the one that passed it.
- `a` puts the attract screen away over an empty grid, rather than being overruled on the same frame by the roster.
- Hold the render loop to a fixed schedule rather than restarting the interval from the top of each frame, which alternated the period by several milliseconds.
- Stop forcing a full-screen repaint every two seconds while the attract screen is up, which read as a tear; one fires as soon as the strip leaves.
- The attract band no longer jumps once a second or draws the desktop behind a different window: two same-size windows cannot be told apart by size, so the window is settled once from its terminal-reported position, with a unique marker title as fallback.
- The attract band no longer stutters once a second: where the window stands is asked from its own thread rather than queued behind the display capture.
- Bring the grid back when the attract screen finishes leaving, rather than leaving the panes empty until something unrelated asks for a repaint.
- Let go of a frozen display without the attract band jumping forward: it now stands still for as long as the display does.
- Order the cells by when the work in them started, the order every table already reads in, so a `cargo port` open since the morning sorts by the run inside it.
- Wait out the rest of a frame after drawing one rather than a whole fresh interval on top of it, which made the period a different length every frame.
- Say `blocked` for the checks rust-analyzer issues: the shim drops `--quiet` from a `--message-format=json` run with no terminal, leaving stdout byte for byte what the caller parses.
- Report a nested cargo's wait on its own row: every row now reads the nearest capture at or above it.
- Read a process's parent from the kernel where sysinfo left it unset, so a cell's chain no longer stops at `/usr/bin/login` -- which is root's, and whether the chain stopped there was a race.
- Report the state of an invocation the lead command is driving, not just the lead’s own. A row with no registered capture at or above it stays blank; a nearest empty or unreadable capture is not replaced by a farther reading.

### Changed
- A summary too long for its cell takes the next cells of its column, pushing command cells on, and gives them back once it fits; at the fit limit it is clipped as before. With `widen_summary` on, it widens over the columns its depth opens.
- `scripts/install-desktop-entry.sh` installs cargo-handler's desktop entry too, for a binary named `cargo-handler` or when passed `--crate cargo-handler`. With no arguments, a binary, or a binary and an entry name, it installs cargo-tile's entry exactly as before.
- `config.toml` is read, restated and saved by `tui_pane`'s `LoadedConfig`, and the theme is installed by `tui_pane::install_theme`; the file's sections, keys, key order, defaults and parse-error text are unchanged. The status line's styling and its `frozen`, `attract` and `tree` notes, and the keymap and `?` overlays, are drawn through `tui_pane` with the same text and colours. The settings overlay's rows, stepping, popup sizing and navigation scope come from `tui_pane` too (`SettingsRows`, `step_framework_setting`, `draw_settings`, `SettingsNavigation`), and `tiles.initial_rows` is its `InitialRows`; the rows, labels, values, widths, order, the save on every step and the `[navigation]` keymap table are unchanged. The terminal setup and restore, the frame loop, the key dispatch order, the restart and the iTerm2 profile switch run through `tui_pane::run_terminal`; frame pacing, resize handling, the restart's arguments and messages, and the frame log's byte counts are unchanged. The frame log times `tui_pane`'s `FramePhase`s and writes its notes through the runner's `FrameProbe`; `CARGO_TILE_FRAME_LOG`, the file's lines and their column order are unchanged. The freeze state, the grid's fade toward the colour it is painted on and the attract screen's ground colour come from `tui_pane`'s `Updates`, `fade_to_background` and `attract_ground`, with the same colours. The attract screen's controller, its three key scopes, the undo toast and the backdrop notice line now come from `tui_pane`'s `Attract`, `MovingBandPane`, `MovingTextPane`, `PixelatePane`, `undo_attract_replacement` and `draw_backdrop_notice`: timing, fades, frame pacing, keys, `keymap.toml` table and action names, toasts and notice text are unchanged. Favorites are read, saved and deleted by `tui_pane`; `favorites.toml`'s location, keys, spellings and row order, its lock, and the refusal texts are unchanged. The favorites overlay, its `[favorites]` keys, the `ctrl-s`, `ctrl-o` and `m` globals and the removal fade now come from `tui_pane`'s `FavoritesOverlay` and its helpers; the table, its keys and defaults, its notices and toasts, and the favorites file are unchanged. The attract screen's layers are drawn by `tui_pane`'s `draw_attract_layers`, and the frame log's `FrameProbe` supplies the unavailable-capture notice that names `CARGO_TILE_FRAME_LOG`; the frame and the notice text are unchanged.
- The tile grid and its drawing now come from `tui_pane`'s `TileGrid` and `draw_tile_grid`, keyed by invocation, and so do its clicks and Tab (`TileGridHost`, `TileGridPane`, `handle_tile_click`) and the frame's toasts and framework overlays (`render_toasts`, `draw_framework_overlay`). Layout, motion, borders, the rows readout, keys, clicks, Tab, the order the frame's toasts and overlays are drawn in, and `keymap.toml` names are unchanged.
- Saving a favorite says whether it added a row or refreshed an existing one's timestamp.
- The favorites footer offers only what the current selection can do, so `enter` is not advertised with nothing selected.
- The moving-band screen paints the desktop into every cell it has a sample for and fades the strip's edges into it.
- `x` no longer appears in the global-shortcuts list; it still dismisses and is still rebindable.
- App-owned modals consume every key and click ahead of framework overlays and the grid, which close through their own toggle or cancel binding.
- The moving-text screen's fast and slow runs of lines merge into one another rather than meeting at a hard edge.
- The moving-text attract screen starts a quarter slower.
- The moving-text screen draws its bands at varying thicknesses, so the field reads as a field instead of a ruled grid.
- The attract screens ask for thirty frames a second rather than one per poll; a frame is every cell of the window, parsed by the terminal.
- The drifting screen's fast and slow runs travel along the field at half a line a second rather than standing where they were dealt.
- The attract screen's fade takes about twice as long, so `a` reads as the screen changing hands rather than a cut.
- An attract screen requested to replace the grid arrives and leaves over bare panes: the grid keeps its frames and loses its contents for the length of the fade, so the band has a background to settle into.
- `initial_rows` says how tall the grid grows in a single column before arranging itself into a square, rather than how many rows a column fills before the next opens.
- Draw every reading on the working-directory heading and nowhere else; the `state` column now says one thing, `blocked`, and joins the table only when a row is waiting.
- Tab and Shift-Tab walk the tile grid cell by cell in the grid's own order, wrapping at either end, where the arrows read rows and columns.
- Fade a finished row into the cell it stands on rather than switching it to grey, with the heading and labels travelling with the least-faded row.
- Give a cell out of room the space its neighbours are not using, from either side, rather than dividing every column evenly. A cell keeps what it grew to until another cell encroaches; where the room does not go round, the summary is served first in its column and the focused cell receives the remaining spare rows next.
- Keep the summary's command line to what says something about the work: `--manifest-path`, `--message-format` and `--color` go, everything naming what is built stays, and anything past a bare `--` passes through untouched.
- Order the working directories in a cell by when their work began rather than by name, and the rows under each the same way.
- Give the summary one row per visible command.
- Gather the summary by working directory rather than by command, so a directory where one build holds the lock and others wait reads as a single block.
- Count what a cell actually draws when working out what it asks for, wrapping included and through the same table layout the draw uses.
- Hold the summary cell's title off the corner glyph, with a space ahead of the word.
- Wrap a command line too long for its column instead of cutting it off at the edge.
- Close a cell by having the grid come together over it, rather than trading the hole through every cell after it.
- Draw a cell crossing between columns in the columns as they stand partway through the move.
- Keep a cell carried by a closing column from travelling up or down as that column is pushed off the edge.
- Give a heading's reading a tenth of a percent past a hundred units, where a whole number would sit still for several units at a time.
- Rename the `sub` column to `runs`.
- Put `command` ahead of `compiler` and `runs` in a command's own cell, so the command line starts in the same column as in the summary.
- Leave observed `compiler` and `runs` counts out of the summary, where a row stands for a whole command; retain their columns when the measurements are unavailable.
- Start the working-directory headings and their rows one space in from the cell border rather than two and four.
- Reject arguments that are not a subcommand; 0.1.0 parsed no command line at all.
- Head a command's own cell with the directory the command itself runs in, so a test run's per-case temporary directories no longer push the run being watched below the fold.
- `commands.hidden` defaults to `["port", "handler"]`, and the capture shim passes `cargo handler` through uncaptured alongside `tile`, `port` and `berth`.
- A command the shim passes through uncaptured is headed by the account its process runs as, and shares one heading with that account's captured runs in the same directory instead of drawing a second, bare one.
- The settings overlay gives each capture account one summary line, and adds lines under it only for what needs attention, rather than spelling out every association.
- Giving the grid back from an attract screen asked for with `a` returns it to the idle timer: over an idle grid the attract screen comes back after the usual quiet seconds, rather than staying away until asked for again.

### Notes
- The grid installs or repairs capture shims on startup unless capture.auto_install is false. Query invocations, the workspace terminal UIs and proven nested cargos pass through uncaptured; JSON runs without a terminal preserve stdout while dropping quiet flags so stderr reports lock waits.
- A `--message-format=json` run is captured down the no-terminal path, which mirrors stderr alone, so the JSON on stdout reaches its caller byte for byte.
- The shim publishes itself as `CARGO`, which keeps `cargo-clippy` and `cargo-nextest` coming back through it.
- A run already going cannot be captured; installing during a build is otherwise safe, since a running cargo holds its binary open.
- `rustup update` replaces the shim with a fresh cargo. Running `cargo-tile install` again repairs it, and is safe to repeat.
- The shim is POSIX `sh` and takes either `script` implementation, both told to flush the log on every write.

## [0.1.0] - 2026-08-21

### Added

- Establish cargo-tile as the starting point for a new `tui_pane` application, tagged `app-template-v1`. The crate is a complete TUI with no application in it: framework globals, the settings / keymap / global-shortcuts overlays, live theming, a status line, restart in place, demand-driven rendering, and input on its own thread. See `docs/tui_pane/as-built/app-template.md`.
- Edit key bindings from the keymap overlay: Enter on a row captures the next keypress, checks it against every binding in force, writes `keymap.toml`, and reloads. The `?` overlay hands off to the same editor with the selected row already open.
- Show the cargo invocations running on this machine, one row per invocation, grouped by the working directory they were started from and ordered by path. A process is classified as cargo by its argv rather than its process name, so a wrapper or a renamed binary is still attributed correctly, and a start-time tie between two candidates resolves toward the newer pid.
- Tile the pane into an animated grid of cells, one per running invocation. The layout is a pure function of the cell count, growing by greedy fill up to `initial_rows` squared and then toward the next square. A cell moving between columns is drawn as two placements -- the piece leaving the old column and the piece arriving in the new one -- so it reads as sliding rather than jumping, and transition progress is fixed-point so the animation is deterministic. A command finishing in the middle empties its cell and the grid closes up around it, with focus following its cell.
- Show the running cargo-tile version in the pane title.
- Own theme content in the app rather than the framework: the crate ships its own theme variants, and its grid draws on the shared pane border in the inactive shade regardless of focus.
