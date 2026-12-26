//! The report of a measurement as JSON and as a table.

use std::collections::BTreeMap;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Write;
use std::fs::File;
use std::io;
use std::io::Write as _;
use std::mem;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use super::child::ChildRecord;
use super::constants::FACT_TABLE_HEAD;
use super::constants::GROUP_TABLE_HEAD;
use super::constants::MEMORY_TABLE_HEAD;
use super::constants::REPORT_JSON;
use super::constants::REPORT_NOTES;
use super::constants::REPORT_TABLE;
use super::constants::STORAGE_TABLE_HEAD;
use super::constants::TABLE_HEAD;
use super::disk_use::DiskUse;
use super::microseconds;
use super::step::StepError;
use super::usage::ByteCounts;
use super::usage::Count;
use super::usage::MissingReason;
use super::usage::ResourceUsage;
use crate::constants::PROGRAM;

/// The usage of one command with its name in the scenario.
#[derive(Debug, Serialize)]
pub(super) struct NamedChild {
    pub(super) name:   String,
    #[serde(flatten)]
    pub(super) record: ChildRecord,
}

/// The commands of a run that have the same name.
#[derive(Debug, Serialize)]
pub(super) struct CommandGroup {
    pub(super) name:     String,
    pub(super) commands: usize,
    #[serde(rename = "longest_microseconds", with = "super::microseconds")]
    longest:             Duration,
    /// The largest processor time of one command.
    #[serde(rename = "largest_cpu_microseconds", with = "super::microseconds")]
    largest_cpu:         Duration,
    /// The largest number of one command for each count.
    largest:             ByteCounts,
    sum:                 ResourceUsage,
}

impl CommandGroup {
    /// The group `name` with no command.
    fn new(name: String) -> Self {
        Self {
            name,
            commands: 0,
            longest: Duration::ZERO,
            largest_cpu: Duration::ZERO,
            largest: ByteCounts::default(),
            sum: ResourceUsage::default(),
        }
    }

    fn add(&mut self, record: &ChildRecord) {
        self.commands += 1;
        self.longest = self.longest.max(record.elapsed());
        self.largest_cpu = self.largest_cpu.max(record.usage.cpu());
        self.largest = self.largest.largest(record.usage.bytes);
        self.sum = mem::take(&mut self.sum).plus(&record.usage);
    }
}

/// What one part of the state uses on the disk.
#[derive(Debug, Serialize)]
pub(super) struct StorageArea {
    pub(super) name:     String,
    #[serde(flatten)]
    pub(super) disk_use: DiskUse,
}

/// A number that a scenario found.
#[derive(Debug, Serialize)]
pub(super) struct Fact {
    pub(super) name:  &'static str,
    pub(super) value: u64,
}

/// A command that a scenario could not measure.
#[derive(Debug, Serialize)]
pub(super) struct MissingChild {
    pub(super) name:   &'static str,
    pub(super) reason: MissingReason,
}

/// The memory of `listen` at one moment.
#[derive(Debug, Serialize)]
pub(super) struct MemoryPoint {
    pub(super) moment:         &'static str,
    pub(super) resident_bytes: u64,
    /// The memory that the process adds to the machine.
    pub(super) added_bytes:    u64,
    /// The memory of the process in swap, where the system gives it apart from `added_bytes`.
    pub(super) swapped_bytes:  Count,
}

/// When the recipient recorded the message.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum FirstInput {
    Recorded {
        #[serde(rename = "microseconds", with = "super::microseconds")]
        after: Duration,
    },
    NotRecorded,
}

/// How long the mail stayed in the mailbox after the last `send`.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum MailboxTime {
    /// The end is the end of the `wake` that emptied the mailbox.
    Lasted {
        #[serde(rename = "microseconds", with = "super::microseconds")]
        time: Duration,
    },
    Direct,
    StillWaiting,
}

/// The size and the times of one delivery. They have no time of a model, because the fixture has
/// the work of the Courier.
#[derive(Debug, Serialize)]
pub(super) struct RouteTimes {
    pub(super) name:         &'static str,
    /// The bytes of the text that the recipient got, with the lines of the program.
    pub(super) notice_bytes: usize,
    /// The time from the start of the first `send` to the record of the message. The fixture makes
    /// this record at the approved request, before the command writes the message to the
    /// recipient.
    pub(super) first_input:  FirstInput,
    /// The time from the start of the first `send` to its result.
    #[serde(rename = "result_microseconds", with = "super::microseconds")]
    pub(super) result:       Duration,
    #[serde(rename = "mailbox")]
    pub(super) mailbox_time: MailboxTime,
}

impl Display for RouteTimes {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Delivery of {}: the notice had {} bytes, ",
            self.name, self.notice_bytes
        )?;
        match self.first_input {
            FirstInput::Recorded { after } => write!(
                formatter,
                "the first input was recorded after {} microseconds",
                microseconds::of(after)
            )?,
            FirstInput::NotRecorded => formatter.write_str("no input was recorded")?,
        }
        write!(
            formatter,
            ", the result of `send` came after {} microseconds, and ",
            microseconds::of(self.result)
        )?;
        match self.mailbox_time {
            MailboxTime::Lasted { time } => write!(
                formatter,
                "the mail was in the mailbox for {} microseconds.",
                microseconds::of(time)
            ),
            MailboxTime::Direct => formatter.write_str("no mailbox had the message."),
            MailboxTime::StillWaiting => formatter.write_str("the mailbox still has the message."),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(super) enum CaseEnd {
    Passed,
    Failed { cause: String },
}

/// The result of one case of the scenario `limits`.
#[derive(Debug, Serialize)]
pub(super) struct Case {
    pub(super) name: &'static str,
    #[serde(flatten)]
    pub(super) end:  CaseEnd,
}

/// One complete run of a scenario.
#[derive(Debug, Serialize)]
pub(super) struct Run {
    /// The lines that the scenario adds to the settings of its machine. A scenario with several
    /// machines gives none.
    pub(super) settings:        Vec<String>,
    pub(super) children:        Vec<NamedChild>,
    /// The commands of `group_commands`.
    pub(super) groups:          Vec<CommandGroup>,
    sum:                        ResourceUsage,
    /// The time from the start of the first command to the end of the last one.
    #[serde(rename = "elapsed_microseconds", with = "super::microseconds")]
    elapsed:                    Duration,
    /// The bytes that the state of the machine uses on the disk at the end.
    pub(super) allocated_bytes: u64,
    /// What the parts of a mailbox use on the disk at the end.
    pub(super) storage:         Vec<StorageArea>,
    pub(super) facts:           Vec<Fact>,
    /// The deliveries through a route.
    pub(super) routes:          Vec<RouteTimes>,
    /// The memory of a process that waits.
    pub(super) memory:          Vec<MemoryPoint>,
    /// The commands that this system cannot measure.
    pub(super) missing:         Vec<MissingChild>,
}

impl Run {
    pub(super) fn new(children: Vec<NamedChild>, allocated_bytes: u64) -> Self {
        let records = || children.iter().map(|child| &child.record);
        let start = records().map(|record| record.started).min();
        let end = records().map(|record| record.ended).max();
        Self {
            settings: Vec::new(),
            groups: Vec::new(),
            sum: records().fold(ResourceUsage::default(), |sum, record| {
                sum.plus(&record.usage)
            }),
            elapsed: end
                .unwrap_or_default()
                .saturating_sub(start.unwrap_or_default()),
            children,
            allocated_bytes,
            storage: Vec::new(),
            facts: Vec::new(),
            routes: Vec::new(),
            memory: Vec::new(),
            missing: Vec::new(),
        }
    }

    /// The record of the first command `name`.
    pub(super) fn child(&self, name: &str) -> Result<&ChildRecord, StepError> {
        self.children
            .iter()
            .find(|child| child.name == name)
            .map(|child| &child.record)
            .ok_or_else(|| StepError::Unexpected {
                step:  name.to_owned(),
                found: "no such command in the run".to_owned(),
            })
    }

    /// Moves the commands that share their name from `children` into one group for each name.
    pub(super) fn group_commands(&mut self) {
        let mut counts = BTreeMap::new();
        for child in &self.children {
            *counts.entry(child.name.clone()).or_insert(0_usize) += 1;
        }
        let (single, repeated) = self
            .children
            .drain(..)
            .partition::<Vec<_>, _>(|child| counts.get(&child.name) == Some(&1));
        self.children = single;
        for NamedChild { name, record } in repeated {
            if let Some(group) = self.groups.iter_mut().find(|group| group.name == name) {
                group.add(&record);
            } else {
                let mut group = CommandGroup::new(name);
                group.add(&record);
                self.groups.push(group);
            }
        }
    }

    fn write_table(&self, text: &mut String) {
        if !self.settings.is_empty() {
            let _ = write!(text, "Settings: `{}`\n\n", self.settings.join("`, `"));
        }
        text.push_str(TABLE_HEAD);
        for NamedChild { name, record } in &self.children {
            let floor = record.helper_peak_bytes;
            write_usage(
                text,
                name,
                &record.status,
                record.elapsed(),
                &record.usage,
                floor,
            );
        }
        write_usage(text, "sum", "", self.elapsed, &self.sum, "");
        let _ = write!(
            text,
            "\nThe state uses {} bytes on the disk.\n",
            self.allocated_bytes
        );
        self.write_groups(text);
        if !self.storage.is_empty() {
            let _ = write!(text, "\n{STORAGE_TABLE_HEAD}");
        }
        for StorageArea { name, disk_use } in &self.storage {
            let _ = writeln!(
                text,
                "| {name} | {} | {} | {} | {} |",
                disk_use.files,
                disk_use.length_bytes,
                disk_use.largest_file_bytes,
                disk_use.allocated_bytes
            );
        }
        if !self.facts.is_empty() {
            let _ = write!(text, "\n{FACT_TABLE_HEAD}");
        }
        for Fact { name, value } in &self.facts {
            let _ = writeln!(text, "| {name} | {value} |");
        }
        for route in &self.routes {
            let _ = write!(text, "\n{route}\n");
        }
        if !self.memory.is_empty() {
            let _ = write!(text, "\n{MEMORY_TABLE_HEAD}");
        }
        for point in &self.memory {
            let _ = writeln!(
                text,
                "| {} | {} | {} | {} |",
                point.moment, point.resident_bytes, point.added_bytes, point.swapped_bytes
            );
        }
        for missing in &self.missing {
            let _ = write!(
                text,
                "\n{}: incomplete: {}.\n",
                missing.name, missing.reason
            );
        }
    }

    fn write_groups(&self, text: &mut String) {
        if !self.groups.is_empty() {
            let _ = write!(text, "\n{GROUP_TABLE_HEAD}");
        }
        for group in &self.groups {
            let _ = writeln!(
                text,
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                group.name,
                group.commands,
                microseconds::of(group.longest),
                microseconds::of(group.largest_cpu),
                group.largest.read,
                group.largest.written,
                group.sum.peak_resident_bytes,
                microseconds::of(group.sum.cpu()),
                group.sum.bytes.read,
                group.sum.bytes.written
            );
        }
    }
}

/// The result of all runs of one scenario.
#[derive(Debug, Serialize)]
pub(super) struct Report {
    scenario:            &'static str,
    /// The version and the build of the program.
    program:             String,
    /// The name and the release of the system, and its processor type.
    system:              String,
    pub(super) runs:     Vec<Run>,
    /// The cases of the scenario `limits`.
    pub(super) cases:    Vec<Case>,
    /// Why a run stopped before its end, or why a group of cases has no usage. Such a run is not
    /// in `runs`, and the run with such a group has the commands of the other groups only.
    pub(super) failures: Vec<String>,
}

impl Report {
    pub(super) fn new(scenario: &'static str) -> Self {
        let build = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let system = rustix::system::uname();
        Self {
            scenario,
            program: format!("{PROGRAM} {} ({build})", env!("CARGO_PKG_VERSION")),
            system: [system.sysname(), system.release(), system.machine()]
                .map(|part| part.to_string_lossy())
                .join(" "),
            runs: Vec::new(),
            cases: Vec::new(),
            failures: Vec::new(),
        }
    }

    /// Gives the first failure of a run or of a case as an error.
    pub(super) fn result(&self) -> Result<(), StepError> {
        if let Some(failure) = self.failures.first() {
            return Err(StepError::Failed(failure.clone()));
        }
        self.cases.iter().try_for_each(|case| match &case.end {
            CaseEnd::Passed => Ok(()),
            CaseEnd::Failed { cause } => Err(StepError::Failed(format!("{}: {cause}", case.name))),
        })
    }

    /// Writes both files into the folder `out`. A file or a link that exists there is an error and
    /// stays as it is.
    pub(super) fn write(&self, out: &Path) -> Result<(), StepError> {
        let mut json = serde_json::to_string_pretty(self)?;
        json.push('\n');
        write_new(&out.join(REPORT_JSON), &json)?;
        write_new(&out.join(REPORT_TABLE), &self.table())?;
        Ok(())
    }

    /// The report for a person.
    fn table(&self) -> String {
        let mut text = format!(
            "# {}\n\n{} on {}\n\n{REPORT_NOTES}",
            self.scenario, self.program, self.system
        );
        for (number, run) in self.runs.iter().enumerate() {
            let _ = write!(text, "\n## Run {}\n\n", number + 1);
            run.write_table(&mut text);
        }
        if !self.cases.is_empty() {
            text.push_str("\n## Cases\n\n| Case | Result |\n| --- | --- |\n");
            for case in &self.cases {
                let _ = match &case.end {
                    CaseEnd::Passed => writeln!(text, "| {} | passed |", case.name),
                    CaseEnd::Failed { cause } => {
                        writeln!(text, "| {} | failed: {} |", case.name, cell(cause))
                    },
                };
            }
        }
        for failure in &self.failures {
            let _ = write!(text, "\nFailed: {}\n", cell(failure));
        }
        text
    }
}

/// Writes `text` into a new file. The error names the path.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    File::create_new(path)
        .and_then(|mut file| file.write_all(text.as_bytes()))
        .map_err(|error| io::Error::new(error.kind(), format!("`{}`: {error}", path.display())))
}

/// The text in one cell of a table.
fn cell(text: &str) -> String { text.replace(char::is_control, " ").replace('|', "\\|") }

/// Writes one row of the table of `TABLE_HEAD`.
fn write_usage(
    text: &mut String,
    name: &str,
    status: &str,
    elapsed: Duration,
    usage: &ResourceUsage,
    floor: impl Display,
) {
    let _ = writeln!(
        text,
        "| {name} | {status} | {} | {} | {} | {} | {floor} | {} | {} | {} | {} |",
        microseconds::of(elapsed),
        microseconds::of(usage.user_cpu),
        microseconds::of(usage.system_cpu),
        usage.peak_resident_bytes,
        usage.bytes.read,
        usage.bytes.written,
        usage.own_counts.read,
        usage.own_counts.started_processes,
    );
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::io::ErrorKind;
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::REPORT_JSON;
    use super::REPORT_TABLE;
    use super::Report;
    use super::StepError;

    const TEXT: &str = "text";

    #[test]
    fn the_report_replaces_no_file_and_follows_no_link() -> io::Result<()> {
        let out = TempDir::new()?;
        let json = out.path().join(REPORT_JSON);
        let table = out.path().join(REPORT_TABLE);
        let target = out.path().join("target");
        let report = Report::new("startup");
        let assert_refused = || {
            let result = report.write(out.path());
            assert!(
                matches!(&result, Err(StepError::Io(error)) if error.kind() == ErrorKind::AlreadyExists),
                "{result:?}"
            );
        };

        fs::write(&json, TEXT)?;
        assert_refused();
        assert_eq!(fs::read_to_string(&json)?, TEXT);

        fs::remove_file(&json)?;
        fs::write(&target, TEXT)?;
        symlink(&target, &table)?;
        assert_refused();
        assert_eq!(fs::read_to_string(&target)?, TEXT);
        Ok(())
    }
}
