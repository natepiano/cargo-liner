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

#### Work Order

**Goal:** The two config watcher tests that write the file in place cannot see a half-written file, so each passes on every run on the Mac and on Linux.

**Spec:**

Cause (bug I504): `std::fs::write` opens the file with `O_TRUNC`, then writes. The truncate is its own vnode change, so kqueue wakes the watcher before the write. When the watcher reads between the two calls, it reads an empty file. An empty file parses as the default config, so the watcher sends `Valid(Clear)`, not `Valid(Strong)`. The assert at `word_click_tests.rs:937` then fails. `config_watcher_reports_each_atomic_replacement_and_a_later_in_place_write` has the same race, but it writes `clear`, the default, so the wrong update matches by chance.

Repair:

1. Add one test helper beside `replace_emphasis` (`word_click_tests.rs:858`):

   ```rust
   /// Rewrites the emphasis in place with one write call and no truncate, so a watcher
   /// reads either the old text or the new text, never an empty or partial file.
   fn overwrite_emphasis(path: &Path, value: &str) -> TestResult
   ```

   - Build the same text as `replace_emphasis`: `"[word_highlight]\nemphasis = '{value}'\n"`.
   - Read the current length with `std::fs::metadata(path)?.len()`. Return an error that names both lengths when the new text has a different length. Equal length makes a truncate unnecessary.
   - Open with `OpenOptions::new().write(true).open(path)` (no `truncate`, no `create`), then call `std::os::unix::fs::FileExt::write_at(&file, bytes, 0)` once. Return an error when it writes fewer bytes than the text. Do not use `write_all`: it can loop into several calls.
   - POSIX makes one `write` on a regular file atomic for a `read` on the same file, so the reader sees all or none of it.
2. `config_watcher_rearms_after_its_symlink_target_returns`: replace the `std::fs::write` at :936 with `overwrite_emphasis(&config.target, "strong")?`. `subtle` and `strong` have the same length.
3. `config_watcher_reports_each_atomic_replacement_and_a_later_in_place_write`: the file holds `subtle` or `strong` after `check_config_replacements` (`CONFIG_REPLACEMENTS` decides which). Replace the `std::fs::write` at :897 with `overwrite_emphasis` to the other value of the same length, and assert that value. `clear` has a different length, so it cannot be the in-place value. Choose the value from the last replacement in code (the cycle in `check_config_replacements`), or make `check_config_replacements` return the last emphasis it wrote. Keep the step text that names the in-place write.
4. Do not change any other test or any file under `config_watch/`.

**Files:**
- `crates/cargo-handler/src/render/word_click_tests.rs` — add `overwrite_emphasis`; use it for the two in-place writes.

**Workers:** 1 writer; one file, nothing splits.
- `impl` — `crates/cargo-handler/src/render/word_click_tests.rs`

**State:** none

**Constraints from prior phases:** none.

**Acceptance gate:**
- `bash ~/.claude/scripts/direct/verify.sh lint cargo-handler`
- `bash ~/.claude/scripts/direct/verify.sh test cargo-handler` on natedev.
- The same suite on the Mac through the build queue, with `config_watcher_rearms_after_its_symlink_target_returns` and `config_watcher_reports_each_atomic_replacement_and_a_later_in_place_write` passing.
