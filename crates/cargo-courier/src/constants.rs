//! Names, limits and paths that several modules use.

use std::env;
use std::path::PathBuf;
use std::time::Duration;

use crate::cli::arguments::OptionForm;

// address
/// The first word in the text of a Claude conversation.
pub(crate) const CLAUDE_CONVERSATION: &str = "session";
/// The first word in the text of a Codex conversation.
pub(crate) const CODEX_CONVERSATION: &str = "codex";
/// The mark between the first word and the ID in the address of a conversation.
pub(crate) const CONVERSATION_MARK: char = ':';
/// The prefixes of the addresses that the crate does not deliver to.
pub(crate) const OTHER_PREFIXES: [&str; 2] = ["uds:", "worker:"];
pub(crate) const STAFF_PREFIX: &str = "staff:";
/// The address that names the user and not an agent.
pub(crate) const USER: &str = "user";

// budget
/// The longest deadline. A larger limit from the settings gives this one.
pub(crate) const LONGEST_DEADLINE: Duration = Duration::from_hours(24);
/// The part of a deadline that stays free for the shutdown of the process.
pub(crate) const SHUTDOWN_HEADROOM: Duration = Duration::from_millis(50);

// command line
/// The width of the command names in the usage text.
pub(crate) const COMMAND_WIDTH: usize = 12;
pub(crate) const FAILURE_STATUS: u8 = 3;
pub(crate) const HELP_OPTION: &str = "--help";
pub(crate) const OPTION_PREFIX: char = '-';
pub(crate) const PROGRAM: &str = "cargo-courier";
/// The command that `ssh` starts on another machine.
pub(crate) const RECEIVE: &str = "receive";
pub(crate) const USAGE_STATUS: u8 = 2;
pub(crate) const VERSION_OPTION: &str = "--version";

// http
/// The end of the head of a request and of a reply.
pub(crate) const HEAD_END: &[u8] = b"\r\n\r\n";

// identity
pub(crate) const CHECKSUM_LENGTH: usize = 64;
pub(crate) const CHECKSUM_PREFIX: &str = "sha256:";
/// The longest conversation ID. A native ID is a UUID of 36 characters. The largest receipt entry
/// must fit `RECEIPT_ENTRY_BYTES` with an ID of this length.
pub(crate) const CONVERSATION_LENGTH: usize = 48;
pub(crate) const STAFF_ID_LENGTH: usize = 12;
pub(crate) const STAFF_ID_LETTER: char = 's';
pub(crate) const STAFF_MAILBOX_PREFIX: &str = "staff-";
/// The bytes of an ID after its time.
pub(crate) const UUID_RANDOM_BYTES: usize = 10;

// message options
pub(crate) const FROM: &str = "--from";
pub(crate) const HERE: &str = "--here";
/// The ID of a message.
pub(crate) const ID: &str = "--id";
pub(crate) const MACHINE: &str = "--machine";
/// Each option of `status`.
pub(crate) const STATUS_OPTIONS: [(&str, OptionForm); 5] = [
    (FROM, OptionForm::Value),
    (HERE, OptionForm::Flag),
    (ID, OptionForm::Value),
    (MACHINE, OptionForm::Value),
    (TO, OptionForm::Value),
];
pub(crate) const TO: &str = "--to";

// paths
const HOME_PROJECTS: &str = ".claude/projects";
const HOME_SESSIONS: &str = ".claude/sessions";
const HOME_SETTINGS: &str = ".claude/config";
const HOME_STAFF_RECORD: &str = ".local/state/staff/staff.json";
const HOME_STATE: &str = ".local/state";
/// The bytes of the address of a local socket on macOS, which has the shorter one.
pub(crate) const MACOS_SOCKET_PATH_BYTES: usize = 104;
/// The mode of each folder that the crate creates.
pub(crate) const PRIVATE_FOLDER_MODE: u32 = 0o700;
const RUN_FOLDER: &str = "run";
/// The bytes of the address of a local socket. The last one is a zero byte.
pub(crate) const SOCKET_PATH_BYTES: usize = if cfg!(target_os = "macos") {
    MACOS_SOCKET_PATH_BYTES
} else {
    108
};

// result
/// The label of the line with the ID of the message.
pub(crate) const SEND_ID: &str = "SEND_ID";
/// The label of the line with the state of the delivery.
pub(crate) const SEND_STATE: &str = "SEND_STATE";

// socket
/// The bytes of one write. A socket takes a write of this size in one step, so an error of the
/// first write proves that no byte left.
pub(crate) const WRITE_CHUNK_BYTES: usize = 4_096;

// text
/// Each character that a reader can take as a line break.
pub(crate) const LINE_BREAKS: [char; 10] = [
    '\r', '\n', '\u{b}', '\u{c}', '\u{1c}', '\u{1d}', '\u{1e}', '\u{85}', '\u{2028}', '\u{2029}',
];

// variables
const HOME: &str = "HOME";
/// The file that gets the count of the bytes that a command read. `measure` sets this variable.
pub(crate) const MEASURE_FILE: &str = "COURIER_MEASURE_FILE";
const RUNTIME_DIRECTORY: &str = "XDG_RUNTIME_DIR";
const SESSIONS_DIRECTORY: &str = "NOTIFIER_SESSIONS_DIR";
const SETTINGS_DIRECTORY: &str = "CONF_DIR";
const STAFF_FILE: &str = "STAFF_FILE";
const STATE_HOME: &str = "XDG_STATE_HOME";
const ZONE_FOLDER: &str = "TZDIR";

// zone
/// The largest zone file. The files of the zone database are much smaller.
pub(crate) const ZONE_FILE_BYTES: usize = 65_536;
/// The folders of the zone database. `TZDIR` comes before them.
const ZONE_FOLDERS: [&str; 2] = ["/etc/zoneinfo", "/usr/share/zoneinfo"];
/// The labels of the rule in a zone file: the standard time and the summer time.
pub(crate) const ZONE_RULE_LABELS: usize = 2;
pub(crate) const ZONE_SECOND_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
pub(crate) const ZONE_TIME_FORMAT: &str = "%Y-%m-%d %H:%M";
/// The bytes of the shortest transition in a zone file: a time of 4 bytes and the index of its
/// label.
pub(crate) const ZONE_TRANSITION_BYTES: usize = 5;

/// No variable names the home folder.
#[derive(Debug, thiserror::Error)]
#[error("`HOME` is not set")]
pub(crate) struct HomeError;

/// The folder of the Claude session records: `$NOTIFIER_SESSIONS_DIR` or `~/.claude/sessions`.
/// The program does not find a session record in another place.
pub(crate) fn session_records() -> Result<PathBuf, HomeError> {
    path_variable(SESSIONS_DIRECTORY).map_or_else(|| in_home(HOME_SESSIONS), Ok)
}

/// The folder of the settings files: `$CONF_DIR` or `~/.claude/config`.
pub(crate) fn settings_directory() -> Result<PathBuf, HomeError> {
    path_variable(SETTINGS_DIRECTORY).map_or_else(|| in_home(HOME_SETTINGS), Ok)
}

/// The folder that holds the mailboxes and other lasting state.
pub(crate) fn state_root() -> Result<PathBuf, HomeError> {
    let state_home = absolute_path_variable(STATE_HOME).map_or_else(|| in_home(HOME_STATE), Ok)?;
    Ok(state_home.join(PROGRAM))
}

/// The folder of the sockets. It is inside the state root where no runtime folder exists.
pub(crate) fn run_root() -> Result<PathBuf, HomeError> {
    absolute_path_variable(RUNTIME_DIRECTORY).map_or_else(
        || Ok(state_root()?.join(RUN_FOLDER)),
        |runtime| Ok(runtime.join(PROGRAM)),
    )
}

/// The file of `MEASURE_FILE`. A command that `measure` does not start has none.
pub(crate) fn measure_file() -> Option<PathBuf> { path_variable(MEASURE_FILE) }

/// The staff record: `$STAFF_FILE` or `~/.local/state/staff/staff.json`.
pub(crate) fn staff_record() -> Result<PathBuf, HomeError> {
    path_variable(STAFF_FILE).map_or_else(|| in_home(HOME_STAFF_RECORD), Ok)
}

/// The folder of the Claude transcripts, `~/.claude/projects`, with one folder for each project.
/// A transcript in another place gives no route.
pub(crate) fn transcripts() -> Result<PathBuf, HomeError> { in_home(HOME_PROJECTS) }

/// The folders of the zone files, in the order of the search. `TZDIR` can be absent in a service.
pub(crate) fn zone_folders() -> Vec<PathBuf> {
    path_variable(ZONE_FOLDER)
        .into_iter()
        .chain(ZONE_FOLDERS.map(PathBuf::from))
        .collect()
}

fn in_home(path: &str) -> Result<PathBuf, HomeError> {
    path_variable(HOME)
        .map(|home| home.join(path))
        .ok_or(HomeError)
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
