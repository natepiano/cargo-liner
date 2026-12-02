//! Read the staff records that identify proposal owners.

use std::collections::HashMap;
use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Read as _;
use std::io::Seek as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use nix::unistd::gethostname;
use serde::Deserialize;
use serde::Serialize;
use serde::de::value::StrDeserializer;
use serde_json::Value;

use super::constants::REMOTE_SECONDS_KEY;
use super::constants::SSH_UNREACHABLE;
use super::constants::STAFF_AUTHORITY;
use super::constants::STAFF_CONFIG_ENV;
use super::constants::STAFF_FILE_ENV;
use super::constants::STAFF_POLL_MILLIS;
use super::constants::STAFF_SNAPSHOT_COMMAND;
use crate::home_path;
use crate::home_path::HomePathError;
use crate::outside_reads;
use crate::queue::request::QueueError;

#[derive(Serialize)]
pub(crate) struct DecisionStaff {
    rows: Vec<Member>,
}

#[derive(Deserialize)]
struct StaffDocument {
    #[serde(default)]
    schema: Value,
    rows:   Vec<Value>,
}

enum StaffAuthority {
    Local(PathBuf),
    Natedev,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Member {
    pub(super) id:     String,
    pub(super) kind:   MemberKind,
    pub(super) parent: Parent,
    name:              String,
    #[serde(default)]
    current_session:   String,
    #[serde(default)]
    pub(super) doc:    Option<Document>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MemberKind {
    Unit,
    Showrunner,
    Producer,
    Worker,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub(super) enum Parent {
    ReportsTo(String),
    Root,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Document {
    pub(super) path:    PathBuf,
    pub(super) machine: String,
}

impl DecisionStaff {
    pub(super) fn read() -> Result<Self, QueueError> {
        match StaffAuthority::find()? {
            StaffAuthority::Local(path) => {
                let staff = Self::read_local(&path)?;
                outside_reads::record_decision_staff(&path, &staff);
                Ok(staff)
            },
            StaffAuthority::Natedev => {
                outside_reads::unrecordable();
                Self::decode(&read_natedev()?)
            },
        }
    }

    pub(crate) fn read_local(path: &Path) -> Result<Self, QueueError> {
        let bytes = fs::read(path).map_err(|source| QueueError::StaffRecord {
            path: path.to_owned(),
            source,
        })?;
        Self::decode(&bytes)
    }

    fn decode(bytes: &[u8]) -> Result<Self, QueueError> {
        let document: StaffDocument =
            serde_json::from_slice(bytes).map_err(QueueError::StaffDecode)?;
        if !matches!(document.schema.as_u64(), Some(1 | 2)) {
            return Err(QueueError::StaffSchema(document.schema));
        }
        let rows = document
            .rows
            .into_iter()
            .filter(|row| {
                !row.get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(unknown_kind)
            })
            .map(serde_json::from_value)
            .collect::<Result<Vec<Member>, _>>()
            .map_err(QueueError::StaffDecode)?;
        let mut staff = Self { rows };
        staff.rows.sort_by(|first, second| first.id.cmp(&second.id));
        Ok(staff)
    }

    pub(super) fn productions(&self) -> impl Iterator<Item = &Member> {
        self.rows.iter().filter(|row| row.kind.is_production())
    }

    pub(super) fn has_unit(&self, owner: &str) -> bool {
        self.rows
            .iter()
            .any(|row| row.kind == MemberKind::Unit && row.parent.is(owner))
    }

    pub(super) fn member(&self, reference: &str) -> Option<&Member> {
        self.rows
            .iter()
            .find(|row| row.id == reference)
            .or_else(|| {
                self.rows
                    .iter()
                    .find(|row| row.current_session == reference)
            })
            .or_else(|| self.by_path(reference))
    }

    fn by_path(&self, reference: &str) -> Option<&Member> {
        let parts: Vec<_> = reference.split('/').collect();
        if parts.len() > 4 || parts.iter().any(|name| name.is_empty()) {
            return None;
        }
        let (root, names) = parts.split_first()?;
        let mut row = unique(
            self.rows
                .iter()
                .filter(|row| row.kind.is_production() && row.name == *root),
        )?;
        for name in names {
            row = unique(self.rows.iter().filter(|member| {
                member.kind != MemberKind::Showrunner
                    && member.parent.is(&row.id)
                    && member.name == *name
            }))?;
        }
        Some(row)
    }
}

impl MemberKind {
    const fn is_production(&self) -> bool { matches!(self, Self::Showrunner | Self::Producer) }
}

impl Parent {
    pub(super) fn is(&self, owner: &str) -> bool {
        matches!(self, Self::ReportsTo(parent) if parent == owner)
    }
}

fn unique<'a>(mut rows: impl Iterator<Item = &'a Member>) -> Option<&'a Member> {
    let row = rows.next()?;
    rows.next().is_none().then_some(row)
}

impl StaffAuthority {
    fn find() -> Result<Self, QueueError> {
        if let Some(path) = outside_reads::var_os(STAFF_FILE_ENV).filter(|path| !path.is_empty()) {
            return Ok(Self::Local(expand_home(Path::new(&path))?));
        }
        if other_machine()? == STAFF_AUTHORITY {
            return Ok(Self::Natedev);
        }
        let home = home_path::directory().map_err(|_| QueueError::StaffHome)?;
        Ok(Self::Local(home.join(".local/state/staff/staff.json")))
    }
}

fn read_natedev() -> Result<Vec<u8>, QueueError> {
    let timeout = remote_seconds()?;
    let mut stdout = tempfile::tempfile().map_err(|_| QueueError::StaffAuthorityUnavailable)?;
    let mut stderr = tempfile::tempfile().map_err(|_| QueueError::StaffAuthorityUnavailable)?;
    let output = stdout
        .try_clone()
        .map_err(|_| QueueError::StaffAuthorityUnavailable)?;
    let errors = stderr
        .try_clone()
        .map_err(|_| QueueError::StaffAuthorityUnavailable)?;
    let mut child = Command::new("ssh")
        .args([
            "-o",
            "BatchMode=yes",
            STAFF_AUTHORITY,
            STAFF_SNAPSHOT_COMMAND,
        ])
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(errors)
        .spawn()
        .map_err(|_| QueueError::StaffAuthorityUnavailable)?;
    let Ok(StaffChild::Exited(status)) = wait_for_staff(&mut child, timeout) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(QueueError::StaffAuthorityUnavailable);
    };
    if status.success() {
        return read_output(&mut stdout);
    }
    let errors = read_output(&mut stderr)?;
    let detail = String::from_utf8_lossy(&errors);
    let detail = detail.trim();
    if status.code() == Some(SSH_UNREACHABLE) || detail.is_empty() {
        return Err(QueueError::StaffAuthorityUnavailable);
    }
    Err(QueueError::StaffAuthority(detail.to_owned()))
}

enum StaffChild {
    Exited(ExitStatus),
    TimedOut,
}

fn wait_for_staff(child: &mut Child, timeout: Duration) -> io::Result<StaffChild> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(StaffChild::Exited(status));
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(StaffChild::TimedOut);
        }
        thread::sleep(remaining.min(Duration::from_millis(STAFF_POLL_MILLIS)));
    }
}

fn read_output(file: &mut File) -> Result<Vec<u8>, QueueError> {
    let mut read = || -> io::Result<Vec<u8>> {
        file.rewind()?;
        let mut content = Vec::new();
        let _ = file.read_to_end(&mut content)?;
        Ok(content)
    };
    read().map_err(|_| QueueError::StaffAuthorityUnavailable)
}

fn remote_seconds() -> Result<Duration, QueueError> {
    let explicit = outside_reads::var_os(STAFF_CONFIG_ENV).filter(|path| !path.is_empty());
    let path = match &explicit {
        Some(path) => expand_home(Path::new(path))?,
        None => config_directory()?.join("staff.conf"),
    };
    let text = outside_reads::read_to_string(&path).map_err(|source| QueueError::StaffConfig {
        path: path.clone(),
        source,
    })?;
    let settings = machine_settings(&text);
    let host = short_host_name()?;
    let seconds = effective_setting(&settings, REMOTE_SECONDS_KEY, &host)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|&value| value >= 0.001)
        .and_then(|value| Duration::try_from_secs_f64(value).ok())
        .ok_or(QueueError::StaffRemoteSeconds(path))?;
    Ok(seconds)
}

fn other_machine() -> Result<String, QueueError> {
    let path = config_directory()?.join("machines.conf");
    let text = match outside_reads::read_to_string(&path) {
        Ok(text) => text,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                && outside_reads::var_os("CONF_DIR").is_none() =>
        {
            return Ok(if cfg!(target_os = "macos") {
                STAFF_AUTHORITY
            } else {
                "mac"
            }
            .to_owned());
        },
        Err(source) => return Err(QueueError::WorkstationConfig { path, source }),
    };
    let settings = machine_settings(&text);
    let host = short_host_name()?;
    let platform = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    effective_setting(&settings, "aliases", &host)
        .into_iter()
        .flat_map(str::split_whitespace)
        .find(|alias| {
            effective_setting(&settings, &format!("{alias}.platform"), &host)
                .is_some_and(|value| value != platform)
        })
        .map(str::to_owned)
        .ok_or(QueueError::UnknownWorkstation(path))
}

fn config_directory() -> Result<PathBuf, QueueError> {
    match outside_reads::var_os("CONF_DIR").filter(|value| !value.is_empty()) {
        Some(path) => expand_home(Path::new(&path)),
        None => Ok(home_path::directory()
            .map_err(|_| QueueError::StaffHome)?
            .join(".claude/config")),
    }
}

fn short_host_name() -> Result<String, QueueError> {
    let name = gethostname().map_err(|error| QueueError::HostName(error.into()))?;
    let invalid = |error| QueueError::HostName(io::Error::new(ErrorKind::InvalidData, error));
    let name = name
        .to_str()
        .ok_or_else(|| invalid("the host name is not UTF-8"))?;
    let short = name
        .split('.')
        .next()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| invalid("the short host name is empty"))?;
    Ok(short.to_owned())
}

fn effective_setting<'a>(
    settings: &HashMap<&str, &'a str>,
    key: &str,
    host: &str,
) -> Option<&'a str> {
    settings
        .get(format!("{key}.{host}").as_str())
        .or_else(|| settings.get(key))
        .copied()
}

fn machine_settings(text: &str) -> HashMap<&str, &str> {
    let mut settings = HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with(['#', '[']) {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            let end = value
                .char_indices()
                .find_map(|(index, character)| {
                    (character == '#'
                        && (index == 0 || value[..index].ends_with(char::is_whitespace)))
                    .then_some(index)
                })
                .unwrap_or(value.len());
            settings
                .entry(key.trim())
                .or_insert_with(|| value[..end].trim_end());
        }
    }
    settings
}

fn expand_home(path: &Path) -> Result<PathBuf, QueueError> {
    match home_path::expand(path) {
        Ok(path) => Ok(path),
        Err(HomePathError::UnknownUser | HomePathError::InvalidUser(_)) => Ok(path.to_owned()),
        Err(HomePathError::MissingHome(_) | HomePathError::UserLookup) => {
            Err(QueueError::StaffHome)
        },
    }
}

fn unknown_kind(kind: &str) -> bool {
    matches!(
        MemberKind::deserialize(StrDeserializer::<serde::de::value::Error>::new(kind)),
        Ok(MemberKind::Unknown)
    )
}
