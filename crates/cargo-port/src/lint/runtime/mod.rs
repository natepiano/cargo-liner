mod command;
mod handle;
mod pause_state;
mod request;
mod run_origin;
mod supervisor;

use std::collections::HashMap;
use std::collections::HashSet;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::process::Child;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU8;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::mpsc::Receiver as StdReceiver;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender as StdSender;
use std::thread;
use std::thread::JoinHandle;
use std::time::Instant;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Local;
use command::RunAttempt;
use command::RunCommandsConfig;
use command::publish_status;
use command::run_commands_for_project;
pub use handle::StartupLintRequestTime;
pub(crate) use pause_state::LintPause;
use pause_state::PauseState;
pub(crate) use pause_state::ProjectPause;
pub use request::RegisterProjectRequest;
use request::project_availability;
pub use request::project_is_eligible;
pub use run_origin::LintRunOrigin;
pub use supervisor::RuntimeHandle;
pub use supervisor::SpawnResult;
pub use supervisor::spawn;

use super::cache_size_index;
use super::cached_status::CachedLintStatus;
use super::command::LintCommand;
use super::command::LintCommandStatus;
use super::constants::DEFER_EXIT_CODE;
use super::constants::DEFER_RETRY;
use super::constants::DELETE_LINT_DEBOUNCE;
use super::constants::FILE_LOCK_WAIT_MARKER;
use super::constants::LINT_DEBOUNCE;
use super::constants::STOP_POLL;
use super::history;
use super::latest_lint_record;
use super::latest_lint_record::LatestLintRecord;
use super::paths;
use super::run::LintRun;
use super::run::LintRunStatus;
use super::status;
use super::status::LintRunPhase;
use super::status::LintStatus;
use super::trigger::LintEventKind;
use super::trigger::LintTriggerEvent;
use super::trigger::LintTriggerKind;
use crate::channel::Sender;
use crate::config::CargoPortConfig;
use crate::config::DiscoveryLint;
use crate::config::LintCommandConfig;
use crate::config::LintConfig;
use crate::constants::CARGO_TOML;
use crate::project;
use crate::project::AbsolutePath;
use crate::scan::BackgroundMsg;

enum LintChildOwnership {
    Idle,
    Running(Child),
}

type ChildSlot = Arc<Mutex<LintChildOwnership>>;
