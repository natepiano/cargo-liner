//! Named git command, flag, reference, and status spellings.

use std::time::Duration;

// Environment names, values, and inherited read policy.
/// Keep internally spawned hooks on this berth executable unless the caller selected another.
pub(super) const BERTH_EXECUTABLE_ENVIRONMENT: &str = "CARGO_BERTH_EXECUTABLE";

/// The `ssh` command line of Git when no selector names one.
pub(super) const DEFAULT_SSH_COMMAND: &str = "ssh";

/// Selector for the program that asks for a password. An empty value selects none.
pub(super) const GIT_ASKPASS_ENVIRONMENT: &str = "GIT_ASKPASS";

/// Selector that ignores the system attributes file.
pub(super) const GIT_ATTR_NOSYSTEM_ENVIRONMENT: &str = "GIT_ATTR_NOSYSTEM";

/// Selector for the tree that Git reads attributes from.
pub(super) const GIT_ATTR_SOURCE_ENVIRONMENT: &str = "GIT_ATTR_SOURCE";

/// Number of inherited configuration overlay entries.
pub(super) const GIT_CONFIG_COUNT_ENVIRONMENT: &str = "GIT_CONFIG_COUNT";

/// Prefix of an overlay configuration key variable.
pub(super) const GIT_CONFIG_KEY_PREFIX: &str = "GIT_CONFIG_KEY_";

/// Shell-encoded inherited command configuration.
pub(super) const GIT_CONFIG_PARAMETERS_ENVIRONMENT: &str = "GIT_CONFIG_PARAMETERS";

/// Prefix of an overlay configuration value variable.
pub(super) const GIT_CONFIG_VALUE_PREFIX: &str = "GIT_CONFIG_VALUE_";

/// Stable English diagnostics.
pub(super) const GIT_DIAGNOSTIC_LOCALE: &str = "C";

/// Inherited read semantics that require Git when checkout selectors are cleared.
pub(super) const GIT_INHERITED_READ_ENVIRONMENT: [&str; 20] = [
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_ALLOC_LIMIT",
    "GIT_NOTES_REF",
    "GIT_NOTES_DISPLAY_REF",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_NAMESPACE",
    "GIT_SHALLOW_FILE",
    "GIT_LITERAL_PATHSPECS",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    GIT_ATTR_NOSYSTEM_ENVIRONMENT,
    GIT_ATTR_SOURCE_ENVIRONMENT,
    "GIT_EXTERNAL_DIFF",
];

/// Locale selector used for machine-readable diagnostics.
pub(super) const GIT_LOCALE_ENVIRONMENT: &str = "LC_ALL";

/// Hook-local repository selectors must not redirect Git away from its requested checkout.
pub(super) const GIT_REPOSITORY_ENVIRONMENT: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_PREFIX",
];

/// Selectors for the `ssh` command line and the `ssh` program of Git.
pub(super) const GIT_SSH_COMMAND_ENVIRONMENT: &str = "GIT_SSH_COMMAND";
pub(super) const GIT_SSH_ENVIRONMENT: &str = "GIT_SSH";

/// Selector for interactive credential prompts.
pub(super) const GIT_TERMINAL_PROMPT_ENVIRONMENT: &str = "GIT_TERMINAL_PROMPT";

/// Selector for the use of a password program by `ssh`.
pub(super) const SSH_ASKPASS_REQUIRE_ENVIRONMENT: &str = "SSH_ASKPASS_REQUIRE";

include!("constants/child.rs");

// commit graph
/// The number of commits that one word of a `CommitBits` holds.
pub(super) const COMMITS_PER_WORD: usize = 64;
/// The most commits that one path log names with `^`. The system limits the length of a command
/// line, so a longer list could stop the log with an error.
pub(super) const MAXIMUM_BOUNDARY_COMMITS: usize = 500;
/// Many phases share a merged target. At about 0.8 KiB per commit, 8 MiB holds about 10,000
/// commits.
pub(super) const REWRITE_OBJECT_CACHE_BYTES: usize = 8 * 1024 * 1024;

// Configuration spellings: `GIT_ATTRIBUTES_FILE_KEY` through `GIT_SSH_COMMAND_CONFIG_KEY`.
/// File with the attributes of the user.
pub(super) const GIT_ATTRIBUTES_FILE_KEY: &str = "core.attributesFile";
/// Commit or tree that Git reads attributes from.
pub(super) const GIT_ATTRIBUTES_TREE_KEY: &str = "attr.tree";
/// Configuration section for branch tracking rules.
pub(super) const GIT_BRANCH_CONFIGURATION_SECTION: &str = "branch";
/// Branch upstream merge reference key.
pub(super) const GIT_BRANCH_MERGE_KEY: &str = "merge";
/// Branch upstream remote key.
pub(super) const GIT_BRANCH_REMOTE_KEY: &str = "remote";
/// Explicit disabled configuration value.
pub(super) const GIT_CONFIG_FALSE_VALUE: &str = "false";

/// Numeric disabled configuration value.
pub(super) const GIT_CONFIG_ZERO_VALUE: &str = "0";
/// Filesystem monitor configuration.
pub(super) const GIT_FILESYSTEM_MONITOR_KEY: &str = "core.fsmonitor";
/// Keys that name the followed branch of each local branch, and the address of each remote.
pub(super) const GIT_FOLLOWED_BRANCH_KEY_PATTERN: &str =
    r"^(branch\..*\.(remote|merge)|remote\..*\.url)$";
/// Automatic garbage collection configuration.
pub(super) const GIT_GC_AUTO_KEY: &str = "gc.auto";
/// Remote name for the same repository.
pub(super) const GIT_LOCAL_REMOTE_VALUE: &str = ".";
/// Automatic maintenance configuration.
pub(super) const GIT_MAINTENANCE_AUTO_KEY: &str = "maintenance.auto";
/// Setting that makes a merge start the filter programs of the user.
pub(super) const GIT_MERGE_RENORMALIZE_KEY: &str = "merge.renormalize";
/// Repository object hash configuration.
pub(super) const GIT_OBJECT_FORMAT_KEY: &str = "extensions.objectFormat";
/// Reftable reference storage format.
pub(super) const GIT_REFTABLE_STORAGE_VALUE: &str = "reftable";
/// Repository reference storage configuration.
pub(super) const GIT_REF_STORAGE_KEY: &str = "extensions.refStorage";
/// Remote address key.
pub(super) const GIT_REMOTE_ADDRESS_KEY: &str = "url";
/// Configuration section for remotes.
pub(super) const GIT_REMOTE_CONFIGURATION_SECTION: &str = "remote";
/// SHA-256 object hash format.
pub(super) const GIT_SHA256_OBJECT_FORMAT_VALUE: &str = "sha256";
/// Sparse checkout configuration.
pub(super) const GIT_SPARSE_CHECKOUT_KEY: &str = "core.sparseCheckout";
/// Split index configuration.
pub(super) const GIT_SPLIT_INDEX_KEY: &str = "core.splitIndex";
/// The `ssh` command line of Git.
pub(super) const GIT_SSH_COMMAND_CONFIG_KEY: &str = "core.sshCommand";

// Exit statuses: `GIT_MERGE_TREE_CLEAN_EXIT_CODE` through `GIT_SHOW_REF_VERIFY_MISSING_EXIT_CODE`.
/// Git's documented result when `merge-tree` completes without conflicts.
pub(super) const GIT_MERGE_TREE_CLEAN_EXIT_CODE: i32 = 0;
/// Git's documented result when `merge-tree` writes a tree containing conflicts.
pub(super) const GIT_MERGE_TREE_CONFLICT_EXIT_CODE: i32 = 1;
/// Git's documented result when `merge-base --is-ancestor` finds no ancestry.
pub(super) const GIT_NOT_ANCESTOR_EXIT_CODE: i32 = 1;
/// Git's documented result when two commits have no merge base.
pub(super) const GIT_NO_MERGE_BASE_EXIT_CODE: i32 = 1;
/// Git returns this code when `show-ref --verify --quiet` finds no matching ref.
pub(super) const GIT_SHOW_REF_VERIFY_MISSING_EXIT_CODE: i32 = 1;

// File-mode bits: `EXECUTE_PERMISSION_BITS` through `GIT_FILE_TYPE_MASK`.
/// Execute permission of the owner, the group and the other users.
pub(crate) const EXECUTE_PERMISSION_BITS: u32 = 0o111;
/// Bits distinguishing regular files, symlinks, trees and gitlinks.
pub(super) const GIT_FILE_TYPE_MASK: u32 = 0o170_000;

// Git subcommands
/// The `cat-file` subcommand.
pub(super) const GIT_CAT_FILE_COMMAND: &str = "cat-file";
/// Read the configuration.
pub(super) const GIT_CONFIG_COMMAND: &str = "config";
/// The `diff` subcommand.
pub(super) const GIT_DIFF_COMMAND: &str = "diff";
/// The `diff-tree` subcommand.
pub(super) const GIT_DIFF_TREE_COMMAND: &str = "diff-tree";
/// The `fetch` subcommand.
pub(super) const GIT_FETCH_COMMAND: &str = "fetch";
/// The `for-each-ref` subcommand.
pub(super) const GIT_FOR_EACH_REF_COMMAND: &str = "for-each-ref";
/// The `log` subcommand.
pub(super) const GIT_LOG_COMMAND: &str = "log";
/// The `merge-base` subcommand.
pub(super) const GIT_MERGE_BASE_COMMAND: &str = "merge-base";
/// The `merge-tree` subcommand.
pub(super) const GIT_MERGE_TREE_COMMAND: &str = "merge-tree";
/// The `reflog` subcommand.
pub(super) const GIT_REFLOG_COMMAND: &str = "reflog";
/// The `rev-list` subcommand.
pub(super) const GIT_REV_LIST_COMMAND: &str = "rev-list";
/// The `rev-parse` subcommand.
pub(super) const GIT_REV_PARSE_COMMAND: &str = "rev-parse";
/// The `symbolic-ref` subcommand.
pub(super) const GIT_SYMBOLIC_REF_COMMAND: &str = "symbolic-ref";
/// The `update-ref` subcommand.
pub(super) const GIT_UPDATE_REF_COMMAND: &str = "update-ref";
/// The `worktree` subcommand.
pub(super) const GIT_WORKTREE_COMMAND: &str = "worktree";

// Argument spellings: `GIT_BATCH_CHECK_OBJECT_FORMAT_ARG` through `SSH_BATCH_MODE_ARG`.
/// Ask `cat-file` to classify one object per input line.
/// Ask `cat-file` for the resolved object id and object type of each input expression.
pub(super) const GIT_BATCH_CHECK_OBJECT_FORMAT_ARG: &str =
    "--batch-check=%(objectname) %(objecttype)";
/// Select the commits of all local branches.
pub(super) const GIT_BRANCHES_ARG: &str = "--branches";
/// Print each local branch with its upstream.
pub(super) const GIT_BRANCH_UPSTREAM_FORMAT_ARG: &str = "--format=%(refname)%00%(upstream)";
/// Compare the index with the selected commit.
pub(super) const GIT_CACHED_ARG: &str = "--cached";
/// Mark commits that have a patch-equivalent on the other side of a symmetric difference.
pub(super) const GIT_CHERRY_MARK_ARG: &str = "--cherry-mark";
/// Show a merge path only when no parent has its result.
pub(super) const GIT_COMBINED_MERGE_DIFF_ARG: &str = "--diff-merges=combined";
/// Read the value of one configuration key.
pub(super) const GIT_CONFIG_GET_ARG: &str = "--get";
/// Read each configuration key that matches a pattern.
pub(super) const GIT_CONFIG_GET_REGEXP_ARG: &str = "--get-regexp";
/// Report only the number of selected commits.
pub(super) const GIT_COUNT_ARG: &str = "--count";
/// Show a merge path only when its result differs from every parent.
pub(super) const GIT_DENSE_COMBINED_ARG: &str = "--diff-merges=dense-combined";
/// The value selects how Git shows a merge in the log.
pub(super) const GIT_DIFF_MERGES_ARG_PREFIX: &str = "--diff-merges=";
/// Follow only the first parent, so a walk stays on one branch's own line.
pub(super) const GIT_FIRST_PARENT_ARG: &str = "--first-parent";
/// List merge changes against the first parent.
pub(super) const GIT_FIRST_PARENT_MERGE_DIFF_ARG: &str = "--diff-merges=first-parent";
/// Keep each commit that touches a path, also when a merge gives the path the same content again.
pub(super) const GIT_FULL_HISTORY_ARG: &str = "--full-history";
/// Print the complete reference name from `for-each-ref`.
pub(super) const GIT_FULL_REF_FORMAT_ARG: &str = "--format=%(refname)";
/// Continue a revision walk when one supplied object cannot be resolved.
pub(crate) const GIT_IGNORE_MISSING_ARG: &str = "--ignore-missing";
/// Show each submodule change, also when the configuration hides it.
pub(super) const GIT_IGNORE_NO_SUBMODULES_ARG: &str = "--ignore-submodules=none";
/// Ask `merge-base` to test commit ancestry.
pub(super) const GIT_IS_ANCESTOR_ARG: &str = "--is-ancestor";
/// Prefix symmetric-difference commits by their left or right side.
pub(super) const GIT_LEFT_RIGHT_ARG: &str = "--left-right";
/// Show the side mark, the commit ID and the parent IDs.
pub(super) const GIT_MARKED_COMMIT_PARENTS_FORMAT_ARG: &str = "--format=%m%H %P";
/// Prefix bounding a revision walk to a number of commits.
pub(super) const GIT_MAX_COUNT_ARG_PREFIX: &str = "--max-count=";
/// Read only the newest reflog entry.
pub(super) const GIT_MAX_COUNT_ONE_ARG: &str = "--max-count=1";
/// Supply an explicit merge base to `merge-tree`.
pub(super) const GIT_MERGE_BASE_ARG_PREFIX: &str = "--merge-base=";
/// Compare a merge commit with each of its parents.
///
/// The short form `-m` takes its format from `log.diffMerges`, which can hide a merge.
pub(super) const GIT_MERGE_DIFF_PER_PARENT_ARG: &str = "--diff-merges=separate";
/// Ask `merge-tree` for its messages.
pub(super) const GIT_MESSAGES_ARG: &str = "--messages";
/// Print only affected repository paths.
pub(super) const GIT_NAME_ONLY_ARG: &str = "--name-only";
/// Print each affected repository path with its change status.
pub(super) const GIT_NAME_STATUS_ARG: &str = "--name-status";
/// Print each object ID in full.
pub(super) const GIT_NO_ABBREV_ARG: &str = "--no-abbrev";
/// Do not start maintenance after a fetch.
pub(super) const GIT_NO_AUTO_MAINTENANCE_ARG: &str = "--no-auto-maintenance";
/// Keep the output of `color.ui` out of a parsed patch.
pub(super) const GIT_NO_COLOR_ARG: &str = "--no-color";
/// Omit commit headers from a path listing.
pub(super) const GIT_NO_COMMIT_FORMAT_ARG: &str = "--format=";
/// Omit the default header from each formatted commit.
pub(super) const GIT_NO_COMMIT_HEADER_ARG: &str = "--no-commit-header";
/// Do not start the diff program of the user.
pub(super) const GIT_NO_EXTERNAL_DIFF_ARG: &str = "--no-ext-diff";
/// Do not follow a file through a rename.
pub(super) const GIT_NO_FOLLOW_ARG: &str = "--no-follow";
/// Omit merge commits, which carry no patch of their own to compare.
pub(super) const GIT_NO_MERGES_ARG: &str = "--no-merges";
/// Omit `merge-tree`'s informational messages, leaving the tree id and conflicted paths.
pub(super) const GIT_NO_MESSAGES_ARG: &str = "--no-messages";
/// Do not fetch submodules.
pub(super) const GIT_NO_RECURSE_SUBMODULES_ARG: &str = "--no-recurse-submodules";
/// Compare renames as their deletion and addition patches.
pub(super) const GIT_NO_RENAMES_ARG: &str = "--no-renames";
/// Leave out the signature check of each commit.
pub(super) const GIT_NO_SHOW_SIGNATURE_ARG: &str = "--no-show-signature";
/// Do not fetch tags.
pub(super) const GIT_NO_TAGS_ARG: &str = "--no-tags";
/// Do not start the text conversion program of the user.
pub(super) const GIT_NO_TEXT_CONVERSION_ARG: &str = "--no-textconv";
/// Read only the listed commits in the supplied order.
pub(super) const GIT_NO_WALK_UNSORTED_ARG: &str = "--no-walk=unsorted";
/// Leave `FETCH_HEAD` unchanged.
pub(super) const GIT_NO_WRITE_FETCH_HEAD_ARG: &str = "--no-write-fetch-head";
/// Exclude the commits of each later revision from a revision walk.
pub(super) const GIT_NOT_ARG: &str = "--not";
/// Terminate each porcelain field with NUL so worktree paths remain verbatim.
pub(super) const GIT_NUL_TERMINATED_ARG: &str = "-z";
/// Find one common ancestor across every supplied commit.
/// Print each selected commit with its direct parents.
pub(super) const GIT_PARENTS_ARG: &str = "--parents";
/// Print the patch of each selected commit.
pub(super) const GIT_PATCH_ARG: &str = "--patch";
/// Separate revision arguments from repository pathspecs.
pub(super) const GIT_PATHSPEC_SEPARATOR: &str = "--";
/// Ask `rev-parse` to resolve a repository path after configuration overrides.
pub(super) const GIT_PATH_ARG: &str = "--git-path";
/// Ask `rev-parse` to resolve its path result to an absolute path.
pub(super) const GIT_PATH_FORMAT_ABSOLUTE_ARG: &str = "--path-format=absolute";
/// Prefix a `for-each-ref` object-tip filter.
pub(super) const GIT_POINTS_AT_ARG_PREFIX: &str = "--points-at=";
/// Request a stable machine-readable worktree listing.
pub(super) const GIT_PORCELAIN_ARG: &str = "--porcelain";
/// Suppress progress output.
pub(super) const GIT_QUIET_ARG: &str = "--quiet";
/// Print the modes, the object IDs and the status of each changed path.
pub(super) const GIT_RAW_ARG: &str = "--raw";
/// Recurse into subtrees while comparing tree objects.
pub(super) const GIT_RECURSIVE_ARG: &str = "-r";
/// Show entries from the named reflog.
pub(super) const GIT_REFLOG_SHOW_ARG: &str = "show";
/// Print only each reflog entry's subject.
pub(super) const GIT_REFLOG_SUBJECT_FORMAT_ARG: &str = "--format=%gs";
/// Print the remote of the upstream, the branch on that remote and its local copy.
pub(super) const GIT_REMOTE_BRANCH_FORMAT_ARG: &str =
    "--format=%(upstream:remotename)%00%(upstream:remoteref)%00%(upstream)";
/// List a revision walk oldest first.
pub(super) const GIT_REVERSE_ARG: &str = "--reverse";
/// Compare a parentless commit with the empty tree.
pub(super) const GIT_ROOT_ARG: &str = "--root";
/// Print a submodule change as its two commits.
pub(super) const GIT_SHORT_SUBMODULE_DIFF_ARG: &str = "--submodule=short";
/// Make `show-ref` check the exact ref name.
pub(super) const GIT_SHOW_REF_VERIFY_ARG: &str = "--verify";
/// Read revision arguments from standard input.
pub(super) const GIT_STDIN_ARG: &str = "--stdin";
/// Disable rename detection through the merge strategy option boundary.
pub(super) const GIT_STRATEGY_OPTION_NO_RENAMES_ARG: &str = "-Xno-renames";
/// Take the lines of the first merged commit where the two commits conflict.
pub(super) const GIT_STRATEGY_OPTION_OURS_ARG: &str = "-Xours";
/// Print three context lines, also when `diff.context` has another number.
pub(super) const GIT_THREE_CONTEXT_LINES_ARG: &str = "--unified=3";
/// List registered worktrees.
pub(super) const GIT_WORKTREE_LIST_ARG: &str = "list";
/// Ask `merge-tree` to write its result tree object.
pub(super) const GIT_WRITE_TREE_ARG: &str = "--write-tree";
/// `ssh` refuses each prompt with this option.
pub(super) const SSH_BATCH_MODE_ARG: &str = "-oBatchMode=yes";

// Output spellings: `GIT_AMBIGUOUS_OBJECT_SUFFIX` through `RAW_MERGE_ENTRY_START`.
/// Suffix reported by `cat-file --batch-check` for an ambiguous object expression.
pub(super) const GIT_AMBIGUOUS_OBJECT_SUFFIX: &str = " ambiguous";
/// Object type required by commit-resolution queries.
pub(super) const GIT_COMMIT_OBJECT_TYPE: &str = "commit";
/// Prefix `--cherry-mark` gives a commit that has a patch-equivalent on the other side.
pub(super) const GIT_EQUIVALENT_COMMIT_MARK: char = '=';
/// Prefix `--left-right` gives a commit found only on the left side.
pub(super) const GIT_LEFT_COMMIT_MARK: char = '<';
/// Suffix reported by `cat-file --batch-check` for an unresolved object expression.
pub(super) const GIT_MISSING_OBJECT_SUFFIX: &str = " missing";
/// Record boundary that the first-parent commit path log writes before each commit.
pub(super) const GIT_RANGE_COMMIT_RECORD_MARKER: &str = "cargo-berth-range-commit";
/// Prefix `--left-right` gives a commit found only on the right side.
pub(super) const GIT_RIGHT_COMMIT_MARK: char = '>';
/// Start of the line before each hunk of a patch.
pub(super) const HUNK_START: &[u8] = b"@@";
/// First line of each file in a patch. A line of file content always starts with a space, `+`, `-`
/// or `\`.
pub(super) const PATCH_SECTION_START: &[u8] = b"diff --git ";
/// Record boundary that the path patch log writes before each commit.
pub(super) const PATH_PATCH_RECORD_MARKER: &str = "cargo-berth-path-patch";
/// Start of a `--raw` entry.
pub(super) const RAW_ENTRY_START: u8 = b':';
/// Start of a `--raw` entry of a merge, which has one more `RAW_ENTRY_START` for each more parent.
pub(super) const RAW_MERGE_ENTRY_START: &[u8] = b"::";

// Read steps that a failure names
/// The step that compares file names after a read without letter case.
pub(super) const COMPARE_FILE_NAMES: &str = "compare file names without letter case";
/// The step that reads the packed references of the registered worktrees.
pub(super) const READ_PACKED_WORKTREE_REFS: &str = "read packed worktree refs";
/// The step of a read that must not start a Git process.
pub(super) const READ_WITHOUT_GIT_PROCESS: &str = "read the repository without a Git process";

// Reference spellings: `GIT_ANCESTOR_RANGE_INFIX` through `RESERVATION_RETENTION_REF_PREFIX`.
/// Infix selecting the commits reachable from the second revision but not the first.
pub(super) const GIT_ANCESTOR_RANGE_INFIX: &str = "..";
/// Git's per-worktree marker for a stopped cherry-pick.
pub(super) const GIT_CHERRY_PICK_STATE_PATH: &str = "CHERRY_PICK_HEAD";
/// Suffix that requires a revision to resolve as a commit.
pub(super) const GIT_COMMIT_PEEL_SUFFIX: &str = "^{commit}";
/// Prefix excluding a revision while retaining its descendants.
pub(super) const GIT_EXCLUDE_REVISION_PREFIX: &str = "^";
/// Suffix selecting a commit's nth first-parent ancestor.
pub(super) const GIT_FIRST_PARENT_ANCESTOR_INFIX: &str = "~";
/// Legacy file in the common directory that replaces the parent links of commits.
pub(super) const GIT_GRAFTS_PATH: &str = "info/grafts";
/// The current worktree commit.
pub(super) const GIT_HEAD_REVISION: &str = "HEAD";
/// Git's configured hook directory selector.
pub(super) const GIT_HOOKS_PATH: &str = "hooks";
/// Git's per-worktree lock while the index and checked-out paths are being replaced.
pub(super) const GIT_INDEX_LOCK_PATH: &str = "index.lock";
/// The prefix for local branch refs.
pub(crate) const GIT_LOCAL_BRANCH_REF_PREFIX: &str = "refs/heads/";
/// `HEAD` of the main worktree. Git accepts this name in each worktree of the repository.
pub(super) const GIT_MAIN_WORKTREE_HEAD: &str = "main-worktree/HEAD";
/// Git's per-worktree marker for a merge awaiting completion.
pub(super) const GIT_MERGE_STATE_PATH: &str = "MERGE_HEAD";
/// Git's per-worktree state directory for a rebase or `am` running on the apply backend.
pub(super) const GIT_REBASE_APPLY_STATE_PATH: &str = "rebase-apply";
/// Git's per-worktree state directory for a rebase running on the merge backend.
pub(super) const GIT_REBASE_MERGE_STATE_PATH: &str = "rebase-merge";
/// Git's per-worktree marker for a stopped revert.
pub(super) const GIT_REVERT_STATE_PATH: &str = "REVERT_HEAD";
/// Infix selecting the commits reachable from exactly one of two revisions.
pub(super) const GIT_SYMMETRIC_RANGE_INFIX: &str = "...";
/// Names of the local copies of remote branches.
pub(super) const GIT_TRACKING_REF_PREFIX: &str = "refs/remotes/";
/// The private namespace of commits that have no proof on their target after a reservation ended.
pub(super) const KEPT_WORK_REF_PREFIX: &str = "refs/cargo-berth/kept-work/";
/// Git reads at most five names in a symbolic chain.
pub(super) const MAX_REF_DEPTH: usize = 5;
/// The private namespace of the protected tips of reservations.
pub(super) const RESERVATION_RETENTION_REF_PREFIX: &str = "refs/cargo-berth/reservations/";

// refusal diagnostics and process inspection
/// Extension of a Git lock file.
pub(super) const GIT_LOCK_EXTENSION: &str = "lock";
/// Prefix surrounding the refused path in Git's stable English diagnostic.
pub(super) const GIT_LOCK_REFUSAL_PREFIX: &str = "Unable to create '";
/// Suffix identifying an existing lock rather than another write error.
pub(super) const GIT_LOCK_REFUSAL_SUFFIX: &str = "': File exists";
/// Text of a fetch from a remote that no longer has the branch.
pub(super) const GIT_MISSING_REMOTE_REF: &str = "couldn't find remote ref";
/// Text of a refused ref lock in Git's untranslated diagnostic.
pub(super) const GIT_REF_LOCK_REFUSAL: &str = "cannot lock ref";
/// Per-process open file descriptors.
#[cfg(target_os = "linux")]
pub(super) const PROCESS_DESCRIPTORS_DIRECTORY: &str = "fd";
/// Linux process inspection root.
#[cfg(target_os = "linux")]
pub(super) const PROCESS_DIRECTORY: &str = "/proc";

/// Recorded HEAD edits and deferrable maintenance yield immediately when another ref writer holds a
/// lock.
pub(super) const RETENTION_MAINTENANCE_CONFIG: &[(&str, &str)] = &[
    ("core.hooksPath", "/dev/null"),
    ("core.packedRefsTimeout", "0"),
    ("core.filesRefLockTimeout", "0"),
];
/// Configuration overlay for explicit private-ref writes.
pub(super) const RETENTION_REF_CONFIG: &[(&str, &str)] = &[("core.hooksPath", "/dev/null")];

// remote reads
/// All remote reads in one pass share this limit.
pub(super) const REMOTE_READ_DEADLINE: Duration = Duration::from_secs(5);

// saved logs
pub(super) const HISTORY_LOG_DIRECTORY: &str = "cargo-berth/history-logs";
pub(super) const LOG_ANSWER_VERSION: u32 = 1;
pub(super) const LOG_PATHSPEC_ENVIRONMENT: [&str; 4] = [
    "GIT_GLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
];
/// These exact options do not add revisions to a path log.
pub(super) const LOG_EXACT_OPTIONS: [&str; 12] = [
    GIT_FULL_HISTORY_ARG,
    GIT_IGNORE_NO_SUBMODULES_ARG,
    GIT_NAME_ONLY_ARG,
    GIT_NO_COMMIT_FORMAT_ARG,
    GIT_NO_FOLLOW_ARG,
    GIT_NO_RENAMES_ARG,
    GIT_NO_SHOW_SIGNATURE_ARG,
    GIT_NUL_TERMINATED_ARG,
    GIT_ROOT_ARG,
    "--format=%H",
    "--format=%h",
    "--format=%s",
];
pub(super) const MAXIMUM_LOG_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAXIMUM_SAVED_LOGS: usize = 16;
/// Keep a temporary log for one hour after the last write so its writer can publish it.
pub(super) const TEMPORARY_LOG_LIFETIME: Duration = Duration::from_hours(1);
pub(super) const SUBMODULE_FILE: &str = ".gitmodules";
pub(super) const UNCERTAIN_LOG_ENVIRONMENT: [&str; 4] = [
    "GIT_DIFF_OPTS",
    "GIT_EXTERNAL_DIFF",
    "GIT_NOTES_DISPLAY_REF",
    "GIT_NOTES_REF",
];

// saved merges
/// The version of the way in which cargo-berth makes the paths from the output of the merge. Raise
/// it when `BranchMergeSession::paths` can give other paths for the same output.
pub(super) const ANSWER_VERSION: u32 = 1;
pub(super) const ATTRIBUTES_FILE: &str = ".gitattributes";
/// The macOS program at this path starts the Git of the selected developer tools, so its own
/// identity does not show the Git version.
pub(super) const DEVELOPER_TOOLS_GIT: &str = "/usr/bin/git";
/// The merges that failed in this repository. A temporary file has the same prefix.
pub(crate) const FAILED_MERGES_FILE: &str = "merge-failures.json";
/// The time in which a failed merge is not started again. A busy machine can be the cause of the
/// failure, so the merge gets another try after it.
pub(super) const FAILED_MERGE_LIFETIME: Duration = Duration::from_hours(1);
/// The most merge commits that one call compares with Git's own merge. Each new one can take
/// seconds in a large repository.
pub(super) const MAXIMUM_JUDGED_MERGES: usize = 8;
/// Bound the bytes that a check reads from the ledger.
pub(super) const MAXIMUM_SAVED_BYTES: usize = 1024 * 1024;
/// Leave room for many worktree heads and bound the number of answers that a check expands.
pub(super) const MAXIMUM_SAVED_MERGES: usize = 4096;
/// Older programs still write this file.
pub(crate) const OLD_SAVED_MERGES_FILE: &str = "merge-answers.json";
/// The saved merges with shared paths and lists. Temporary files have the same prefix.
pub(crate) const SAVED_MERGES_FILE: &str = "merge-answers-v2.json";
/// The first bytes of a script. A script can start any Git, so its own identity is not enough.
pub(super) const SCRIPT_START: [u8; 2] = *b"#!";
/// These variables prevent reuse of saved merges and path logs.
pub(super) const UNCERTAIN_ATTRIBUTE_ENVIRONMENT: [&str; 2] =
    [GIT_ATTR_SOURCE_ENVIRONMENT, GIT_ATTR_NOSYSTEM_ENVIRONMENT];
/// Saved merges also check the graft file. Path logs check it in `check_history_settings`.
pub(super) const UNCERTAIN_ENVIRONMENT: [&str; 3] = {
    let [source, no_system] = UNCERTAIN_ATTRIBUTE_ENVIRONMENT;
    [source, no_system, "GIT_GRAFT_FILE"]
};
/// Configuration sections that cannot change a merge. Each new branch writes a `branch` section.
pub(super) const UNRELATED_SECTIONS: [&str; 4] = [
    GIT_BRANCH_CONFIGURATION_SECTION,
    GIT_REMOTE_CONFIGURATION_SECTION,
    "gc",
    "maintenance",
];
/// The history command writes to a pipe, starts no editor and prints no author.
pub(super) const UNUSED_LOG_OVERRIDES: [(&str, Option<&str>, &str); 10] = [
    ("author", None, "name"),
    ("author", None, "email"),
    ("committer", None, "name"),
    ("committer", None, "email"),
    ("gitoxide", Some("commit"), "authorDate"),
    ("gitoxide", Some("commit"), "committerDate"),
    ("core", None, "editor"),
    ("gitoxide", None, "editor"),
    ("gitoxide", None, "visual"),
    ("gitoxide", None, "term"),
];

// status of some files
/// The Git attribute that selects a filter driver for a file.
pub(super) const GIT_FILTER_ATTRIBUTE: &str = "filter";
/// Prefix that makes a repository-root-relative pathspec literal.
pub(super) const GIT_LITERAL_TOP_PATHSPEC_PREFIX: &str = ":(top,literal)";
/// The largest number of files that a status finds in the trees of `HEAD` one by one. In a checkout
/// of 4,000 files, the complete status costs as much as about 500 files.
pub(super) const MAXIMUM_HEAD_LOOKUPS: usize = 500;
/// The largest number of files that one status names as pathspecs. Each pathspec is compared with
/// each index entry. In a checkout of 4,000 files, the complete status costs as much as about 75
/// files.
pub(super) const MAXIMUM_STATUS_PATHSPECS: usize = 75;
/// The reason of a failure when Git status reports a rename.
pub(super) const RENAME_TRACKING_ENABLED: &str = "rename tracking remained enabled";

// worktree entries
/// Tell how to remove an unused entry. When two entries have the same path, `git worktree prune`
/// can remove the entry in use, so the dry run comes first.
pub(crate) const UNUSED_ENTRY_REMOVAL_ADVICE: &str = "To remove an unused worktree entry, first run `git worktree prune --dry-run --verbose`. \
     Before you run `git worktree prune`, make sure that no worktree removal is in progress. \
     During a removal, the folder of the worktree can be absent for a short time only, and `git worktree prune` removes each entry that the dry run names. \
     If it names only unused entries, run `git worktree prune`. \
     If it names an entry in use, do not run `git worktree prune`. \
     If it does not name the unused entry, `git worktree prune` cannot remove that entry. \
     In these two cases, a person must examine the entries. \
     The `.git` file of a checkout names the entry in use. \
     If it names a folder that does not exist, an entry with the path of that checkout can hold its `HEAD` and index. \
     Do not remove that entry before you save the work of the checkout. \
     Remove only the unused entry folder.";
