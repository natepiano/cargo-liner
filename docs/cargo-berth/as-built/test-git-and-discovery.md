# cargo-berth: test git and worktree discovery

## What it is

Every git a cargo-berth test starts runs with git's auto maintenance off. Porcelain git starts a detached `git maintenance run --auto` when it finishes, and on git 2.55 that child still writes in the repository after `git commit` returns: it raced `RepositoryTemplate` copies and could delete a pack another commit was reading. Separately, worktree discovery skips a `.git` that is not a git directory and honours `GIT_CEILING_DIRECTORIES`, so a test that runs `cargo-berth` outside any repository does not depend on what sits above TMPDIR, an empty `/tmp/.git` included. Every test also runs in a private scratch root, and a test that leaves a path there fails with its own name.

## How it works

### Test git with auto maintenance off

All of it lives in `crates/cargo-berth-test-support` (`publish = false`, a dev-dependency of `cargo-berth`).

- `git_driver.rs`:
  - `AUTO_MAINTENANCE_DISABLED_CONFIGURATION` is the const table `[("maintenance.auto", "false"), ("gc.auto", "0")]`.
  - `pub(crate) fn disable_git_auto_maintenance(&mut FixtureCommand)` sets it as `GIT_CONFIG_COUNT=2` with fixed slots `GIT_CONFIG_KEY_0`/`_1` and `GIT_CONFIG_VALUE_0`/`_1`. It replaces an ambient `GIT_CONFIG_COUNT` instead of appending to it, so the test process's own overlay does not carry into test processes.
  - `pub fn fixture_git_command() -> FixtureCommand` is `FixtureCommand::new("git")` with the setting applied, re-exported from `lib.rs`. Every unit-test git helper in `crates/cargo-berth/src` builds on it: `git/fixture.rs` `run_git`, `board/test_support.rs` `git`, `gate/rewrite.rs` `git_output`, `worktree/liveness.rs` `run_git`, `ledger/test_support.rs` `scratch_repository`, and one-off commands in `reconcile.rs` and `git/reachability.rs`.
  - `pub fn git_command(executable)` builds on `fixture_git_command`, names the built binary in `CARGO_BERTH_EXECUTABLE` and clears `CLAUDE_CODE_SESSION_ID`. Every `GitDriver` method reaches it through `prepare`. Its doc records the detached-maintenance races.
  - `GitDriver::stdout` answers `rev-parse` of `HEAD`, `main` or `integration` (short or full name) from the loose ref files or `packed-refs` without starting git (`fixture_reference_read`). Any other expression, or a ref it cannot read, starts git.
- `fixture_command.rs`: `FixtureCommand` wraps a private `std::process::Command`. `spawn`, `status` and `output` take the shared spawn lock (`with_spawn_lock`, the same lock product code uses; see [check-under-load.md](check-under-load.md)), and `output` uses the bounded child runtime. Test support starts every fixture command through it, so no fixture child forks during another command's pipe setup.
- `berth_command.rs`: `berth_command(executable) -> FixtureCommand` applies `disable_git_auto_maintenance` to the `cargo-berth` under test.
- `repository_template.rs`: the `RepositoryTemplate::build` field doc requires the build to return with no process it started still running in the root, and names `git_command`, `GitDriver` and `berth_command` as the way to start them.

The setting travels through the inherited environment. Git hands it to managed hooks. cargo-berth's own git (`git/command.rs`) strips only `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR` and `GIT_PREFIX`, and its retention-ref hook suppression appends after an inherited `GIT_CONFIG_COUNT`, so the gate merges and rebases a test's `cargo-berth` runs also start no maintenance.

`commit_starts_no_background_maintenance` (the `git_driver.rs` test module) runs `git init` and an empty commit through `fixture_git_command` with `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`, traces the commit under `GIT_TRACE2`, and asserts that no `child_start` line names `maintenance`.

### Fixture cache and scratch roots

The Change T setup failed when two `init` children and two `claim` children reached the 30 s deadline under build-disk load. A complete fixture cache occupied 153.7 MiB for 261 templates and their shared files. The largest measured template occupied 1.61 MiB before restore.

- `fixture-storage.sh` selects `/dev/shm/cargo-berth-<uid>/<device>-<inode>/build-<key>` on Linux. The device and inode identify the Cargo target directory. The key identifies the executable artifacts in the Cargo profile and its `deps` directory. Creating a key requires 500 MiB free on writable, executable tmpfs. Each disk run builds its templates again in a new private temporary directory (List 6136).
- The scripts use `TMPDIR` or `/tmp` for disk storage. Setup assigns the cache to nextest. Without setup, the wrapper owns the cache. A separate process checks the owner each second and removes the directory when the owner ends. The scripts leave supplied directories in place.
- Setup records each memory cache's canonical target path. It removes old keys from its own cache and removes caches for deleted target directories. Cleanup skips symlinks and caches in use. A later setup can remove skipped keys after the tests release their locks. At the measured size, 13 live targets retain about 2,000 MiB after cleanup. Private restores use more space while tests run.
- `setup-recorded-templates.sh` resolves the Cargo target from the builder path. It reports the storage path and gives the reason when it uses disk. It passes the selected cache to Rust in `CARGO_BERTH_FIXTURE_ROOT`. The builder publishes it for nextest. Builder listing files stay under the Cargo target so the setup script can find them before it selects storage.
- `check-test-scratch.sh` creates a mode 0700 `cargo-berth-test-*` root under the selected cache's `private` directory. It selects a cache from the test executable when nextest supplies no path. An explicit `CARGO_BERTH_TEST_SCRATCH_PARENT` still selects the scratch parent.
- The wrapper sets `TMPDIR`, `TMP`, `TEMP`, and `CARGO_BERTH_TEST_SCRATCH_ROOT` to the scratch root. It sets `GIT_CEILING_DIRECTORIES` to the canonical parent. Git stops discovery at that boundary.
- Setup and the wrapper use private `HOME` and `XDG_CONFIG_HOME` directories. They replace inherited Git config overrides with `GIT_CONFIG_SYSTEM=/dev/null`.
- `test_scripts_hide_system_config_from_git_and_gix` checks both scripts with a temporary system config. It checks that Git and the in-process reader cannot see the test value.
- The wrapper reports leaked paths with the test name and removes the scratch root at exit. It preserves the test's exit status and re-raises a terminating signal. `fixture_tempdir` uses the scratch root under the wrapper and the cache's `private` directory otherwise. Without a supplied cache, a direct test process creates one cache in `env::temp_dir()`. A separate shell removes it when the process closes its pipe, even after SIGKILL.
- Each failed setup worker reports its template name. The builder distinguishes a closed progress channel from the 120 s progress deadline. Fixture commands still run real Git and `cargo-berth` with the 30 s child deadline.
- `scratch_wrapper_names_leaks_and_preserves_clean_panics` checks both temporary directory APIs, exit status, and signal handling. `failed_template_build_names_the_template` checks the template name and the worker failure diagnostic.

### Worktree discovery

`crates/cargo-berth/src/ledger/worktree_context.rs`:

- `is_git_directory(&Path)` holds for a directory with a `HEAD` file and `objects/` and `refs/` directories.
- `DiscoveryCeilings(Vec<PathBuf>)` (private) holds ceiling directories, canonical except entries after an empty entry and entries that fail to canonicalize.
  - `from_environment()` reads `GIT_CEILING_DIRECTORIES` with `env::var_os`; unset is an empty list.
  - `impl From<&OsStr>` parses a path list as git does, through `env::split_paths`.
  - `impl FromIterator<PathBuf>` reads entries in order. A relative entry is dropped wherever it occurs, and so is every empty entry. Each absolute entry before the first empty entry is replaced by its `fs::canonicalize` result, or kept as given when canonicalization fails. The first empty entry ends canonicalization: every later absolute entry is kept as given. The code is a `take_while` over a `by_ref` iterator, then an `extend` with the remaining absolute entries. Non-UTF-8 entries follow the same rules. This follows git's `setup.c` `canonicalize_ceiling_entry`, except that git drops an entry that fails to canonicalize and cargo-berth keeps it as given.
  - `contains(&Path)` compares stored ceilings with canonical ancestor paths.
- `WorktreeContext::discover(dir)` calls `discover_with_ceilings(dir, &DiscoveryCeilings::from_environment())`.
- `discover_with_ceilings` canonicalizes the invocation directory and walks its `ancestors()`. Any directory other than the invocation directory that is a ceiling ends the walk before it is examined. At each examined directory, a `.git` passing `is_git_directory` is a main worktree, a `.git` file is followed through its `gitdir:` to a main or linked worktree, and anything else moves the walk up. An exhausted walk returns `LedgerError::RepositoryNotFound`.
- `from_registered_root`, for roots read from git's worktree registry, accepts any `.git` directory whose canonical path is the common git directory. It uses neither `is_git_directory` nor ceilings.

Module tests: `an_empty_git_directory_is_not_a_repository`, `discovery_stops_at_the_ceiling`, `a_ceiling_named_through_a_symlink_stops_the_walk`, `a_ceiling_after_an_empty_entry_is_kept_as_given`, `a_ceiling_that_cannot_canonicalize_is_kept_as_given`, `a_relative_ceiling_is_dropped`, `the_invocation_directory_is_examined_even_at_the_ceiling`, `a_ceiling_at_the_invocation_directory_does_not_stop_the_walk`, `a_ceiling_list_entry_that_is_not_utf8_leaves_the_other_ceilings`. `a_ceiling_after_an_empty_entry_is_kept_as_given` builds its list with `env::join_paths`; it, `a_ceiling_that_cannot_canonicalize_is_kept_as_given` and `a_relative_ceiling_is_dropped` read the private tuple field directly. `a_ceiling_after_an_empty_entry_is_kept_as_given`, `the_invocation_directory_is_examined_even_at_the_ceiling` and `a_ceiling_at_the_invocation_directory_does_not_stop_the_walk` compare `context.repository_root()` with `fs::canonicalize(repository.path())`. The bare-`.git` fixtures in `coordination_identity.rs` and `drift/execution.rs` create `HEAD`, `objects/` and `refs/`.

### Integration tests outside any repository

Four tests run `cargo-berth` in a temporary directory that must not resolve to a repository. Each sets `GIT_CEILING_DIRECTORIES` to that directory's parent on every `cargo-berth` it starts. That value replaces the scratch wrapper's ceiling for the child.

| Test | File | Where the ceiling is set |
| --- | --- | --- |
| `board_outside_a_git_worktree_reports_the_same_unreadable_facts_in_both_modes` | `tests/board.rs` | inline on its `berth_command` closure |
| `bare_repository_retains_repository_not_found_rejection` | `tests/ledger.rs` | inline, through the `GIT_CEILING_ENVIRONMENT` const |
| `an_unrecorded_binary_bypass_warns_without_blocking_the_ref_update` | `tests/gate.rs` | the `ceiling` parameter of `run_berth_with_input_and_environment` |
| `a_tool_call_outside_any_repository_states_nothing_to_the_hook` | `tests/hooks.rs` | `spawn_hook_verb_with_ceiling` for the hook, inline for the direct `drift --json` |

`spawn_hook_verb_with_ceiling` (`tests/support/reader_compat_hooks.rs`) sits beside the unchanged `spawn_hook_verb`; both call `spawn_hook_verb_for_discovery` with a private `RepositoryDiscovery::{Inherited, Ceiling(&Path)}`.

## Invariants

- Every git a cargo-berth test starts, unit tests included, directly, through a hook or through `cargo-berth`, runs with auto maintenance off. Test code starts git through `fixture_git_command`, `git_command`, `GitDriver` or `ledger/test_support::scratch_repository`, and `cargo-berth` through `berth_command`; never `Command::new("git")` or `Command::new(GIT_BINARY)`. One unit test breaks this rule (see gotchas).
- Every fixture command starts through `FixtureCommand`, under the shared spawn lock.
- Outside test code, only `git/command.rs` builds a git command, apart from the installation-configuration probe in `git/installation.rs`.
- A test leaves no path in its scratch root and none at a fixed path in a shared temp root.
- No fixture sets `maintenance.auto` or `gc.auto` per repository; the environment carries both.
- `RepositoryTemplate::build` returns with no process it started still running in the root. Template readers copy without a lock on that basis.
- Discovery always examines the invocation directory, a ceiling equal to it does not stop the walk, and the walk never moves up into a ceiling.
- Unit tests pass ceilings to `discover_with_ceilings` as values (`DiscoveryCeilings::from_iter`, `DiscoveryCeilings::from(&OsStr)`), never through the process environment. Integration tests set their own `GIT_CEILING_DIRECTORIES` only on the child command; the process-wide value comes from the scratch wrapper.
- `from_registered_root` and the `.git`-file branch of discovery keep their behavior.

## Calibration / gotchas

- **A hand-built git command brings detached maintenance back.** Under git 2.55 the child holds `.git/objects/maintenance.lock` after `git commit` returns and deletes it later, so a `RepositoryTemplate` copy lists a file that is gone by the time it is read (`snapshot file should read: … NotFound` from `DirectorySnapshot::capture`). In 50 back-to-back commits the lock was still present at return 15 times on git 2.55 and 0 times on 2.54. A commit can also read a pack that a geometric repack deletes.
- **git 2.54 hides the race.** Its forking parent deletes the lock before `commit` returns. The dev shell supplies no git, so CI runs the runner image's `/usr/bin/git`, which changes with the image. Reproduce with git 2.55 first on `PATH`.
- **The regression test ignores machine config.** `commit_starts_no_background_maintenance` sets `GIT_CONFIG_GLOBAL=/dev/null` and `GIT_CONFIG_NOSYSTEM=1`, so a developer's own `maintenance.auto=false` cannot hide a missing setting.
- **The gate trace test is the one exception.** It starts `cargo-berth` with `Command::new(executable)` and a wrapped `PATH` in `tests/gate.rs`, so its git runs maintenance. It runs in a private copy, not a template, so no reader can see that child.
- **One direct `git` command remains.** `check_reuses_merge_pairs_across_decision_passes` (`verb/check.rs`) calls `std::process::Command::new("git")`. It starts git with auto maintenance on and outside the spawn lock.
- **The scratch check has a gap.** A test that nextest ends through `terminate-after` also ends the wrapper, so nothing checks that test's root.
- **A fixture that needs no repository above it depends on the ceiling.** With `GIT_CEILING_DIRECTORIES` at the scratch root's parent, a fixture that runs git in its scratch root finds no repository. A fixture that expects the enclosing checkout must make its own repository.
- **A fixture `.git` needs three entries.** A test that makes a bare `.git` directory must also create `HEAD`, `objects/` and `refs/`, or discovery skips it.
- **Inlined environment policy.** `tests/board.rs`, `tests/hooks.rs` and `tests/ledger.rs` each inline a copy of their `run_berth` environment policy to add the ceiling. A change to that policy must reach the copies.
- **Canonical ceilings.** Before an empty entry, a resolvable ceiling is canonicalized, so on macOS a `/tmp` ceiling matches a walk through `/private/tmp`. After an empty entry, ceilings stay as given and symlinks are not resolved; the invocation directory and its ancestors remain canonical.
- **Discovered roots are canonical.** macOS tempdirs live under `/var`, a symlink to `/private/var`, so a test that compares a discovered root with a tempdir path canonicalizes the tempdir path first.
- **Not handled:**
  - An ambient `GIT_CONFIG_PARAMETERS` (`-c maintenance.auto=…`) would take precedence over the overlay. No test path sets one.
  - `remove_stale_builds` deletes another key's template build. A relink of `target/debug/cargo-berth` partway through a run would change the key and delete a template that readers of the old key are still copying. CI never relinks during the test step; a shared reader lock would close it if it is ever seen.

## Why

- **Why the fix sits in the shared constructors:** template builds live in six test files (`board`, `compaction`, `edges`, `gate`, `lifecycle`, `liveness`), and the same detached runs had already broken fixtures in `ledger` and `drift`. One environment setting applied where commands are built covers all of them, so no fixture needs a config block of its own.
- **Why the environment and not repository config:** `GIT_CONFIG_COUNT` reaches git before `git init` writes any config, reaches hooks and cargo-berth's own git with no `git config` call per repository, and leaves nothing in a template that `instantiate` would copy. Per-repository config misses hooks, cargo-berth's git and any repository that does not set it.
- **Why unit tests are covered too:** with only the integration helpers fixed, a `GIT_TRACE2` over a full cargo-berth test run still held 323 detached maintenance starts, every one from a fixture helper in cargo-berth's own unit-test binary. One exported constructor in the existing dev-dependency covers them, and a full run traces 0 maintenance starts.
- **Why template readers stay unlocked:** the race was a process left running after the build, not a reader-writer conflict. `instantiate` only copies a template once `.complete` exists (each liveness test, run alone, changed no file under it), so once the build leaves nothing running the template is immutable and readers need no lock.
- **Why discovery checks for a git directory:** an empty `.git` directory is not a repository to git, and accepting one let a test outside any repository resolve to a ledger under whatever sat above its temp directory. `HEAD`, `objects/` and `refs/` are the entries git itself requires.
- **Why ceilings follow git's rules:** a user or test that bounds git's discovery with `GIT_CEILING_DIRECTORIES` bounds cargo-berth's the same way, including git's treatment of the invocation directory, relative entries and the empty entry that disables later canonicalization. An absolute entry that cannot canonicalize is kept as given; it cannot match a canonical ancestor of an existing directory and bounds nothing.
- **Why tests pass ceilings as values:** `env::set_var` is `unsafe` in Rust 2024 and visible to every thread in the process. `discover_with_ceilings` takes the ceilings as an argument so the walk is tested without touching the environment.
- **Why `from_registered_root` accepts any `.git` directory:** its roots come from git's own worktree registry, so rejecting a partial `.git` there would contradict git.
