# config-watcher-in-place-write

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** The cargo-handler config watcher tests make each in-place write in one write call, so the watcher can never read a half-written file and the Mac test `config_watcher_rearms_after_its_symlink_target_returns` passes each time.

> **As-built disposition:** none — the test helper's doc comment records the rule.

## Delegation Context

- **Project:** cargo-handler — the terminal handler. This plan changes only its config watcher tests (List 3043, bug I504).
- **Project started:** 2026-12-17T11:30:08.009+00:00
- **Stack:** Rust 1.100.1; kqueue vnode watch on macOS (`crates/cargo-handler/src/config_watch/macos.rs`); `notify` on Linux.
- **Layout:** `crates/cargo-handler/src/render/word_click_tests.rs` holds the config watcher tests. `crates/cargo-handler/src/config_watch/` holds the watcher.
- **Key files (line numbers are origin/main fae37ae7e):**
  - `crates/cargo-handler/src/render/word_click_tests.rs` — `replace_emphasis` (:858, atomic replace by rename), `config_watcher_reports_each_atomic_replacement_and_a_later_in_place_write` (:890, in-place `std::fs::write` with `clear` :897), `config_watcher_rearms_after_its_symlink_target_returns` (:915, macOS, in-place `std::fs::write` with `strong` :936, assert :937–940).
  - `crates/cargo-handler/src/config_watch/word_highlight_updates.rs` — `ConfigFileReading::publish` (:176) reads the whole file at each change and sends an update when the text changed. Read only.
  - `crates/cargo-handler/src/config_watch/macos.rs` — `watch_changes` (:133) wakes on `NOTE_WRITE | NOTE_EXTEND | NOTE_ATTRIB | ...` and calls `publish`. Read only.
  - `crates/cargo-handler/src/config.rs` — `WordHighlightEmphasis` (:302); `Clear` is the default. Read only.
- **Test lanes:** none. The tests are unit tests in `src/`.
- **Build:** `bash ~/.claude/scripts/direct/verify.sh check cargo-handler`
- **Test:** `bash ~/.claude/scripts/direct/verify.sh test cargo-handler`
- **Lint:** `bash ~/.claude/scripts/direct/verify.sh lint cargo-handler`
- **Invariants:**
  - No added wait, sleep or retry loop in a test (showrunner, List 3043).
  - The watcher code does not change. An editor's in-place save also truncates first; the watcher then shows the default for one update and the saved value at the next. That is correct behavior for an empty file.
  - Prove the repair on the Mac through the build queue.

## Phases

### Phase 1 — In-place writes in the config watcher tests are one write call  · status: done

#### As-built

- Cause of bug I504: `std::fs::write` truncates the file, then writes. kqueue wakes the watcher on the truncate. A read between the two calls sees an empty file, which parses as the default emphasis `Clear`.
- `overwrite_emphasis(path: &Path, value: &str) -> TestResult` rewrites the emphasis in place with one `FileExt::write_at` call and no truncate. It returns an error when the new text length differs from the file length, or when the write is short.
- `EMPHASIS_CYCLE` holds the strong/subtle cycle. `check_config_replacements` and the in-place step of `config_watcher_reports_each_atomic_replacement_and_a_later_in_place_write` both use it.
- That test writes the value after the last replacement and asserts it, so an empty-file read cannot match.
- `config_watcher_rearms_after_its_symlink_target_returns` writes `strong` with `overwrite_emphasis`.
- The watcher code under `config_watch/` is unchanged.

**Files:**
- `crates/cargo-handler/src/render/word_click_tests.rs` — `overwrite_emphasis`, `EMPHASIS_CYCLE`, and the two in-place watcher tests.

**Gotchas:** A test in-place write must keep the text length equal. `clear` has a different length from `strong` and `subtle`, so it cannot be an in-place value.

**Ruled out:** A wait, sleep or retry in the test. A watcher change: an editor's truncating save shows the default for one update, which is correct for an empty file.
