//! The settings of the crate.

mod conf_file;
mod constants;
mod rule;
mod server_memory;
mod setting_reader;
mod waits;

use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use constants::ALL_SERVERS_MEMORY_MIB;
use constants::ATTEMPT_READ_BYTES;
use constants::BATCH_BYTES;
use constants::BATCH_MESSAGES;
use constants::BODY_BYTES;
use constants::CLAUDE_ROUTE;
use constants::CLOCK_SKEW_SECONDS;
use constants::CODEX_DAEMON_FILE;
use constants::CODEX_QUEUE_TIMEOUT;
use constants::CODEX_REQUEST_TIMEOUT;
use constants::CODEX_ROUTE;
use constants::DELIVERY_TIMEOUT;
use constants::LOG_FILE_BYTES;
use constants::LOG_FILES;
use constants::LOG_KEEP_DAYS;
use constants::MACHINES_FILE;
use constants::MAILBOX_ROUTINE_BYTES;
use constants::MAILBOX_ROUTINE_MESSAGES;
use constants::MAILBOX_URGENT_BYTES;
use constants::MAILBOX_URGENT_MESSAGES;
use constants::OWNER_ALERT_DUTY;
use constants::PEER_CONNECT_TIMEOUT;
use constants::PRODUCER_QUIET;
use constants::RECEIPT_CHECK_AGES;
use constants::RECEIPT_CHECK_BYTES;
use constants::RECEIPT_KEEP_HOURS;
use constants::RECEIPT_PAGE_BYTES;
use constants::RECEIPT_PAGE_ENTRIES;
use constants::RECEIPT_PAGES;
use constants::RECEIVER_RATE_COUNT;
use constants::REMOTE_TRANSPORT_TIMEOUT;
use constants::REPAIR_INTERVAL_SECONDS;
use constants::REPEAT_COUNT;
use constants::REPEAT_FILE;
use constants::REPEAT_KEYS;
use constants::REPEAT_WINDOW_SECONDS;
use constants::RETRY_DELAYS;
use constants::ROUTINE_SLOTS;
use constants::SEARCH_INTERVAL;
pub(crate) use constants::SEND_FILE;
use constants::SERVER_MEMORY_MIB;
use constants::SERVER_MINUTES;
use constants::SERVER_PAUSE_HOURS;
#[cfg(target_os = "linux")]
pub(crate) use constants::SERVER_TASKS;
use constants::SESSION_QUIET;
pub(crate) use constants::SMALLEST_RECEIPT_CHECK;
use constants::TEMPORARY_EXPIRE_MINUTES;
use constants::URGENT_SLOTS;
pub(crate) use constants::WAIT_KEY_PREFIX;
pub(crate) use constants::WAITS_FILE;
use constants::WAKE_CLEANUP_ENTRIES;
use constants::WAKE_CPU_SECONDS;
use constants::WAKE_RETRY_DELAYS;
use constants::ZONE_FILE;
use rule::RelatedRule;
use rule::Rule;
use rule::SettingError;
pub(crate) use server_memory::ServerMemory;
use setting_reader::LoadState;
pub(crate) use setting_reader::SettingFault;
use setting_reader::SettingReader;
pub(crate) use waits::WaitFault;
use waits::WaitSettings;

use crate::budget::RemainingBudget;
use crate::constants::zone_folders;
use crate::identity::MachineName;
use crate::mailbox::MAILBOX_MESSAGES;
use crate::transport::RouteState;
use crate::zone::Zone;

/// Every setting that a command reads. `Settings::load` never fails.
#[derive(Debug)]
pub(crate) struct Settings {
    pub(crate) alert_duty:       String,
    pub(crate) batch:            Capacity,
    pub(crate) body_bytes:       u64,
    /// The bytes of the settings files and the zone file.
    pub(crate) bytes_read:       u64,
    pub(crate) clock_skew:       Duration,
    pub(crate) codex_daemon:     CodexDaemonSettings,
    pub(crate) codex_servers:    CodexServerSettings,
    pub(crate) delivery:         DeliverySettings,
    pub(crate) log:              LogSettings,
    pub(crate) machines:         MachineSettings,
    pub(crate) mailbox:          MailboxSettings,
    pub(crate) quiet:            QuietSettings,
    pub(crate) receipts:         ReceiptSettings,
    pub(crate) recipient_search: RecipientSearchSettings,
    pub(crate) repair_interval:  Duration,
    pub(crate) repeats:          RepeatSettings,
    pub(crate) routes:           RouteSettings,
    pub(crate) slots:            SlotSettings,
    pub(crate) temporary_expiry: Duration,
    pub(crate) waits:            WaitSettings,
    pub(crate) wake:             WakeSettings,
    /// The time zone of the user.
    pub(crate) zone:             Zone,
    faults:                      Vec<SettingFault>,
}

/// The largest number of messages and of bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Capacity {
    pub(crate) messages: u64,
    pub(crate) bytes:    u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CodexServerSettings {
    pub(crate) memory:   ServerMemory,
    pub(crate) lifetime: Duration,
    pub(crate) pause:    Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CodexDaemonSettings {
    pub(crate) queue_timeout:   Duration,
    pub(crate) request_timeout: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DeliverySettings {
    /// The bytes that one attempt can read.
    pub(crate) read_bytes:     u64,
    pub(crate) remote_timeout: Duration,
    /// The wait before each retry. The count is the retry limit.
    pub(crate) retry_delays:   Vec<Duration>,
    pub(crate) timeout:        Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RecipientSearchSettings {
    pub(crate) interval: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LogSettings {
    pub(crate) file_bytes: u64,
    pub(crate) files:      u64,
    pub(crate) keep:       Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MachineSettings {
    pub(crate) connect_timeout: Duration,
    known:                      Vec<Machine>,
    /// The alias of this machine.
    pub(crate) this:            Option<MachineName>,
    /// The alias of the machine that holds each timer.
    pub(crate) timer:           String,
}

/// The machine whose service manager has the timers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TimerPlace {
    ThisMachine,
    OtherMachine,
}

/// One machine that a request can go to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Machine {
    name:     MachineName,
    platform: Platform,
    hosts:    Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Platform {
    Linux,
    Darwin,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MailboxSettings {
    pub(crate) routine: Capacity,
    /// The part that only urgent mail can use.
    pub(crate) urgent:  Capacity,
}

/// The minutes that routine mail waits after the last prompt.
#[derive(Debug, PartialEq)]
pub(crate) struct QuietSettings {
    pub(crate) producer_minutes: f64,
    pub(crate) session_minutes:  f64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReceiptSettings {
    /// Each check age measures the time from submission to the check.
    pub(crate) check_ages:   Vec<Duration>,
    pub(crate) check_bytes:  u64,
    pub(crate) keep:         Duration,
    pub(crate) page_bytes:   u64,
    pub(crate) page_entries: u64,
    pub(crate) pages:        u64,
}

/// The limits of the rule that holds repeated messages.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RepeatSettings {
    pub(crate) count:  u64,
    pub(crate) keys:   u64,
    receiver_rate:     u64,
    pub(crate) window: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RouteSettings {
    pub(crate) claude: RouteState,
    pub(crate) codex:  RouteState,
}

/// The number of deliveries that can run at the same time.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SlotSettings {
    pub(crate) routine: u64,
    pub(crate) urgent:  u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WakeSettings {
    pub(crate) cleanup_entries: u64,
    pub(crate) cpu_time:        Duration,
    /// The wait before each restart of a wake that failed.
    pub(crate) retry_delays:    Vec<Duration>,
}

impl MachineSettings {
    /// The alias of the machine with this alias or host name.
    pub(crate) fn named(&self, name: &MachineName) -> Option<&MachineName> {
        let host = setting_reader::host_key(&name.to_string());
        self.known
            .iter()
            .find(|machine| machine.name == *name || machine.hosts.contains(&host))
            .map(|machine| &machine.name)
    }

    pub(crate) fn timer_place(&self) -> TimerPlace {
        match &self.this {
            Some(this) if this.to_string() == self.timer => TimerPlace::ThisMachine,
            _ => TimerPlace::OtherMachine,
        }
    }
}

impl Settings {
    /// Reads the settings files in `directory`. The two wait times have no default and keep their
    /// own faults. Other invalid settings take their defaults and add faults.
    pub(crate) fn load(directory: &Path) -> Self {
        let system = rustix::system::uname();
        Self::load_on(
            directory,
            &setting_reader::host_key(&system.nodename().to_string_lossy()),
            &zone_folders(),
        )
    }

    /// The limits of a new attempt that ends after `time`.
    pub(crate) fn new_attempt(&self, time: Duration) -> RemainingBudget {
        RemainingBudget::new(self.delivery.read_bytes, time)
    }

    pub(crate) fn faults(&self) -> &[SettingFault] { &self.faults }

    fn load_on(directory: &Path, host: &str, zone_folders: &[PathBuf]) -> Self {
        let mut load = LoadState::new();
        let codex_daemon = CodexDaemonSettings::from(&mut SettingReader::open(
            directory,
            CODEX_DAEMON_FILE,
            host,
            &mut load,
        ));
        let repeats = RepeatSettings::from(&mut SettingReader::open(
            directory,
            REPEAT_FILE,
            host,
            &mut load,
        ));
        let (connect_timeout, aliases, known) = {
            let mut reader = SettingReader::open(directory, MACHINES_FILE, host, &mut load);
            let connect_timeout = reader.read(&PEER_CONNECT_TIMEOUT);
            let aliases = reader.aliases();
            let known = reader.machines(&aliases);
            (connect_timeout, aliases, known)
        };
        let zone = SettingReader::open(directory, ZONE_FILE, host, &mut load).zone(zone_folders);
        let mut reader = SettingReader::open(directory, SEND_FILE, host, &mut load);
        let machines = MachineSettings {
            connect_timeout,
            this: known
                .iter()
                .find(|machine| machine.hosts.iter().any(|key| key == host))
                .map(|machine| machine.name.clone()),
            timer: reader.timer_machine(&aliases),
            known,
        };
        // Read these keys before the other settings to keep the order of faults.
        let memory = ServerMemory::new(
            reader.read(&SERVER_MEMORY_MIB),
            reader.read(&ALL_SERVERS_MEMORY_MIB),
        );
        let mut settings = Self {
            alert_duty: reader.read(&OWNER_ALERT_DUTY),
            batch: Capacity {
                messages: reader.read(&BATCH_MESSAGES),
                bytes:    reader.read(&BATCH_BYTES),
            },
            body_bytes: reader.read(&BODY_BYTES),
            bytes_read: 0,
            clock_skew: Duration::from_secs(reader.read(&CLOCK_SKEW_SECONDS)),
            codex_daemon,
            codex_servers: CodexServerSettings {
                memory,
                lifetime: minutes(reader.read(&SERVER_MINUTES)),
                pause: hours(reader.read(&SERVER_PAUSE_HOURS)),
            },
            delivery: DeliverySettings::from(&mut reader),
            log: LogSettings {
                file_bytes: reader.read(&LOG_FILE_BYTES),
                files:      reader.read(&LOG_FILES),
                keep:       hours(reader.read(&LOG_KEEP_DAYS).saturating_mul(24)),
            },
            machines,
            mailbox: MailboxSettings::from(&mut reader),
            quiet: QuietSettings {
                producer_minutes: reader.read(&PRODUCER_QUIET),
                session_minutes:  reader.read(&SESSION_QUIET),
            },
            receipts: ReceiptSettings::from(&mut reader),
            recipient_search: RecipientSearchSettings::from(&mut reader),
            repair_interval: Duration::from_secs(reader.read(&REPAIR_INTERVAL_SECONDS)),
            repeats,
            routes: RouteSettings {
                claude: reader.read(&CLAUDE_ROUTE),
                codex:  reader.read(&CODEX_ROUTE),
            },
            slots: SlotSettings {
                routine: reader.read(&ROUTINE_SLOTS),
                urgent:  reader.read(&URGENT_SLOTS),
            },
            temporary_expiry: minutes(reader.read(&TEMPORARY_EXPIRE_MINUTES)),
            wake: WakeSettings {
                cleanup_entries: reader.read(&WAKE_CLEANUP_ENTRIES),
                cpu_time:        Duration::from_secs(reader.read(&WAKE_CPU_SECONDS)),
                retry_delays:    reader.read(&WAKE_RETRY_DELAYS),
            },
            waits: WaitSettings::load(directory, host, &mut load.budget),
            zone,
            faults: Vec::new(),
        };
        // A reset can break a second rule. The defaults meet each rule, so the loop ends.
        while let Some(related_rule) = settings.broken_rule() {
            let key = settings.reset(related_rule);
            load.faults.push(SettingFault::Setting {
                file:   SEND_FILE,
                key:    key.to_owned(),
                reason: SettingError::Related(related_rule),
            });
        }
        Self {
            bytes_read: load.budget.reads.used(),
            faults: load.faults,
            ..settings
        }
    }

    fn broken_rule(&self) -> Option<RelatedRule> {
        if let Err(rule) = self.codex_servers.memory.check_fit() {
            return Some(rule);
        }
        let retry_end = self
            .delivery
            .retry_delays
            .iter()
            .chain(self.receipts.check_ages.last())
            .fold(Duration::ZERO, |sum, delay| sum.saturating_add(*delay));
        if self.receipts.check_bytes > self.delivery.read_bytes {
            Some(RelatedRule::ReceiptCheckFitsAttempt)
        } else if self.batch.bytes > self.mailbox.routine.bytes {
            Some(RelatedRule::BatchFitsMailbox)
        } else if self.body_bytes > self.batch.bytes {
            Some(RelatedRule::BodyFitsBatch)
        } else if self.mailbox.routine.messages + self.mailbox.urgent.messages
            > MAILBOX_MESSAGES as u64
        {
            Some(RelatedRule::MessagesFitMailbox)
        } else if self.receipts.keep < retry_end {
            Some(RelatedRule::ReceiptsOutlastRetries)
        } else {
            None
        }
    }

    /// Puts each setting of the rule on its default. Gives the first key of the rule.
    fn reset(&mut self, related_rule: RelatedRule) -> &'static str {
        match related_rule {
            RelatedRule::ServerFitsSlice => {
                self.codex_servers.memory = ServerMemory::default();
                ALL_SERVERS_MEMORY_MIB.key
            },
            RelatedRule::ReceiptCheckFitsAttempt => {
                self.receipts.check_bytes = RECEIPT_CHECK_BYTES.default;
                self.delivery.read_bytes = ATTEMPT_READ_BYTES.default;
                RECEIPT_CHECK_BYTES.key
            },
            RelatedRule::BatchFitsMailbox => {
                self.batch.bytes = BATCH_BYTES.default;
                self.mailbox.routine.bytes = MAILBOX_ROUTINE_BYTES.default;
                BATCH_BYTES.key
            },
            RelatedRule::BodyFitsBatch => {
                self.body_bytes = BODY_BYTES.default;
                self.batch.bytes = BATCH_BYTES.default;
                BODY_BYTES.key
            },
            RelatedRule::MessagesFitMailbox => {
                self.mailbox.routine.messages = MAILBOX_ROUTINE_MESSAGES.default;
                self.mailbox.urgent.messages = MAILBOX_URGENT_MESSAGES.default;
                MAILBOX_ROUTINE_MESSAGES.key
            },
            RelatedRule::ReceiptsOutlastRetries => {
                self.receipts.keep = hours(RECEIPT_KEEP_HOURS.default);
                self.receipts.check_ages = RECEIPT_CHECK_AGES.default();
                self.delivery.retry_delays = RETRY_DELAYS.default();
                RECEIPT_KEEP_HOURS.key
            },
        }
    }
}

impl From<&mut SettingReader<'_>> for CodexDaemonSettings {
    fn from(reader: &mut SettingReader<'_>) -> Self {
        Self {
            queue_timeout:   reader.read(&CODEX_QUEUE_TIMEOUT),
            request_timeout: reader.read(&CODEX_REQUEST_TIMEOUT),
        }
    }
}

impl From<&mut SettingReader<'_>> for RecipientSearchSettings {
    fn from(reader: &mut SettingReader<'_>) -> Self {
        Self {
            interval: Duration::from_millis(reader.read(&SEARCH_INTERVAL)),
        }
    }
}

impl From<&mut SettingReader<'_>> for DeliverySettings {
    fn from(reader: &mut SettingReader<'_>) -> Self {
        Self {
            read_bytes:     reader.read(&ATTEMPT_READ_BYTES),
            remote_timeout: reader.read(&REMOTE_TRANSPORT_TIMEOUT),
            retry_delays:   reader.read(&RETRY_DELAYS),
            timeout:        reader.read(&DELIVERY_TIMEOUT),
        }
    }
}

impl From<&mut SettingReader<'_>> for MailboxSettings {
    fn from(reader: &mut SettingReader<'_>) -> Self {
        Self {
            routine: Capacity {
                messages: reader.read(&MAILBOX_ROUTINE_MESSAGES),
                bytes:    reader.read(&MAILBOX_ROUTINE_BYTES),
            },
            urgent:  Capacity {
                messages: reader.read(&MAILBOX_URGENT_MESSAGES),
                bytes:    reader.read(&MAILBOX_URGENT_BYTES),
            },
        }
    }
}

impl From<&mut SettingReader<'_>> for ReceiptSettings {
    fn from(reader: &mut SettingReader<'_>) -> Self {
        Self {
            check_ages:   reader.read(&RECEIPT_CHECK_AGES),
            check_bytes:  reader.read(&RECEIPT_CHECK_BYTES),
            keep:         hours(reader.read(&RECEIPT_KEEP_HOURS)),
            page_bytes:   reader.read(&RECEIPT_PAGE_BYTES),
            page_entries: reader.read(&RECEIPT_PAGE_ENTRIES),
            pages:        reader.read(&RECEIPT_PAGES),
        }
    }
}

impl From<&mut SettingReader<'_>> for RepeatSettings {
    fn from(reader: &mut SettingReader<'_>) -> Self {
        Self {
            count:         reader.read(&REPEAT_COUNT),
            keys:          reader.read(&REPEAT_KEYS),
            receiver_rate: reader.read(&RECEIVER_RATE_COUNT),
            window:        Duration::from_secs(reader.read(&REPEAT_WINDOW_SECONDS)),
        }
    }
}

const fn hours(count: u64) -> Duration { minutes(count.saturating_mul(60)) }

const fn minutes(count: u64) -> Duration { Duration::from_secs(count.saturating_mul(60)) }

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::sync::LazyLock;
    use std::time::Duration;

    use jiff::Timestamp;
    use tempfile::TempDir;

    use super::ALL_SERVERS_MEMORY_MIB;
    use super::BATCH_BYTES;
    use super::BATCH_MESSAGES;
    use super::CODEX_DAEMON_FILE;
    use super::MACHINES_FILE;
    use super::MAILBOX_ROUTINE_MESSAGES;
    use super::MAILBOX_URGENT_MESSAGES;
    use super::Machine;
    use super::Platform;
    use super::RECEIPT_PAGE_ENTRIES;
    use super::REPEAT_FILE;
    use super::REPEAT_KEYS;
    use super::Rule;
    use super::SEARCH_INTERVAL;
    use super::SEND_FILE;
    use super::SERVER_MEMORY_MIB;
    use super::SERVER_MINUTES;
    use super::SERVER_PAUSE_HOURS;
    use super::Settings;
    use super::ZONE_FILE;
    use super::constants::LARGEST_BATCH_MESSAGES;
    use crate::identity::MachineName;
    use crate::mailbox::MAILBOX_MESSAGES;
    use crate::mailbox::RECEIPT_PAGE_ENTRIES as LARGEST_RECEIPT_PAGE_ENTRIES;
    use crate::mailbox::REPEAT_TEXTS;
    use crate::transport::RouteState;
    use crate::transport::claude;
    use crate::zone::Zone;
    use crate::zone::tests;

    /// Each setting of `send.conf` with its default.
    static SEND: LazyLock<String> = LazyLock::new(|| {
        format!(
            "\
producer_batch_minutes=15
session_batch_minutes=15
delivery_timeout=40
remote_transport_seconds=30
courier.route.claude=off
courier.route.codex=off
{}={}
{}={}
{}={}
{}={}
{}={}
courier.attempt.read_bytes=2097152
courier.receipt.check_age_seconds=0 30 90 300 900
courier.receipt.check_bytes=1048576
courier.receipt.keep_hours=24
courier.receipt.pages=128
courier.receipt.page_entries=64
courier.receipt.page_bytes=32768
courier.retry.delays_seconds=30 60 120
courier.message.body_bytes=16384
courier.batch.messages=32
courier.batch.bytes=32768
courier.mailbox.routine_messages=256
courier.mailbox.routine_bytes=2097152
courier.mailbox.urgent_messages=8
courier.mailbox.urgent_bytes=262144
courier.temporary.expire_minutes=15
courier.log.files=4
courier.log.file_bytes=1048576
courier.log.keep_days=7
courier.slots.routine=2
courier.slots.urgent=1
courier.wake.cleanup_entries=64
courier.wake.cpu_seconds=1
courier.wake.retry_delays_seconds=30 60 120
courier.repair.interval_seconds=300
courier.clock.skew_seconds=5
courier.timer.machine=natedev
courier.alert.duty=message-owner-notices
",
            ALL_SERVERS_MEMORY_MIB.key,
            ALL_SERVERS_MEMORY_MIB.default,
            SERVER_MEMORY_MIB.key,
            SERVER_MEMORY_MIB.default,
            SERVER_MINUTES.key,
            SERVER_MINUTES.default,
            SERVER_PAUSE_HOURS.key,
            SERVER_PAUSE_HOURS.default,
            SEARCH_INTERVAL.key,
            SEARCH_INTERVAL.default,
        )
    });
    const WAITS: &str = "size.short.seconds=30\nsize.fast.seconds=8\n";
    const MACHINES: &str = "\
aliases=natedev laptop
natedev.platform=linux
natedev.hosts=natedev
laptop.platform=darwin
laptop.hosts=Laptop-1.local laptop-2
peer.connect_seconds=5
";
    const CODEX_DAEMON: &str = "queue_timeout_seconds=30\ntimeout_seconds=5.0\n";
    const REPEATS: &str = "\
window_seconds=1800
repeat_count=3
receiver_rate_count=100
max_keys=256
";

    const UTC_MINUTE: &str = "1970-01-01 00:00 UTC";

    /// Loads the six files with `changes` in front of `SEND`, where the first line wins.
    fn load(changes: &str) -> Settings { load_with_zone(changes, "zone=Fixed") }

    fn load_with_zone(changes: &str, zone: &str) -> Settings {
        load_from(&folder_with(changes, zone, Some(MACHINES)))
    }

    /// A folder with the settings files. `machines.conf` is absent where `machines` has no text.
    fn folder_with(changes: &str, zone: &str, machines: Option<&str>) -> TempDir {
        let folder = TempDir::new().unwrap();
        for (file, text) in [
            (SEND_FILE, format!("{changes}\n{}", SEND.as_str()).as_str()),
            ("waits.conf", WAITS),
            (CODEX_DAEMON_FILE, CODEX_DAEMON),
            (REPEAT_FILE, REPEATS),
            (ZONE_FILE, zone),
            ("broken", "not a zone"),
        ]
        .into_iter()
        .chain(machines.map(|text| (MACHINES_FILE, text)))
        {
            fs::write(folder.path().join(file), text).unwrap();
        }
        fs::write(folder.path().join("Fixed"), tests::fixed_zone_file()).unwrap();
        folder
    }

    fn load_from(folder: &TempDir) -> Settings {
        Settings::load_on(folder.path(), "builder", &[folder.path().to_owned()])
    }

    /// The start of the year 1970 in the zone of the user.
    fn first_minute(settings: &Settings) -> String { settings.zone.minute(Timestamp::UNIX_EPOCH) }

    fn fault_lines(settings: &Settings) -> Vec<String> {
        settings.faults().iter().map(ToString::to_string).collect()
    }

    /// The settings without the faults, the known machines, the zone and the size of a
    /// fixture.
    fn values(mut settings: Settings) -> String {
        settings.faults.clear();
        settings.machines.known.clear();
        settings.zone = Zone::UTC;
        settings.bytes_read = 0;
        format!("{settings:#?}")
    }

    #[test]
    fn an_empty_folder_gives_each_default_and_one_fault_for_each_file() {
        let folder = TempDir::new().unwrap();
        let mut empty = Settings::load(folder.path());
        let files: Vec<_> = fault_lines(&empty)
            .iter()
            .map(|line| line.split(':').next().unwrap().to_owned())
            .collect();
        assert_eq!(
            files,
            [
                "codex_daemon.conf",
                "send_repeat_guard.conf",
                "machines.conf",
                "user_zone.conf",
                "send.conf",
            ]
        );
        assert_eq!(empty.machines.known, [] as [Machine; 0]);
        assert_eq!(first_minute(&empty), UTC_MINUTE);
        assert_eq!(empty.bytes_read, 0);

        let full = load("");
        assert_eq!(fault_lines(&full), [""; 0]);
        let texts = [
            "\n",
            SEND.as_str(),
            MACHINES,
            CODEX_DAEMON,
            WAITS,
            REPEATS,
            "zone=Fixed",
        ];
        let bytes = texts.into_iter().map(str::len).sum::<usize>() + tests::fixed_zone_file().len();
        assert_eq!(full.bytes_read, bytes as u64);
        assert_eq!(empty.waits.faults().count(), 2);
        assert_eq!(full.waits.faults().count(), 0);
        empty.waits = load("").waits;
        assert_eq!(values(empty), values(full));
    }

    #[test]
    fn a_machine_has_a_platform_and_host_keys() {
        assert_eq!(
            load("").machines.known,
            [
                Machine {
                    name:     MachineName::try_from("natedev").unwrap(),
                    platform: Platform::Linux,
                    hosts:    vec!["natedev".to_owned()],
                },
                Machine {
                    name:     MachineName::try_from("laptop").unwrap(),
                    platform: Platform::Darwin,
                    hosts:    vec!["laptop-1".to_owned(), "laptop-2".to_owned()],
                },
            ]
        );
    }

    #[test]
    fn each_wait_has_its_own_value_or_fault() {
        let folder = TempDir::new().unwrap();
        let read = |text: &str| {
            fs::write(folder.path().join("waits.conf"), text).unwrap();
            load_from(&folder).waits
        };
        for (short, expected) in [("1", 1000), ("1.5", 1500), ("120", 120_000)] {
            let waits = read(&format!(
                "size.short.seconds=0\nsize.short.seconds.builder={short}\nsize.short.seconds.builder=0\nsize.fast.seconds=0.1"
            ));
            assert_eq!(waits.short.unwrap(), Duration::from_millis(expected));
            assert_eq!(waits.fast.unwrap(), Duration::from_millis(100));
        }
        for (line, reason) in [
            (
                "size.short.seconds=0.9",
                "the value is not in the range 1..120",
            ),
            (
                "size.short.seconds=121",
                "the value is not in the range 1..120",
            ),
            (
                "size.short.seconds.builder=121",
                "the value is not in the range 1..120",
            ),
            ("size.short.seconds=nan", "the value is not a number"),
        ] {
            let waits = read(&format!(
                "# waits\r\nsize.fast.seconds=8.5\r\n{line}\r\nsize.short.seconds=30"
            ));
            let key = line.split_once('=').unwrap().0;
            assert_eq!(
                waits.short.unwrap_err().to_string(),
                format!("waits.conf line 3: {key}: {reason}")
            );
            assert_eq!(waits.fast.unwrap(), Duration::from_millis(8500));
        }
        for (line, expected) in [
            ("", "waits.conf: size.fast.seconds: the setting is missing"),
            (
                "size.fast.seconds=0",
                "waits.conf line 2: size.fast.seconds: the value is not in the range 0.1..",
            ),
            (
                "size.fast.seconds=0.09",
                "waits.conf line 2: size.fast.seconds: the value is not in the range 0.1..",
            ),
            (
                "size.fast.seconds=1e300",
                "waits.conf line 2: size.fast.seconds: the value is not in the range 0.1..",
            ),
        ] {
            let waits = read(&format!("size.short.seconds=30\n{line}"));
            assert_eq!(waits.short.unwrap(), Duration::from_secs(30));
            assert_eq!(waits.fast.unwrap_err().to_string(), expected);
        }
        fs::write(folder.path().join("waits.conf"), [0xff]).unwrap();
        let waits = load_from(&folder).waits;
        for time in [waits.short, waits.fast] {
            assert_eq!(
                time.unwrap_err().to_string(),
                "waits.conf: the file is not UTF-8 text"
            );
        }
    }

    #[test]
    fn valid_values_replace_the_defaults() {
        let check_bytes = claude::smallest_check(BATCH_BYTES.default);
        let settings = load(&format!(
            "courier.route.claude=on\n\
             courier.retry.delays_seconds=60 5\ncourier.timer.machine=laptop\n\
             courier.receipt.check_bytes={check_bytes}\n\
             courier.attempt.read_bytes={check_bytes}",
        ));
        assert_eq!(fault_lines(&settings), [""; 0]);
        assert_eq!(settings.routes.claude, RouteState::On);
        assert_eq!(settings.routes.codex, RouteState::Off);
        assert_eq!(
            settings.delivery.retry_delays,
            [Duration::from_secs(60), Duration::from_secs(5)]
        );
        assert_eq!(settings.machines.timer, "laptop");
        // `RelatedRule::ReceiptCheckFitsAttempt` permits a check of the same size as the attempt.
        assert_eq!(settings.receipts.check_bytes, check_bytes);
        assert_eq!(settings.delivery.read_bytes, check_bytes);
    }

    #[test]
    fn an_old_line_of_a_removed_setting_changes_nothing() {
        let old = load(
            "courier.helper.target_bytes=20\ncourier.helper.maximum_bytes=10\n\
             courier.program=\ncourier.settings.version=2",
        );
        assert_eq!(fault_lines(&old), [""; 0]);
        assert_eq!(values(old), values(load("")));
    }

    #[test]
    fn a_value_that_cannot_be_used_takes_the_default() {
        let defaults = values(load(""));
        let check_minimum = claude::smallest_check(BATCH_BYTES.default);
        let small_check = format!("courier.receipt.check_bytes={}", check_minimum - 1);
        let check_reason = format!("not in the range {check_minimum}..");
        for (line, reason) in [
            ("delivery_timeout=0", "not in the range 0.001.."),
            ("delivery_timeout=1e300", "not in the range 0.001.."),
            (
                "courier.message.body_bytes=16385",
                "not in the range 1..16384",
            ),
            (
                "courier.attempt.read_bytes=2097153",
                "not in the range 1..2097152",
            ),
            ("producer_batch_minutes=1e300", "not in the range 0.001.."),
            ("session_batch_minutes=1e300", "not in the range 0.001.."),
            ("courier.slots.urgent=0", "not in the range 1..8"),
            ("courier.batch.bytes=-1", "not a whole number"),
            (small_check.as_str(), check_reason.as_str()),
            ("courier.receipt.check_age_seconds=0 30 30", "ascending"),
            ("courier.retry.delays_seconds=", "empty"),
            ("courier.alert.duty=", "empty"),
            ("courier.codex.server_minutes=0", "not in the range 1.."),
            ("courier.codex.server_memory_mib=0", "not in the range 1.."),
            (
                "courier.codex.all_servers_memory_mib=0",
                "not in the range 1..",
            ),
            (
                "courier.codex.server_pause_hours=169",
                "not in the range 1..168",
            ),
            ("courier.route.codex=yes", "not `off` or `on`"),
            ("courier.timer.machine=other", "no alias"),
            ("courier.timer.machine=a b", "not a machine name"),
        ] {
            let settings = load(line);
            let lines = fault_lines(&settings);
            assert_eq!(lines.len(), 1, "{line}: {lines:?}");
            let key = line.split('=').next().unwrap();
            assert!(
                lines[0].starts_with(&format!("send.conf: {key}: ")),
                "{lines:?}"
            );
            assert!(lines[0].contains(reason), "{lines:?}");
            assert_eq!(values(settings), defaults, "{line}");
        }
    }

    #[test]
    fn a_count_outside_its_range_takes_the_default() {
        let defaults = values(load(""));
        for (file, rule, last) in [
            (SEND_FILE, BATCH_MESSAGES, LARGEST_BATCH_MESSAGES),
            (
                SEND_FILE,
                RECEIPT_PAGE_ENTRIES,
                LARGEST_RECEIPT_PAGE_ENTRIES as u64,
            ),
            (SEND_FILE, MAILBOX_ROUTINE_MESSAGES, MAILBOX_MESSAGES as u64),
            (SEND_FILE, MAILBOX_URGENT_MESSAGES, MAILBOX_MESSAGES as u64),
            (REPEAT_FILE, REPEAT_KEYS, REPEAT_TEXTS as u64),
        ] {
            let key = rule.key;
            // A load is no proof here, because the largest count of one priority leaves no place
            // for the other one.
            assert_eq!(rule.parse(&last.to_string()).unwrap(), last, "{key}");

            for refused in [0, last + 1] {
                let folder = folder_with("", "zone=Fixed", Some(MACHINES));
                let path = folder.path().join(file);
                let text = fs::read_to_string(&path).unwrap();
                fs::write(&path, format!("{key}={refused}\n{text}")).unwrap();
                let settings = load_from(&folder);
                assert_eq!(
                    fault_lines(&settings),
                    [format!(
                        "{file}: {key}: the value is not in the range 1..{last}"
                    )]
                );
                assert_eq!(values(settings), defaults, "{key}={refused}");
            }
        }
    }

    #[test]
    fn the_message_counts_of_both_priorities_share_one_mailbox() {
        // No count has its default, so the reset of each key shows.
        let urgent = MAILBOX_URGENT_MESSAGES.default + 1;
        let routine = MAILBOX_MESSAGES as u64 - urgent;
        let load_counts = |routine: u64| {
            load(&format!(
                "courier.mailbox.routine_messages={routine}\n\
                 courier.mailbox.urgent_messages={urgent}"
            ))
        };

        let full = load_counts(routine);
        assert_eq!(fault_lines(&full), [""; 0]);
        assert_eq!(full.mailbox.routine.messages, routine);
        assert_eq!(full.mailbox.urgent.messages, urgent);

        let above = load_counts(routine + 1);
        assert_eq!(
            fault_lines(&above),
            [format!(
                "send.conf: courier.mailbox.routine_messages: this rule is not met: the sum of \
                 courier.mailbox.routine_messages and courier.mailbox.urgent_messages is at most \
                 {MAILBOX_MESSAGES}"
            )]
        );
        assert_eq!(values(above), values(load("")));
    }

    #[test]
    fn a_fault_of_the_machines_adds_no_fault_for_the_timer_machine() {
        let timer = "courier.timer.machine=laptop";
        let without_platform = MACHINES.replace("laptop.platform=darwin\n", "");
        for (machines, fault) in [
            (None, "machines.conf: "),
            (
                Some(without_platform.as_str()),
                "machines.conf: laptop.platform: the setting is missing",
            ),
        ] {
            let settings = load_from(&folder_with(timer, "zone=Fixed", machines));
            let lines = fault_lines(&settings);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].starts_with(fault), "{lines:?}");
            assert_eq!(settings.machines.timer, "laptop");
        }
    }

    #[test]
    fn a_zone_that_cannot_be_used_gives_utc_and_one_fault() {
        assert_eq!(first_minute(&load("")), "1970-01-01 07:00 +07");
        for (line, reason) in [
            ("zone=", "`` is not the name of a time zone"),
            ("zone=../Fixed", "`../Fixed` is not the name of a time zone"),
            ("zone=Other", "no folder has the file of the zone `Other`"),
            (
                "zone=broken",
                "the file of the zone `broken` cannot be used: the file is not a zone file",
            ),
        ] {
            let settings = load_with_zone("", line);
            assert_eq!(
                fault_lines(&settings),
                [format!("user_zone.conf: zone: {reason}")]
            );
            assert_eq!(first_minute(&settings), UTC_MINUTE);
        }
    }

    #[test]
    fn the_missing_settings_of_a_file_are_one_fault() {
        let folder = TempDir::new().unwrap();
        for (file, text) in [
            (SEND_FILE, SEND.as_str()),
            (MACHINES_FILE, MACHINES),
            ("waits.conf", WAITS),
            (CODEX_DAEMON_FILE, CODEX_DAEMON),
            (REPEAT_FILE, "window_seconds=1800\nrepeat_count=2\n"),
            (ZONE_FILE, "other=1\n"),
        ] {
            fs::write(folder.path().join(file), text).unwrap();
        }
        let settings = Settings::load_on(folder.path(), "builder", &[]);
        assert_eq!(
            fault_lines(&settings),
            [
                "send_repeat_guard.conf: repeat_count: the value is not in the range 3..",
                "send_repeat_guard.conf: 2 settings are missing: max_keys, receiver_rate_count",
                "user_zone.conf: zone: the setting is missing",
            ]
        );
        assert_eq!(first_minute(&settings), UTC_MINUTE);
        assert_eq!(values(settings), values(load("")));
    }

    #[test]
    fn a_failed_related_check_resets_each_key_of_the_rule() {
        let defaults = values(load(""));
        for (lines, keys) in [
            (
                "courier.receipt.check_bytes=400000\ncourier.attempt.read_bytes=399999",
                &["courier.receipt.check_bytes"][..],
            ),
            (
                "courier.codex.server_memory_mib=200\ncourier.codex.all_servers_memory_mib=231",
                &["courier.codex.all_servers_memory_mib"],
            ),
            (
                "courier.batch.bytes=40000\ncourier.mailbox.routine_bytes=39999",
                &["courier.batch.bytes"],
            ),
            (
                "courier.message.body_bytes=16000\ncourier.batch.bytes=15000",
                &["courier.message.body_bytes"],
            ),
            (
                "courier.receipt.keep_hours=1\ncourier.retry.delays_seconds=3000 500\n\
                 courier.receipt.check_age_seconds=0 101",
                &["courier.receipt.keep_hours"],
            ),
            (
                "courier.codex.all_servers_memory_mib=1\n\
                 courier.message.body_bytes=16000\ncourier.batch.bytes=15000",
                &[
                    "courier.codex.all_servers_memory_mib",
                    "courier.message.body_bytes",
                ],
            ),
            // The reset of the batch size breaks the rule for the mailbox size.
            (
                "courier.batch.bytes=1000\ncourier.mailbox.routine_bytes=2000",
                &["courier.message.body_bytes", "courier.batch.bytes"],
            ),
        ] {
            let settings = load(lines);
            let faults = fault_lines(&settings);
            assert_eq!(faults.len(), keys.len(), "{faults:?}");
            for (fault, key) in faults.iter().zip(keys) {
                assert!(
                    fault.starts_with(&format!("send.conf: {key}: this rule")),
                    "{fault}"
                );
            }
            assert_eq!(values(settings), defaults, "{lines}");
        }
    }
}
