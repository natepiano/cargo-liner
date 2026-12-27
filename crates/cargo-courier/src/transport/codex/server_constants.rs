//! The commands and limits of the Codex server unit.

use std::time::Duration;

use crate::bounded::json_shape::ShapeLimits;
use crate::wake::constants::USER_MANAGER;

pub(super) const ACTIVATING: &str = "activating";
pub(super) const ACTIVE: &str = "active";
pub(super) const ACTIVE_STATE: &str = "ActiveState";
pub(super) const APP_SERVER: &str = "app-server";
pub(super) const CAUSE_BYTES: usize = 96;
pub(super) const CGROUP: &str = "/sys/fs/cgroup";
pub(super) const COMMAND_BYTES: usize = 8_192;
pub(super) const CONTROL_GROUP: &str = "ControlGroup";
pub(super) const DISABLE: &str = "remoteControl/disable";
pub(super) const EARLY_EXIT: &str = "ended with no error";
pub(super) const ENDS: &str = "codex-servers.json";
pub(super) const ENDS_LOCK: &str = "cargo-courier-codex.lock";
pub(super) const ENDS_TEMP: &str = "codex-servers.new";
pub(super) const END_LIMIT: u32 = 3;
pub(super) const END_ROWS: usize = 32;
pub(super) const EXIT_STAMP: &str = "ExecMainExitTimestampMonotonic";
pub(super) const EXIT_STATUS: &str = "ExecMainStatus";
pub(super) const FAILED: &str = "failed";
pub(super) const FIXED_PROPERTIES: [&str; 11] = [
    "KillMode=control-group",
    "LimitCORE=0",
    NO_SWAP,
    "OOMPolicy=kill",
    "PrivateNetwork=yes",
    "ReadOnlyPaths=/run /dev/shm",
    "Restart=no",
    "RuntimeDirectoryMode=0700",
    "StandardError=null",
    "StandardOutput=null",
    "SuccessExitStatus=124",
];
pub(super) const GROUP_OPTION: &str = "--property=ControlGroup";
pub(super) const HASH_DIGITS: usize = 16;
pub(super) const HIGH_DIVISOR: u64 = 8;
pub(super) const HOME_OPTION: &str = "--setenv=CODEX_HOME";
pub(super) const INACTIVE: &str = "inactive";
/// Keep each record for 14 days.
pub(super) const KEEP: Duration = Duration::from_hours(336);
pub(super) const KERNEL_LIMIT: &str = "memory.max";
pub(super) const KILL_AFTER: &str = "--kill-after";
pub(super) const LIMITS_OPTION: &str = "--property=MemoryMax,MemorySwapMax";
pub(super) const LISTEN: &str = "--listen";
pub(super) const LIST_UNITS: [&str; 6] = [
    USER_MANAGER,
    "list-units",
    "--plain",
    "--no-legend",
    "--state=active,activating,deactivating",
    "cargo-courier-codex-*.service",
];
pub(super) const LOAD_STATE: &str = "LoadState";
pub(super) const MAX_BYTES: usize = 64;
pub(super) const MEMORY_HIGH: &str = "MemoryHigh";
pub(super) const MEMORY_MAX: &str = "MemoryMax";
pub(super) const NO_SWAP: &str = "MemorySwapMax=0";
pub(super) const PEAK: &str = "MemoryPeak";
pub(super) const PREFIX: &str = "cargo-courier-codex-";
pub(super) const PRIVATE_MODE: u32 = 0o600;
pub(super) const PROPERTY_OPTION: &str = "--property";
pub(super) const QUIET: &str = "--quiet";
pub(super) const RECORD_LIMITS: ShapeLimits = ShapeLimits {
    bytes:  16_384,
    depth:  4,
    values: 1 + END_ROWS * 12,
};
pub(super) const RESET_FAILED: &str = "reset-failed";
pub(super) const RESULT: &str = "Result";
pub(super) const RESULT_BYTES: usize = 64;
pub(super) const RUNTIME_DIRECTORY: &str = "XDG_RUNTIME_DIR";
pub(super) const RUNTIME_FOLDER: &str = "RuntimeDirectory";
pub(super) const RUNTIME_MARGIN: u64 = 30;
pub(super) const RUNTIME_MAX: &str = "RuntimeMaxSec";
pub(super) const RUNTIME_OPTION: &str = "--runtime";
pub(super) const SET_PROPERTY: &str = "set-property";
pub(super) const SLICE: &str = "cargo_courier_codex.slice";
pub(super) const SLICE_OPTION: &str = "--slice";
pub(super) const SOCKET: &str = "s";
pub(super) const SOCKET_RETRY: Duration = Duration::from_millis(20);
pub(super) const START_FAILED: &str = "start failed";
pub(super) const START_STAMP: &str = "ExecMainStartTimestampMonotonic";
pub(super) const STATE_OPTION: &str = "--property=LoadState,ActiveState,Result,ExecMainStatus,MemoryPeak,ExecMainStartTimestampMonotonic,ExecMainExitTimestampMonotonic";
pub(super) const STOP_SECONDS: u64 = 5;
pub(super) const STOP_TIMEOUT: &str = "TimeoutStopSec";
pub(super) const SWAP_MAX: &str = "MemorySwapMax";
pub(super) const TASKS_MAX: &str = "TasksMax";
pub(super) const TIMEOUT: &str = "timeout";
pub(super) const UNIT_OPTION: &str = "--unit";
pub(super) const UNIX: &str = "unix://";
pub(super) const WRITE_PATHS: &str = "ReadWritePaths";
pub(super) const WRONG_LIMIT: &str = "wrong memory limit";
pub(super) const ZERO: &str = "0";
