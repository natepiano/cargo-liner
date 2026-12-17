# Failure messages

## Release refusal for a merge-base error (List 2975)

`release` compares the requesting reservation's commit with the holder's commit.
If Git cannot read the merge bases, the release still fails.
Only a missing holder commit adds the command for the holder's owner.
The owner must confirm that both the worktree and the branch are gone before retirement.
Other merge-base failures omit the command.

For example, Git cannot find commit `B` for holder `H` during a release request for `R`.

```text
Cannot read the merge bases of A and B (holder reservation H) for requesting reservation R: git merge-base exited 128: fatal: Not a valid commit name B. The reservation remains active. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve H --retire-orphan --why <why>`.
```

## Message audit for List 2783

| Site | Missing information | Message now names |
| --- | --- | --- |
| `git/checkpoint_evidence.rs` | Git stderr could expose credentials and had no limit. | The Git command and exit status. The diagnostic redacts URL credentials and limits stderr to 1,024 bytes, including the truncation marker. |
| `git/paths.rs`, `revision_parents` | A failed Git query appeared as shared work. | The failed parent walk, the tip, and the Git diagnostic. |
| `git/paths.rs`, `require_checkpoint_ancestry` | The message called the commits first and second. | The tip and the ancestor by object ID. |
| `git/paths.rs`, `commit_range_touches_only` | A failed Git query appeared as a scope mismatch. | Both ends of the range and the Git diagnostic. |
| `reservation/phase_boundary/checkpoint.rs`, `later_claim_owns_suffix` | The caller lost the reason for a failed ancestry or path read. | The protected reservation, the failed read, and its commits or path. |
| `reservation/phase_boundary/checkpoint.rs`, `range_touches_only` | An invalid path appeared as a scope mismatch. | The escaped path and its decoding or scope error. |
| `verb/release/mod.rs`, `ReleaseError::Checkpoint` | The main message omitted unowned paths and shared work with reservations that did not have an open owner. | Each unowned path and commit. Each shared commit and reservation. |
| `git/reachability.rs`, `MergeTreeProcess::merge` | A silent failure in the path comparison produced an empty diagnostic. | The `merge-tree` exit status when Git writes no stderr. |
| `reconcile.rs`, `observe_merge_extent` | A merge path error did not identify the commit pair. | The source commit, the destination commit, and the error. |
| `hook/pre_tool_use.rs`, `execute` and `resolve_named_edit_target` | Directory and repository errors omitted the supplied path. | The repository working directory, hook working directory, or edit path that failed. |
| `hook/pre_tool_use.rs`, `place_in_repository` and `repository_relative_edit_target` | The ancestor or Unicode error omitted the edit path. | The supplied path or its repository-relative form. |
| `hook/post_tool_use.rs`, `PostToolUseObservationError::answer` | The directory entry error omitted the supplied directory and the operating system error. | The directory and the error from entering it. |
| `gate/install.rs`, `ManagedHook::script` | The post-commit warning omitted the selected executable and its status. | The executable path and the status if the executable returns one. |
| `gate/decision.rs`, `skipped_holds` | The empty hold set refusal omitted the reservation. | The reservation that has no integration hold to force. |
| `config.rs`, `ConfigError::Io` | The I/O error omitted the operation and path. | The operation, the config or Git excludes path, and the filesystem error. |
| `ledger/error.rs`, `InvalidGitDirectoryFile` and `InvalidCommonDirectoryFile` | The malformed locator message omitted its file. | The locator file and the missing Git directory entry. |
| `recovery.rs`, `RecoveryRejection::message` | The refusal omitted the reservation, holder, recorded path, or integration commit under review. | The affected reservation and the facts for the failed recovery check. |

## Where failed checks go

1. A clean negative result from `checkout_imported_linear_candidate` keeps the shared-work finding. An unavailable parent walk reaches the release refusal with its Git diagnostic.
2. A different claim start, an empty suffix, or a negative ancestry answer keeps the previous merge extent without a warning. Failed reads also keep the extent and print the cause to stderr.
3. A path read or parse error used to leave the same merge extent or protected tip in place without a diagnostic. Reconciliation and resnapshot now print the reason to stderr.

## Merge-tree error consumers

- Checkpoint replay reports the merge and its two parents. This applies to the original parents and the inherited parents.
- `BranchMergeSession::paths` returns the error and resets the process. The snapshot caches that error for the pair. The next independent pair can start a new process.
- Worktree enrollment reports the commit pair with the error. Merge extent observation reports the pair with the error and keeps the last protection.
- The edit disjointness check, holder containment check, and plan shrink check treat a failed query as unavailable evidence. Their decisions use the failure result without interpreting its stderr.

## Test isolation

The nextest wrapper uses the test scratch root as `HOME` and `XDG_CONFIG_HOME`. The template builder uses a private directory.

Both scripts clear inherited Git config overrides. Their private homes hide global config. They set `GIT_CONFIG_SYSTEM=/dev/null` for Git and gix.
The installation probe keeps this path. When a hook sets `GIT_DIR`, the reader denies gix access to all `GIT_` variables.
The reader reads `GIT_CONFIG_SYSTEM` itself and passes the exact path `/dev/null` to `Options::system_config_path`.
Other system config paths still require Git when the reader clears checkout selectors.

The Git read routing tests give their child a private home. A test shim applies config isolation when it starts Git. This lets the tests select the read route.

The template setup reports a home cleanup error. It preserves a failing builder's exit status.

## Follow-up audit

| Site | Message now names |
| --- | --- |
| `ledger/error.rs` | The discovery directory, the administrative directories, the invalid Git path, or the worktree and recorded holder ID. |
| `gate/error.rs` | The directory where the reference-transaction hook ran. |
| `git/error.rs` | The target whose history is empty. |
| `ledger/identity.rs` | The journal's repository ID and the expected repository ID. |
| `worktree/identity.rs` | The path that failed canonical root validation. |
| `gate/permit.rs` | The journal and pending marker errors when both bypass audit writes fail. |
| `reconcile.rs`, `merge_extent.failure` | The unavailable integration target or holder worktree. The same failure text appears in the journal and board JSON. |
| `worktree/liveness.rs` | The repository whose registry observer stopped or whose worktree list lacks a root. |

Cargo-berth redacts URL credentials in Git stderr before it writes diagnostic text.
It checks each URL, including each URL in a comma-separated list.
For `ssh`, `git+ssh`, `ssh+git`, and `user@host:path`, it keeps the user name and replaces the password with `***`.
For all other schemes, including HTTP, HTTPS, FTP, and FTPS, it replaces all user-info before `@` with `***`.
It preserves plain URLs and limits the redacted stderr to 1,024 bytes, including the truncation marker.

### Ledger and release failures

- Journal, projection and mutation lock I/O errors name the operation, path and cause. A failed rename names the destination.
- If the system cannot resolve the current directory, the command reports the operation and cause without a path.
- Checkpoint and resnapshot messages name the worktree and explain why cargo-berth cannot list pending paths.

Journal and projection file errors omit the replay and validation prefixes.
A UDP bind failure names the local socket. A send failure names the destination.
Hook installation errors name the operation and the file or directory.
Git process I/O errors name the subcommand and working directory for regular and drift queries.
This includes the installation probe and the persistent `cat-file`, `merge-tree` and `update-ref` processes.
Timeouts omit revision and path arguments.
A nonzero Git exit can still report the subcommand and stderr without the working directory.
A failed read from standard input identifies the Git reference transaction.

The checkpoint uses the path policy error's operation, configuration path and cause.
The liveness test checks staged non-UTF-8 paths on all supported systems.
Linux also checks an untracked non-UTF-8 path. macOS rejects that file name with `EILSEQ`.

## Next change

List 2783 remains open until all rows are complete.

| Site | Required change |
| --- | --- |
| `git/read.rs`, `failure` and its callers | Include the repository directory in each `could not {activity}` message. Identify the failed step when several reads share an activity. |
| `config.rs:576-591` | Name the configuration file for syntax errors, invalid values, invalid strings, duplicate keys and unknown keys. |
| `output.rs`, release disposition messages | Replace the four uses of `Debug` for `ReleaseDisposition` with descriptions of the release outcome. |
| `reconcile.rs`, `recovery.rs`, `verb/claim/failure.rs` and `verb/sequence.rs` | Name the journal path when ordering replay fails. |
| `drift/git_output.rs` and `drift/observation.rs` | Name the Git command, directory and invalid value when Git returns malformed drift output. |
| `ledger/compaction/journal_compaction.rs` | Include the journal path in each compaction refusal. |
| `verb/claim/failure.rs:121,124,140,143` | Name the directory and invalid HEAD reference, the trunk value and configuration file, or the invalid worktree root. |
| `git/error.rs:215,218,223,242` | Name the Git command and directory for invalid UTF-8, object IDs, reservation paths and scoped history records. |
| `ledger/error.rs`, `InvalidAdministrativeLocator` | Name the file that contains the invalid worktree locator. |
| `ledger/handle.rs`, proposed ordering cycles | Identify the proposed edge that creates a cycle. Do not report a fault in the journal. |
| `tests/`, reservation replay | Run a command that fails during replay. Check the full message with the actual journal path. |
| `tests/gate.rs:6328-6340` | Check the full timeout message with the actual lock path. |
| `reconcile.rs`, `ReconcileError::Replay` | Carry the journal path in the error. Remove the second worktree search from `into_output`. |
