//! Names, limits and paths that several modules use.

use std::env;
use std::path::PathBuf;

use rustix::process;

// Addresses
pub(crate) const CLAUDE_CONVERSATION: &str = "session";
pub(crate) const CODEX_CONVERSATION: &str = "codex";
pub(crate) const CONVERSATION_LENGTH: usize = 48;
pub(crate) const CONVERSATION_MARK: char = ':';
pub(crate) const WORKER_PREFIX: &str = "worker:";
pub(crate) const WORKER_HINT: &str = "Use worker:<unit>/<worker>.";
pub(crate) const OTHER_PREFIXES: [&str; 2] = ["uds:", WORKER_PREFIX];
pub(crate) const STAFF_ID_LENGTH: usize = 12;
pub(crate) const STAFF_ID_LETTER: char = 's';
pub(crate) const STAFF_PREFIX: &str = "staff:";
pub(crate) const USER: &str = "user";

// Commands and output
pub(crate) const FAILURE_STATUS: u8 = 1;
pub(crate) const HELP_OPTION: &str = "--help";
pub(crate) const HOOK: &str = "hook";
/// Each character that a reader can take as a line break.
pub(crate) const LINE_BREAKS: [char; 10] = [
    '\r', '\n', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];
/// Other readers match this spelling.
pub(crate) const NATIVE_ID_LABEL: &str = "Sender native id:";
pub(crate) const OPTION_PREFIX: char = '-';
pub(crate) const PROGRAM: &str = "cargo-courier";
pub(crate) const SEND_HINT: &str = "Use send.py";
pub(crate) const USAGE_STATUS: u8 = 2;
pub(crate) const VERSION_OPTION: &str = "--version";

// Files and folders
pub(crate) const DAMAGED: &str = "damaged";
const HOME_SETTINGS: &str = ".claude/config";
const HOME_STAFF_RECORD: &str = ".local/state/staff/staff.json";
const HOME_STATE: &str = ".local/state";
pub(crate) const LOCK: &str = "lock";
pub(crate) const NEW: &str = "new";
pub(crate) const PRIVATE_FOLDER_MODE: u32 = 0o700;
pub(crate) const READ: &str = "read";
pub(crate) const TMP: &str = "tmp";
pub(crate) const WAIT: &str = "wait";

// Environment variables
const HOME: &str = "HOME";
const SETTINGS_DIRECTORY: &str = "CONF_DIR";
const STAFF_FILE: &str = "STAFF_FILE";
const STATE_HOME: &str = "XDG_STATE_HOME";
const ZONE_FOLDER: &str = "TZDIR";

// Time zones
/// The largest zone file. The files of the zone database are much smaller.
pub(crate) const ZONE_FILE_BYTES: usize = 65_536;
/// The folders of the zone database. `TZDIR` comes before them.
const ZONE_FOLDERS: [&str; 2] = ["/etc/zoneinfo", "/usr/share/zoneinfo"];
/// The labels of the rule in a zone file: the standard time and the summer time.
pub(crate) const ZONE_RULE_LABELS: usize = 2;
pub(crate) const ZONE_TIME_FORMAT: &str = "%Y-%m-%d %H:%M";
/// The bytes of the shortest transition in a zone file: a time of 4 bytes and the index of its
/// label.
pub(crate) const ZONE_TRANSITION_BYTES: usize = 5;

// Paths
/// No variable names the home folder.
#[derive(Debug, thiserror::Error)]
#[error("`HOME` is not set")]
pub(crate) struct HomeError;

/// The folder of the settings files: `$CONF_DIR` or `~/.claude/config`.
pub(crate) fn settings_directory() -> Result<PathBuf, HomeError> {
    path_variable(SETTINGS_DIRECTORY).map_or_else(|| in_home(HOME_SETTINGS), Ok)
}

/// The folder that holds the mailboxes and other lasting state.
pub(crate) fn state_root() -> Result<PathBuf, HomeError> {
    let state_home = absolute_path_variable(STATE_HOME).map_or_else(|| in_home(HOME_STATE), Ok)?;
    Ok(state_home.join(PROGRAM))
}

pub(crate) fn staff_record() -> Result<PathBuf, HomeError> {
    path_variable(STAFF_FILE).map_or_else(|| in_home(HOME_STAFF_RECORD), Ok)
}

/// The folders of the zone files, in the order of the search. `TZDIR` can be absent in a service.
pub(crate) fn zone_folders() -> Vec<PathBuf> {
    path_variable(ZONE_FOLDER)
        .into_iter()
        .chain(ZONE_FOLDERS.map(PathBuf::from))
        .collect()
}

pub(crate) fn in_home(path: &str) -> Result<PathBuf, HomeError> {
    path_variable(HOME)
        .map(|home| home.join(path))
        .ok_or(HomeError)
}

pub(crate) fn runtime_folder() -> PathBuf {
    absolute_path_variable("XDG_RUNTIME_DIR").unwrap_or_else(|| {
        let uid = process::getuid().as_raw();
        PathBuf::from(format!("/run/user/{uid}"))
    })
}

/// A folder of the XDG rules, which tell a program to ignore a relative path.
fn absolute_path_variable(name: &str) -> Option<PathBuf> {
    path_variable(name).filter(|path| path.is_absolute())
}

fn path_variable(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}
