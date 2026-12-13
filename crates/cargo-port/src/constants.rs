// `crate::config::cache_retention_policy::canonical_cache_size_unit` uses these byte units.
pub(crate) use tui_pane::BYTES_PER_GIB;
pub(crate) use tui_pane::BYTES_PER_KIB;
pub(crate) use tui_pane::BYTES_PER_MIB;
pub(crate) use tui_pane::CONFIG_FILENAME as CONFIG_FILE;
pub(crate) use tui_pane::KEYMAP_FILENAME as KEYMAP_FILE;

/// Two arenas kept the driven process near 200 MiB while the default count retained more freed
/// pages.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) const GNU_MALLOC_ARENA_LIMIT: libc::c_int = 2;

// ── Shared icons ─────────────────────────────────────────────────────

pub(crate) const CI_PASSED: &str = "🟢";
pub(crate) const CI_FAILED: &str = "🔴";
pub(crate) const CI_CANCELLED: &str = "🌑";
pub(crate) const CI_SKIPPED: &str = "⚪";
pub(crate) const CI_DURATION_UNAVAILABLE: &str = "—";
pub(crate) const IN_SYNC: &str = "☑️";
pub(crate) const NO_REMOTE_SYNC: &str = "──";
pub(crate) const SYNC_UP: &str = "↑";
pub(crate) const SYNC_DOWN: &str = "↓";

// ── Lint status icons ────────────────────────────────────────────────

pub(crate) const LINT_PASSED: &str = "🟢";
pub(crate) const LINT_FAILED: &str = "🔴";
pub(crate) const LINT_STALE: &str = "⚫";
/// The project's environment could not be loaded, so no lint ran. Deliberately
/// not the red of a finding — nothing examined the code.
pub(crate) const LINT_ENV_UNAVAILABLE: &str = "🟡";
pub(crate) const LINT_NO_LOG: &str = " ";
/// A lint command deferred the last run and its retry is pending. Neither a
/// pass nor a finding — the prior result still stands.
pub(crate) const LINT_WAITING: &str = "🔵";

// ── Git UI constants ─────────────────────────────────────────────────

pub(crate) const GIT_LOCAL: &str = "📁";
pub(crate) const GIT_CLONE: &str = "👯";
pub(crate) const GIT_FORK: &str = "🔱";
pub(crate) const WORKTREE: &str = "🌲";
pub(crate) const GIT_STATUS_CLEAN: &str = "✨";
pub(crate) const GIT_STATUS_UNTRACKED: &str = "🆕";
pub(crate) const GIT_STATUS_MODIFIED: &str = "🟠";
/// Git could not read the state this cell represents.
pub(crate) const GIT_UNREADABLE_LABEL: &str = "unreadable";
pub(crate) const GIT_STATUS_UNREADABLE: &str = "⛔";

// ── Cache constants ───────────────────────────────────────────────────

pub(crate) const CI_CACHE_DIR: &str = "ci";
pub(crate) const LINTS_CACHE_DIR: &str = "lint-runs";

// ── Cargo / git paths ─────────────────────────────────────────────────

/// Directory cargo auto-discovers extra binary targets from — either
/// `src/bin/name.rs` or `src/bin/name/main.rs`.
pub(crate) const CARGO_BIN_TARGET_DIR: &str = "src/bin";
pub(crate) const CARGO_COMMAND_NAME: &str = "cargo";
pub(crate) const CARGO_CONFIG: &str = "config";
pub(crate) const CARGO_CONFIG_TOML: &str = "config.toml";
pub(crate) const CARGO_LIB_TARGET: &str = "src/lib.rs";
pub(crate) const CARGO_LOCK: &str = "Cargo.lock";
pub(crate) const CARGO_MAIN_FILE: &str = "main.rs";
pub(crate) const CARGO_MAIN_TARGET: &str = "src/main.rs";
/// Manifest tables that may name a target path explicitly, overriding the
/// conventional `src/` layout.
pub(crate) const CARGO_TARGET_TABLES: [&str; 5] = ["bench", "bin", "example", "lib", "test"];
pub(crate) const CARGO_TOML: &str = "Cargo.toml";
/// direnv's per-directory environment file; a project carrying one has its
/// lint commands run through `direnv exec` so they see the same environment a
/// terminal opened there would.
#[cfg(all(test, not(windows)))]
pub(crate) const ENVRC: &str = ".envrc";
pub(crate) const DOT_CARGO_DIR: &str = ".cargo";
pub(crate) const GIT_DIR: &str = ".git";
pub(crate) const GIT_REMOTE_SUFFIX: &str = ".git";
pub(crate) const RUST_SOURCE_EXTENSION: &str = "rs";
pub(crate) const RUST_TOOLCHAIN: &str = "rust-toolchain";
pub(crate) const RUST_TOOLCHAIN_TOML: &str = "rust-toolchain.toml";
pub(crate) const TARGET_DIR: &str = "target";

// ── Scan constants ────────────────────────────────────────────────────

pub(crate) const NO_MORE_RUNS_MARKER: &str = ".no_more_runs";
pub(crate) const SCAN_DISK_CONCURRENCY: usize = 6;
/// `cargo metadata --no-deps` per workspace root, capped so a large multi-
/// workspace tree doesn't monopolize the blocking pool. Runs briefly —
/// milliseconds per invocation on typical workspaces — so a small cap is
/// enough to preserve fairness with other enrichment tasks.
pub(crate) const SCAN_METADATA_CONCURRENCY: usize = 4;
pub(crate) const SCAN_DISCOVERY_CONCURRENCY: usize = 1;
pub(crate) const SCAN_WATCHER_CONCURRENCY: usize = 1;
// ── HTTP constants ───────────────────────────────────────────────────

pub(crate) const GITHUB_API_BASE: &str = "https://api.github.com";
pub(crate) const GITHUB_GRAPHQL_URL: &str = "https://api.github.com/graphql";
pub(crate) const CRATES_IO_API_BASE: &str = "https://crates.io/api/v1";
pub(crate) const CRATES_IO_USER_AGENT: &str = "cargo-port";

// ── Time constants ───────────────────────────────────────────────────

pub(crate) const MINUTES_PER_DAY: u64 = 1_440;
pub(crate) const MINUTES_PER_HOUR: u64 = 60;
pub(crate) const SECONDS_PER_DAY: u64 = 86_400;
pub(crate) const SECONDS_PER_HOUR: u64 = 3_600;
pub(crate) const SECONDS_PER_MINUTE: u64 = 60;

// ── Lint history constants ───────────────────────────────────────────

pub(crate) const LINTS_LATEST_JSON: &str = "latest.json";
pub(crate) const LINTS_HISTORY_JSONL: &str = "history.jsonl";
/// Marker file at the lint cache root. Present iff the user paused lint work;
/// read at startup to resume a paused session paused after a restart.
pub(crate) const LINTS_PAUSED_MARKER: &str = "paused";
/// Per-project lock file that lets only one cargo-port instance run a
/// project's lint commands at a time.
pub(crate) const LINTS_RUN_LOCK: &str = "run.lock";

// ── Config constants ──────────────────────────────────────────────────

pub(crate) const APP_NAME: &str = "cargo-port";
pub(crate) const CLIPPY_LINT_COMMAND_NAME: &str = "clippy";
pub(crate) const CONFIG_ROOT_OVERRIDE_ENV: &str = "CARGO_PORT_CONFIG_DIR";
pub(crate) const DEFAULT_APPEARANCE_MODE: &str = "dark";
pub(crate) const DEFAULT_CI_RUN_COUNT: u32 = 5;
pub(crate) const DEFAULT_CLIPPY_LINT_COMMAND: &str = "cargo clippy --workspace --all-targets \
                                                      --all-features --manifest-path \
                                                      \"$MANIFEST_PATH\" -- -D warnings";
pub(crate) const DEFAULT_CPU_POLL_MS: u64 = 1000;
pub(crate) const DEFAULT_DARK_THEME: &str = "Default Dark";
pub(crate) const DEFAULT_DISCOVERY_SHIMMER_SECS: f64 = 10.0;
pub(crate) const DEFAULT_EDITOR: &str = "zed";
pub(crate) const DEFAULT_HC_DARK_THEME: &str = "High Contrast Dark";
pub(crate) const DEFAULT_HC_LIGHT_THEME: &str = "High Contrast Light";
pub(crate) const DEFAULT_INLINE_DIR: &str = "crates";
pub(crate) const DEFAULT_LIGHT_THEME: &str = "Default Light";
pub(crate) const DEFAULT_LOW_CPU_UTILIZATION_MAX_PERCENT: u8 = 60;
pub(crate) const DEFAULT_MAIN_BRANCH: &str = "main";
pub(crate) const DEFAULT_MEDIUM_CPU_UTILIZATION_MAX_PERCENT: u8 = 85;
pub(crate) const DEFAULT_REMOTE_HOST_URL: &str = "https://github.com/";
pub(crate) const MIN_CPU_POLL_MS: u64 = 250;

// `crate::sccache::read_stats` uses these command arguments and output labels.
pub(crate) const SCCACHE_BINARY: &str = "sccache";
/// `sccache --show-stats` label whose value is the on-disk cache size.
pub(crate) const SCCACHE_CACHE_SIZE_LABEL: &str = "Cache size";
/// `sccache --show-stats` label whose value is the overall hit rate. The
/// per-language `Cache hits rate (Rust)` is a different label and does not
/// match.
pub(crate) const SCCACHE_HIT_RATE_LABEL: &str = "Cache hits rate";
pub(crate) const SCCACHE_STATS_ARG: &str = "--show-stats";
