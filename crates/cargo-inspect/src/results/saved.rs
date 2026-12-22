use std::fs;
use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Seek;
use std::io::SeekFrom;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Utc;
use tempfile::NamedTempFile;

use super::Environment;
use super::key::Membership;
use super::key::StepKeys;
use super::key::VerdictKey;
use crate::call::SavedResults;
use crate::constants::PREFIX;

const CACHE_FOLDER: &str = "verify_cache";
const LOST_TOKEN: u8 = 125;
const USAGE_ERROR: u8 = 2;
const SANDBOX_ERROR: u8 = 3;
const SIGNAL_STATUS: u8 = 128;

const fn lint_failure(status: u8) -> bool {
    !matches!(
        status,
        0 | USAGE_ERROR | SANDBOX_ERROR | LOST_TOKEN | SIGNAL_STATUS..
    )
}

#[derive(Debug)]
pub(super) enum ResultStore {
    Disabled,
    Folder(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Transfer {
    Plain,
    Env,
    Fetch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Machine {
    Any,
    Local,
    Mac,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Host {
    Local,
    Mac,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LookupStage {
    First,
    AfterWait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DisplayMode {
    Full,
    Filter,
}
pub(super) struct LookupFacts<'a> {
    pub(super) words:       &'a str,
    pub(super) stage:       LookupStage,
    pub(super) display:     DisplayMode,
    pub(super) limit:       Duration,
    pub(super) environment: &'a Environment,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Miss {
    Disabled,
    Machine,
    Missing,
    Damaged,
    Tools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SavedTime {
    Seconds(u64),
    Missing,
    Invalid,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Lookup {
    Reused {
        lines: Vec<u8>,
        saved: SavedTime,
    },
    Replayed {
        status: u8,
        lines:  Vec<u8>,
        saved:  SavedTime,
    },
    UnknownPackage(String),
    Miss(Miss),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Judgment {
    Complete,
    Killed,
    PlacementFailed,
    IncompleteFix,
    FixLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Execution {
    Single(Host),
    Dual,
    RemoteMend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Claim {
    Returned,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Same,
    Changed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Zone<'a> {
    User(FixedOffset, &'a str),
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Run<'a> {
    pub(super) status:    u8,
    pub(super) judgment:  Judgment,
    pub(super) execution: Execution,
    pub(super) claim:     Claim,
    pub(super) source:    Source,
    pub(super) words:     &'a str,
    pub(super) role:      &'a str,
    pub(super) seconds:   u64,
    pub(super) zone:      Zone<'a>,
    pub(super) time:      DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Record {
    Recorded,
    Line(String),
    Silent,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Activity {
    OutsideSession,
    Session(PathBuf),
}

impl ResultStore {
    pub(super) fn activity(env: &Environment) -> Activity {
        env.get("UNIT_SESSION_DIR")
            .filter(|s| !s.is_empty())
            .map_or(Activity::OutsideSession, |s| Activity::Session(s.into()))
    }

    pub(super) fn new(env: &Environment, transfer: Transfer) -> Self {
        if transfer != Transfer::Plain {
            return Self::Disabled;
        }
        ["UNIT_RUN_DIR", "UNIT_SESSION_DIR"]
            .iter()
            .find_map(|name| env.get(*name).filter(|value| !value.is_empty()))
            .map_or(Self::Disabled, |path| {
                Self::Folder(Path::new(path).join(CACHE_FOLDER))
            })
    }

    pub(super) fn lookup(
        &self,
        keys: &StepKeys,
        machine: Machine,
        facts: &LookupFacts<'_>,
    ) -> Lookup {
        let Self::Folder(folder) = self else {
            return Lookup::Miss(Miss::Disabled);
        };
        if keys.saved == SavedResults::Ignore {
            return Lookup::Miss(Miss::Disabled);
        }
        let lint = match keys.verdict {
            VerdictKey::UnknownTools => return Lookup::Miss(Miss::Tools),
            VerdictKey::Lint(_) => true,
            VerdictKey::Test(_) => false,
        };
        if machine == Machine::Other || (lint && machine == Machine::Mac) {
            return Lookup::Miss(Miss::Machine);
        }
        let base = folder.join(keys.verdict.to_string());
        let mut reason = Miss::Missing;
        let mut recheck = lint && facts.stage == LookupStage::AfterWait;
        for kind in [Kind::Pass, Kind::Fail] {
            if kind == Kind::Fail && !lint {
                break;
            }
            let path = base.with_extension(kind.extension());
            if !path.is_file() {
                continue;
            }
            if recheck {
                if !keys.tools.current(facts.environment, facts.limit) {
                    return Lookup::Miss(Miss::Tools);
                }
                recheck = false;
            }
            let text = match fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Lookup::Miss(Miss::Missing);
                },
                Err(_) => return Lookup::Miss(Miss::Damaged),
            };
            let Ok(record) = Entry::parse(kind, &text) else {
                return Lookup::Miss(Miss::Damaged);
            };
            if kind == Kind::Pass
                && matches!(
                    (machine, record.host),
                    (Machine::Mac, Host::Local) | (Machine::Local, Host::Mac)
                )
            {
                reason = Miss::Machine;
                continue;
            }
            if let Membership::Unknown(name) = &keys.membership {
                return Lookup::UnknownPackage(name.clone());
            }
            return record.answer(facts, &base.with_extension("log"));
        }
        Lookup::Miss(reason)
    }

    pub(super) fn record(
        &self,
        start: &StepKeys,
        end: &StepKeys,
        log: &Path,
        run: &Run<'_>,
        env: &Environment,
        limit: Duration,
    ) -> io::Result<Record> {
        let Self::Folder(folder) = self else {
            return Ok(Record::Silent);
        };
        if run.claim == Claim::Lost || run.source == Source::Changed || run.status == LOST_TOKEN {
            return Ok(Record::Silent);
        }
        let command = match (&start.verdict, &end.verdict) {
            (VerdictKey::Test(_), VerdictKey::Test(_)) if run.status == 0 => "test",
            (VerdictKey::Lint(_), VerdictKey::Lint(_))
                if matches!(run.execution, Execution::Single(_))
                    && (run.status == 0
                        || (lint_failure(run.status) && run.judgment == Judgment::Complete))
                    && start.tools.current(env, limit) =>
            {
                "lint"
            },
            _ => return Ok(Record::Silent),
        };
        if start.verdict != end.verdict {
            return Ok(if start.content == end.content {
                Record::Silent
            } else {
                Record::Line(format!(
                    "{PREFIX} the tree changed while {command} ran, so this result was not recorded; the next {command} runs again.\n"
                ))
            });
        }
        fs::create_dir_all(folder)?;
        let base = folder.join(start.verdict.to_string());
        let mut metadata = NamedTempFile::new_in(folder)?;
        let kind = if run.status == 0 {
            Kind::Pass
        } else {
            Kind::Fail
        };
        run.write(&mut metadata)?;
        let mut output = NamedTempFile::new_in(folder)?;
        io::copy(&mut fs::File::open(log)?, &mut output)?;
        // A stop after the log changes must leave no older verdict.
        for old in [Kind::Pass, Kind::Fail] {
            if let Err(error) = fs::remove_file(base.with_extension(old.extension()))
                && error.kind() != ErrorKind::NotFound
            {
                return Err(error);
            }
        }
        output.persist(base.with_extension("log"))?;
        metadata.persist(base.with_extension(kind.extension()))?;
        Ok(Record::Recorded)
    }
}

impl Run<'_> {
    fn write(&self, file: &mut NamedTempFile) -> io::Result<()> {
        let mac = self.execution == Execution::Single(Host::Mac);
        let verb = match self.status {
            0 if mac => "passed on the Mac".to_owned(),
            0 => "passed".to_owned(),
            code => format!("failed with status {code}"),
        };
        let clock = match self.zone {
            Zone::User(offset, label) => format!(
                "{} {label}",
                self.time.with_timezone(&offset).format("%Y-%m-%d %H:%M:%S")
            ),
            Zone::Unavailable => self.time.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
        };
        let role = if self.role.is_empty() {
            "the unit director"
        } else {
            self.role
        };
        writeln!(
            file,
            "`verify.sh {}` {verb} {clock}, run by {role}",
            self.words
        )?;
        writeln!(file, "saved_s={}\nstatus={}", self.seconds, self.status)?;
        if mac {
            writeln!(file, "host=mac")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Pass,
    Fail,
}

impl Kind {
    const fn extension(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}
struct Entry<'a> {
    first:  &'a str,
    host:   Host,
    status: u8,
    saved:  SavedTime,
}

impl<'a> Entry<'a> {
    fn parse(kind: Kind, text: &'a str) -> Result<Self, Miss> {
        let mut lines = text.lines();
        let first = lines
            .next()
            .filter(|s| s.starts_with("`verify.sh ") && s[1..].contains("` "))
            .ok_or(Miss::Damaged)?;
        let mut host = Host::Local;
        let mut status = None;
        let mut saved = SavedTime::Missing;
        for line in lines {
            if let Some(value) = line.strip_prefix("status=") {
                if status.is_some() {
                    return Err(Miss::Damaged);
                }
                status = Some(value.parse::<u8>().map_err(|_| Miss::Damaged)?);
            } else if let Some(value) = line.strip_prefix("host=") {
                if value != "mac" {
                    return Err(Miss::Damaged);
                }
                host = Host::Mac;
            } else if let Some(value) = line.strip_prefix("saved_s=") {
                saved = value.parse().map_or(SavedTime::Invalid, SavedTime::Seconds);
            }
        }
        let status = match (kind, status) {
            (Kind::Pass, None | Some(0)) => 0,
            (Kind::Fail, Some(code)) if lint_failure(code) => code,
            _ => return Err(Miss::Damaged),
        };
        Ok(Self {
            first,
            host,
            status,
            saved,
        })
    }

    fn answer(&self, facts: &LookupFacts<'_>, log: &Path) -> Lookup {
        let word = if self.status == 0 { "PASS" } else { "FAIL" };
        let first = self.first;
        let mut lines = if facts.display == DisplayMode::Filter {
            format!(
                "{PREFIX} {word} (recorded), skipped — {first}; the tree and every input are unchanged since, so nothing was built or run (--no-cache runs it anyway).\n"
            )
        } else {
            format!("{PREFIX} {word} (recorded) — {first}\n")
        }.into_bytes();
        if facts.display == DisplayMode::Full {
            if !first.contains(&format!("`verify.sh {}`", facts.words)) {
                let _ = writeln!(
                    lines,
                    "{PREFIX} lint covers the workspace and every changed member, so that result answers this package too."
                );
            }
            if self.status == 0 {
                let _ = writeln!(
                    lines,
                    "{PREFIX} the tree and every input are unchanged since, so nothing was rebuilt or re-run.\n{PREFIX} that run's output is {}; its last lines:",
                    log.display()
                );
                let last = tail(log).unwrap_or_default();
                lines.extend_from_slice(&last);
                let _ = writeln!(
                    lines,
                    "{PREFIX} add --no-cache to run it anyway (a flake hunt)."
                );
            } else {
                let _ = writeln!(
                    lines,
                    "{PREFIX} the tree and every input are unchanged since, so lint would fail the same way; nothing was re-run. Its output:"
                );
                if let Ok(mut file) = fs::File::open(log) {
                    let _ = file.read_to_end(&mut lines);
                }
                let _ = writeln!(
                    lines,
                    "{PREFIX} FAIL (recorded), status {}: fix the error above, wherever it is in the workspace, then lint again. --no-cache runs it anyway.",
                    self.status
                );
            }
        }
        if self.status == 0 {
            Lookup::Reused {
                lines,
                saved: self.saved,
            }
        } else {
            Lookup::Replayed {
                status: self.status,
                lines,
                saved: self.saved,
            }
        }
    }
}

fn tail(log: &Path) -> io::Result<Vec<u8>> {
    let mut file = fs::File::open(log)?;
    let end = file.seek(SeekFrom::End(0))?;
    let mut size = 8192_u64;
    let mut bytes = Vec::new();
    loop {
        let offset = end.saturating_sub(size);
        file.seek(SeekFrom::Start(offset))?;
        bytes.clear();
        file.read_to_end(&mut bytes)?;
        let content = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        if let Some((index, _)) = content
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, byte)| **byte == b'\n')
            .nth(4)
        {
            return Ok(bytes.split_off(index + 1));
        }
        if offset == 0 {
            return Ok(bytes);
        }
        size = size.saturating_mul(2);
    }
}
