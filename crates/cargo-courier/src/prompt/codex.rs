//! The `prompt hold` and `prompt settle` commands.

use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Error;
use anyhow::Result;
use anyhow::ensure;

use super::constants::AT;
use super::constants::DIGEST;
use super::constants::HISTORY_TIMEOUT;
use super::constants::HOLD_OPTIONS;
use super::constants::HOLD_TAIL_BYTES;
use super::constants::LOOKUP_BYTES;
use super::constants::RECORD_TIMEOUT;
use super::constants::SETTLE_BYTES;
use super::constants::SETTLE_COMMAND;
use super::constants::SETTLE_OPTIONS;
use super::constants::THREAD;
use super::constants::TURN;
use super::record;
use crate::address::Address;
use crate::bounded::file_tail;
use crate::bounded::file_tail::RecordLimits;
use crate::bounded::file_tail::TailStop;
use crate::bounded::file_tail::Visit;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::cli::arguments::ReadArguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::CHECKSUM_PREFIX;
use crate::constants::HomeError;
use crate::identity;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::NativeId;
use crate::mailbox;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::TURN_BYTES;
use crate::mailbox::arming;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::StoredSchedule;
use crate::mailbox::schedule::TurnProof;
use crate::mailbox::schedule::WakeChange;
use crate::mailbox::settlement::Terms;
use crate::message::Hold;
use crate::message::Timestamp;
use crate::routing;
use crate::routing::CurrentAccount;
use crate::routing::Scope;
use crate::transport::codex;
use crate::transport::codex::Content;
use crate::transport::codex::Event;
use crate::transport::codex::HistoryRecord;
use crate::transport::codex::Item;
use crate::transport::codex::TurnTrigger;
use crate::wake::timer::Timers;

enum Action {
    Hold { at: Timestamp, digest: Checksum },
    Settle,
}

struct TurnPrompt {
    thread: String,
    turn:   String,
    action: Action,
}

/// The mailbox and recipient of a turn that still has a hold.
struct TurnSettlement<'a> {
    mailbox:  &'a Mailbox,
    snapshot: Schedule,
    quiet:    Duration,
    hold:     Hold,
    settings: &'a Settings,
}

/// A timer failure leaves the old wake in place. The command still succeeds.
#[derive(Debug)]
enum SettlementWake {
    Complete,
    TimerFailed(Error),
}

impl TurnPrompt {
    fn read_hold(arguments: &Arguments, settings: &Settings, now: Timestamp) -> Result<Self> {
        let read = arguments.read(&HOLD_OPTIONS)?;
        let at = record::prompt_time(read.required(AT)?, now, settings)?;
        let digits = read.required(DIGEST)?;
        let digest = Checksum::try_from(format!("{CHECKSUM_PREFIX}{digits}").as_str())
            .map_err(|error| anyhow::anyhow!("`{DIGEST}`: {error}"))?;
        Self::from_options(&read, Action::Hold { at, digest })
    }

    fn read_settle(arguments: &Arguments) -> Result<Self> {
        let read = arguments.read(&SETTLE_OPTIONS)?;
        Self::from_options(&read, Action::Settle)
    }

    fn from_options(read: &ReadArguments, action: Action) -> Result<Self> {
        read.no_words()?;
        let thread = read.required(THREAD)?;
        ensure!(
            identity::canonical_uuid(thread).is_some(),
            "`{THREAD}` needs a UUID"
        );
        let turn = read.required(TURN)?;
        ensure!(
            turn.len() <= TURN_BYTES,
            "`{TURN}` exceeds {TURN_BYTES} bytes"
        );
        Ok(Self {
            thread: thread.to_owned(),
            turn: turn.to_owned(),
            action,
        })
    }

    fn apply(&self, settings: &Settings) -> Result<()> {
        let root = mailbox::root()?;
        let mut budget = Budget::for_attempt(settings, settings.new_attempt(RECORD_TIMEOUT));
        let mut history = History::new(
            constants::staff_record(),
            budget.deadline.within(HISTORY_TIMEOUT),
        );
        let native = NativeId::Codex(self.thread.clone());
        let search = record::mailboxes(native, &mut budget);
        let mut errors = Vec::new();
        for id in search.ids {
            let mailbox = Mailbox::at(&root, &id);
            let result = match &self.action {
                Action::Hold { at, digest } => {
                    budget.deadline = Deadline::after(RECORD_TIMEOUT);
                    mailbox
                        .hold_prompt(&self.thread, &self.turn, *at, digest, &mut budget)
                        .map_err(Into::into)
                },
                Action::Settle => self.settle(&mailbox, settings, &mut history, &mut budget),
            };
            if let Err(error) = result {
                errors.push(format!("{id}: {error:#}"));
            }
        }
        if let Err(error) = search.member {
            errors.push(error.to_string());
        }
        ensure!(errors.is_empty(), "{}", errors.join("; "));
        Ok(())
    }

    fn settle(
        &self,
        mailbox: &Mailbox,
        settings: &Settings,
        history: &mut History,
        budget: &mut Budget,
    ) -> Result<()> {
        let StoredSchedule::Present(snapshot) = mailbox.stored_schedule(budget)? else {
            return Ok(());
        };
        if !snapshot.holds_turn(&self.thread, &self.turn) {
            return Ok(());
        }
        let recipient = routing::resolve_recipient(
            &Address::from(mailbox.id()),
            &Scope::Any,
            settings,
            budget,
        )?;
        let settlement = TurnSettlement {
            mailbox,
            snapshot: *snapshot,
            quiet: recipient.quiet_period.into(),
            hold: recipient.hold,
            settings,
        };
        let wake = self.settle_recipient(
            settlement,
            || Ok(Timers::from_path(settings.machines.timer_place())?),
            history,
            budget,
        )?;
        if let SettlementWake::TimerFailed(error) = wake {
            cli::print_command_error(SETTLE_COMMAND, error);
        }
        Ok(())
    }

    fn settle_recipient(
        &self,
        settlement: TurnSettlement<'_>,
        timers: impl FnOnce() -> Result<Timers>,
        history: &mut History,
        budget: &mut Budget,
    ) -> Result<SettlementWake> {
        let TurnSettlement {
            mailbox,
            snapshot,
            quiet,
            hold,
            settings,
        } = settlement;
        let change = mailbox.settle_turn(
            snapshot,
            &self.thread,
            &self.turn,
            quiet,
            |thread, turn, digest| history.proof(thread, turn, digest),
            budget,
        )?;
        let (WakeChange::ArmEarlier(stored), Hold::Active) = (change, hold) else {
            return Ok(SettlementWake::Complete);
        };
        let replacement = timers().and_then(|timers| {
            Ok(arming::replace_wake(
                mailbox,
                Some(&stored),
                |_, schedule, _| {
                    schedule
                        .delivery_due(quiet)
                        .filter(|due| *due < stored.armed_for)
                },
                &timers,
                settings,
                budget,
            )?)
        });
        Ok(replacement.map_or_else(SettlementWake::TimerFailed, |_| SettlementWake::Complete))
    }
}

pub(super) fn run_hold(arguments: Arguments, settings: &Settings) -> ExitCode {
    let prompt = TurnPrompt::read_hold(&arguments, settings, Timestamp::now());
    run(arguments, settings, prompt)
}

pub(super) fn run_settle(arguments: Arguments, settings: &Settings) -> ExitCode {
    let prompt = TurnPrompt::read_settle(&arguments);
    run(arguments, settings, prompt)
}

fn run(arguments: Arguments, settings: &Settings, prompt: Result<TurnPrompt>) -> ExitCode {
    let prompt = match prompt {
        Ok(prompt) => prompt,
        Err(error) => return arguments.usage_error(error),
    };
    match prompt.apply(settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format_args!("{error:#}")),
    }
}

struct CompletedInput {
    digest:   Checksum,
    delivery: DeliveryId,
}

#[derive(Default)]
struct ThreadHistory {
    triggers: BTreeMap<String, TurnTrigger>,
    inputs:   BTreeMap<String, Vec<CompletedInput>>,
}

impl ThreadHistory {
    fn visit(&mut self, thread: &str, record: &[u8]) {
        let Ok(HistoryRecord::EventMsg { payload }) = serde_json::from_slice(record) else {
            return;
        };
        match payload {
            Event::TaskStarted {
                thread_id,
                turn_id,
                turn_attribution,
            } => {
                if thread_id.as_deref().is_none_or(|id| id == thread) {
                    self.triggers.insert(turn_id, turn_attribution.turn_trigger);
                }
            },
            Event::ItemCompleted {
                thread_id,
                turn_id,
                item,
            } => {
                let Item::UserMessage {
                    client_id,
                    content: [Content::Text { text }],
                } = item;
                if thread_id == thread
                    && let Some(turn_id) = turn_id
                    && let Ok(delivery) = DeliveryId::try_from(client_id.as_str())
                {
                    self.inputs
                        .entry(turn_id)
                        .or_default()
                        .push(CompletedInput {
                            digest: Checksum::of(text),
                            delivery,
                        });
                }
            },
        }
    }

    fn read(thread: &str, staff: &Path, budget: &mut Budget) -> Result<Self> {
        let native = NativeId::Codex(thread.to_owned());
        let account = budget.with_part(LOOKUP_BYTES, budget.deadline.remaining()?, |part| {
            routing::current_account(&native, staff, part)
        })?;
        let CurrentAccount::Known { home, .. } = account else {
            return Ok(Self::default());
        };
        let path = codex::history_file(&home, thread, budget)?;
        let cursor = file_tail::cursor_before_end(&path, HOLD_TAIL_BYTES, budget)?;
        let mut history = Self::default();
        let limits = RecordLimits {
            record_bytes: usize::try_from(HOLD_TAIL_BYTES)?,
        };
        let bytes = HOLD_TAIL_BYTES + cursor.check_bytes();
        ensure!(
            budget.reads.remaining() >= bytes,
            "no room for the history tail"
        );
        let result = budget.with_part(bytes, budget.deadline.remaining()?, |part| {
            file_tail::read_records(&cursor, limits, part, |record| {
                history.visit(thread, record);
                Visit::Continue
            })
        });
        // At the limit the reader has no byte for a final check of the end of the file.
        match result {
            Ok(_) | Err(TailStop::Allowance(_)) => Ok(history),
            Err(error) => Err(error.into()),
        }
    }
}

/// All threads of one pass or command share the same read limit and deadline.
struct History {
    staff:   Result<PathBuf, HomeError>,
    threads: BTreeMap<String, ThreadHistory>,
    budget:  Budget,
}

impl History {
    const fn new(staff: Result<PathBuf, HomeError>, deadline: Deadline) -> Self {
        Self {
            staff,
            threads: BTreeMap::new(),
            budget: Budget {
                reads: ReadAllowance::new(SETTLE_BYTES),
                deadline,
            },
        }
    }

    fn proof(&mut self, thread: &str, turn: &str, digest: &Checksum) -> TurnProof {
        let Ok(staff) = &self.staff else {
            return TurnProof::Unknown;
        };
        if self.budget.deadline.remaining().is_err() {
            return TurnProof::Unknown;
        }
        let history = self.threads.entry(thread.to_owned()).or_insert_with(|| {
            ThreadHistory::read(thread, staff, &mut self.budget).unwrap_or_default()
        });
        match history.triggers.get(turn) {
            Some(TurnTrigger::User) => TurnProof::User,
            Some(TurnTrigger::Queue) => {
                let deliveries: Vec<_> = history
                    .inputs
                    .get(turn)
                    .into_iter()
                    .flatten()
                    .filter(|input| &input.digest == digest)
                    .map(|input| input.delivery)
                    .collect();
                if deliveries.is_empty() {
                    TurnProof::Unknown
                } else {
                    TurnProof::Queue(deliveries)
                }
            },
            Some(TurnTrigger::Other) | None => TurnProof::Unknown,
        }
    }
}

/// The pass gives urgent mail a separate budget even if a history read fails.
pub(crate) fn settle_pass(
    mailbox: &Mailbox,
    terms: Terms<'_>,
    settle_time: Duration,
) -> Result<(), MailboxError> {
    let mut budget = Budget::for_attempt(terms.settings, terms.settings.new_attempt(settle_time));
    let mut history = History::new(
        constants::staff_record(),
        budget.deadline.within(HISTORY_TIMEOUT),
    );
    settle_pass_from(mailbox, terms, &mut history, &mut budget)
}

fn settle_pass_from(
    mailbox: &Mailbox,
    terms: Terms<'_>,
    history: &mut History,
    budget: &mut Budget,
) -> Result<(), MailboxError> {
    mailbox.settle_holds(
        terms.now,
        terms.quiet,
        |thread, turn, digest| history.proof(thread, turn, digest),
        budget,
    )
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;

    use serde_json::json;
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::Action;
    use super::History;
    use super::TurnPrompt;
    use crate::budget::tests;
    use crate::cli::arguments::Arguments;
    use crate::identity::Checksum;
    use crate::mailbox::SCHEDULE_FILE;
    use crate::mailbox::delivery_tests;
    use crate::mailbox::delivery_tests::Scene;
    use crate::mailbox::fixture;
    use crate::message::Timestamp;
    use crate::prompt::constants::HOLD_COMMAND;
    use crate::prompt::constants::HOLD_TAIL_BYTES;
    use crate::prompt::constants::SETTLE_BYTES;
    use crate::shared_fixture;

    #[test]
    fn hold_limits_a_small_clock_difference_to_the_present() {
        let folder = TempDir::new().unwrap();
        let settings = shared_fixture::settings(folder.path());
        let now = Timestamp::try_from("2026-02-28T10:00:00Z").unwrap();
        let at = now.plus(settings.clock_skew).to_string();
        let digits = "a".repeat(64);
        let words = [
            "--thread",
            shared_fixture::VERSION_7,
            "--turn",
            "turn-1",
            "--at",
            &at,
            "--digest",
            &digits,
        ]
        .map(Into::into);
        let arguments = Arguments::new(HOLD_COMMAND, words.into_iter());
        let prompt = TurnPrompt::read_hold(&arguments, &settings, now).unwrap();
        assert!(matches!(prompt.action, Action::Hold { at, .. } if at == now));
    }

    #[test]
    fn one_history_budget_covers_all_64_holds() {
        let folder = TempDir::new().unwrap();
        let home = folder.path();
        let staff = home.join("staff.json");
        let archive = home.join("archived_sessions");
        fs::create_dir(&archive).unwrap();
        let settings = shared_fixture::settings(home);
        let threads = std::array::from_fn::<_, 4, _>(|_| Uuid::now_v7().to_string());
        let tail = usize::try_from(HOLD_TAIL_BYTES).unwrap();
        let mut rows = Vec::new();
        let mut holds = Vec::new();
        let checksum = Checksum::of("Read the report.");
        let at = delivery_tests::arrival();
        let started = include_str!("../../tests/fixtures/codex_history/started.jsonl")
            .replace("queue", "user");
        for (number, thread) in threads.iter().enumerate() {
            rows.push(json!({
                "id": format!("s{number:011}"), "kind": "unit", "name": format!("unit-{number}"),
                "family": "codex", "current_session": thread, "home": home
            }));
            let mut records = String::new();
            for index in 0..16 {
                let turn = format!("turn-{index}");
                records.push_str(&started.replace("turn-1", &turn));
                holds.push(json!({
                    "thread": thread, "turn": turn, "at": at,
                    "digest": checksum
                }));
            }
            let path = archive.join(format!("rollout-example-{thread}.jsonl"));
            let padding = " ".repeat(tail - records.len() - 1);
            fs::write(path, format!("{padding}\n{records}")).unwrap();
        }
        shared_fixture::write_staff(&staff, &rows, &settings);
        let fixture = fixture::Fixture::new();
        let scene = Scene::open(fixture.root());
        scene.add_new("Report", at);
        let mut schedule = scene.schedule();
        schedule["prompt_holds"] = json!(holds);
        let path = fixture.root().join(fixture::MAILBOX).join(SCHEDULE_FILE);
        fs::write(path, schedule.to_string()).unwrap();
        let mut budget = tests::ample();
        let mut history = History::new(Ok(staff), budget.deadline);
        scene
            .mailbox
            .settle_holds(
                at,
                delivery_tests::QUIET,
                |thread, turn, digest| {
                    let before = history.budget.reads.used();
                    let proof = history.proof(thread, turn, digest);
                    if turn != "turn-0" {
                        assert_eq!(history.budget.reads.used(), before);
                    }
                    proof
                },
                &mut budget,
            )
            .unwrap();
        let after = scene.schedule();
        let remaining = after["prompt_holds"].as_array().unwrap();
        assert!((16..=48).contains(&remaining.len()), "{after}");
        for thread in &threads {
            let count = remaining
                .iter()
                .filter(|entry| entry["thread"] == *thread)
                .count();
            assert!(matches!(count, 0 | 16), "{thread} {count}");
        }
        assert_eq!(after["last_user_prompt"], json!(at));
        assert!((HOLD_TAIL_BYTES..=SETTLE_BYTES).contains(&history.budget.reads.used()));
    }
}

#[cfg(test)]
#[path = "codex_tests.rs"]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod codex_tests;
