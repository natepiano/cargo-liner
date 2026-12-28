//! The schedule of a mailbox: its version, deadlines, reservations and counts.

use std::num::NonZeroU64;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::Mailbox;
use super::MailboxError;
use super::claim::Cause;
use super::constants::FIRST_GENERATION;
use super::constants::INDEX_FILE;
use super::constants::LAYOUT;
use super::constants::PROMPT_HOLDS;
use super::constants::SCHEDULE_FILE;
use super::constants::SCHEDULE_HEAD_BYTES;
use super::constants::SCHEDULE_HEAD_FIELDS;
use super::constants::SCHEDULE_LIMITS;
use super::damaged::ItemPlace;
use super::durable;
use super::durable::DurableError;
use super::index::Index;
use super::lock::MailboxLock;
use super::receipts::PageNumber;
use super::record;
use super::record::RecordError;
use super::settlement::AttemptKind;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::process::ProcessIdentity;
use crate::support::regular_file;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::WakeState;

/// The part of the schedule that a program with an older layout can read.
#[derive(Deserialize)]
struct LayoutRecord {
    layout: u64,
}

/// How far the cleanup inspected the entries. The file form is `null` or an object.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum CleanupPosition {
    /// It inspected each entry.
    Complete,
    /// It inspected the entries up to this one.
    After {
        /// The area and the name in it, for example `reservations/<MessageId>`.
        entry:  String,
        /// The first expiry that the calls of this cleanup saw. It is absent when no entry that
        /// stays has one.
        expiry: Option<Timestamp>,
    },
}

/// A prompt of a Codex conversation that can be input of this program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PromptHold {
    pub(super) thread: String,
    pub(super) turn:   String,
    pub(super) at:     Timestamp,
    pub(super) digest: Checksum,
}

/// The history can identify several queue inputs with the same text.
pub(crate) enum TurnProof {
    User,
    Queue(Vec<DeliveryId>),
    Unknown,
}

/// What the caller must do after the mailbox releases the lock.
pub(crate) enum WakeChange {
    Keep,
    ArmEarlier(ArmedWake),
}

/// The latest prompt that can delay routine mail.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LastPrompt {
    None,
    At(Timestamp),
}

/// What the history and the mailbox prove about a hold.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HoldEnd {
    UserPrompt,
    QueueTurn,
    NotProved,
}

/// The time of each kind of work. An absent time means no such work.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Deadlines {
    pub(super) delivery:      Option<Timestamp>,
    /// Also the time when an attempt that did not submit yet must be over.
    pub(super) receipt_check: Option<Timestamp>,
    pub(super) retry:         Option<Timestamp>,
    pub(super) notice:        Option<Timestamp>,
    pub(super) cleanup:       Option<Timestamp>,
}

/// The room that a writer holds for a message before its publication.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reservation {
    pub(super) id:           MessageId,
    pub(crate) priority:     Priority,
    pub(super) bytes:        u64,
    pub(super) receipt_page: PageNumber,
    pub(super) expires:      Timestamp,
    pub(super) writer:       ProcessIdentity,
}

/// What the mailbox holds. Each count of mail includes the reservations and the claimed mail.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Counts {
    pub(super) routine:         Usage,
    pub(super) urgent:          Usage,
    pub(super) receipts:        ReceiptUsage,
    /// The disk blocks of the message files in `pending/`.
    pub(super) allocated_bytes: u64,
}

/// The number of messages and the bytes of their files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Usage {
    pub(crate) messages: u64,
    pub(crate) bytes:    u64,
}

impl Usage {
    pub(super) const fn add(&mut self, bytes: u64) {
        self.messages = self.messages.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// The sum of two groups.
    pub(super) const fn plus(self, other: Self) -> Self {
        Self {
            messages: self.messages.saturating_add(other.messages),
            bytes:    self.bytes.saturating_add(other.bytes),
        }
    }

    pub(super) const fn remove(&mut self, bytes: u64) {
        self.messages = self.messages.saturating_sub(1);
        self.bytes = self.bytes.saturating_sub(bytes);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReceiptUsage {
    pub(super) entries: u64,
}

/// Whether a condition had its notice request before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeRequest {
    New,
    Repeated,
}

/// The file form of each notice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NoticeRecord<Condition, State> {
    pub(super) condition: Condition,
    /// The start of the condition. The ID of each message about it comes from this time.
    pub(super) since:     Timestamp,
    pub(super) state:     State,
}

/// A notice to a person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Notice {
    Requested(RequestedNotice),
    /// It only shows that the sender of a message got the notice about the delay of its mail.
    SenderTold(NoticeRecord<DelayCondition, DelayState>),
}

impl Notice {
    /// The notice about `condition`, which started at `since`. No part of it is sent.
    pub(super) fn open(condition: impl Into<NoticeCondition>, since: Timestamp) -> Self {
        Self::Requested(match condition.into() {
            NoticeCondition::Delivery(condition) => RequestedNotice::Delivery(NoticeRecord {
                condition,
                since,
                state: DeliveryNoticeState::Open,
            }),
            NoticeCondition::Mailbox(condition) => RequestedNotice::Mailbox(NoticeRecord {
                condition,
                since,
                state: MailboxNoticeState::Open,
            }),
        })
    }
}

/// A notice that a pass sends because of a condition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum RequestedNotice {
    Delivery(NoticeRecord<DeliveryCondition, DeliveryNoticeState>),
    Mailbox(NoticeRecord<MailboxCondition, MailboxNoticeState>),
}

impl RequestedNotice {
    pub(super) const fn condition(&self) -> NoticeCondition {
        match self {
            Self::Delivery(notice) => NoticeCondition::Delivery(notice.condition),
            Self::Mailbox(notice) => NoticeCondition::Mailbox(notice.condition),
        }
    }

    /// The start of the condition.
    pub(super) const fn since(&self) -> Timestamp {
        match self {
            Self::Delivery(notice) => notice.since,
            Self::Mailbox(notice) => notice.since,
        }
    }

    /// Whether a part of it is not sent.
    pub(super) const fn is_open(&self) -> bool {
        match self {
            Self::Delivery(notice) => !matches!(notice.state, DeliveryNoticeState::Sent),
            Self::Mailbox(notice) => matches!(notice.state, MailboxNoticeState::Open),
        }
    }

    pub(super) fn mark_sent(&mut self) {
        match self {
            Self::Delivery(notice) => notice.state = DeliveryNoticeState::Sent,
            Self::Mailbox(notice) => notice.state = MailboxNoticeState::Sent,
        }
    }
}

/// What a requested notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeCondition {
    Delivery(DeliveryCondition),
    Mailbox(MailboxCondition),
}

impl From<DeliveryCondition> for NoticeCondition {
    fn from(condition: DeliveryCondition) -> Self { Self::Delivery(condition) }
}

impl From<MailboxCondition> for NoticeCondition {
    fn from(condition: MailboxCondition) -> Self { Self::Mailbox(condition) }
}

/// Why the senders of a delivery and the owner get a notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DeliveryCondition {
    /// The delivery ended with no confirmed receipt.
    Failed { delivery: DeliveryId },
    /// Nothing proves the result of the delivery.
    Uncertain { delivery: DeliveryId },
}

impl DeliveryCondition {
    pub(super) const fn delivery(self) -> DeliveryId {
        match self {
            Self::Failed { delivery } | Self::Uncertain { delivery } => delivery,
        }
    }
}

/// Why only the owner gets a notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MailboxCondition {
    /// The published file of a message gave no message.
    Damaged {
        message: MessageId,
        place:   ItemPlace,
    },
    /// The routine mailbox has no room.
    Full,
    /// A pass used its processor time, and no work moved.
    Stalled,
    /// The cleanup cannot read this receipt page.
    DamagedReceiptPage {
        page:     PageNumber,
        priority: Priority,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DelayCondition {
    /// This message waited for too long.
    Delayed { message: MessageId },
}

/// Whether something keeps the due mail of the mailbox. Only a pass changes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum MailDelay {
    /// Nothing is known that keeps the mail.
    NotDelayed,
    /// Something keeps mail from the time `since`. The last pass that tried found `cause`.
    Delayed { since: Timestamp, cause: Cause },
}

/// Which parts of the notice about a delivery were sent. A part that was sent is never sent again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryNoticeState {
    Open,
    /// The alert is open. The senders of these messages need no more notice.
    SendersTold(Vec<MessageId>),
    /// The alert was sent, and a notice to a sender is open. The senders of these messages need no
    /// more notice.
    AlertSent(Vec<MessageId>),
    Sent,
}

/// Whether the alert about a mailbox was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MailboxNoticeState {
    Open,
    Sent,
}

/// The one state of a notice that only shows what a sender knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DelayState {
    Sent,
}

/// Why the schedule was not read or not changed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ScheduleError {
    #[error("the schedule has layout {0}, which is newer than this program")]
    NewerLayout(u64),
    #[error("the schedule changed from version {read} to version {stored}")]
    Stale { read: u64, stored: u64 },
    #[error("the writer has generation {held}, and the mailbox has generation {stored}")]
    Superseded { held: u64, stored: u64 },
    #[error("the schedule cannot be read")]
    Record(#[from] RecordError),
    #[error("the new content of `{file}` passes its limits")]
    Limit {
        file:   &'static str,
        source: JsonError,
    },
    #[error("the schedule has the last version, and no version comes after it")]
    LastVersion,
    #[error("the mailbox has the last writer generation")]
    LastGeneration,
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// What `schedule.json` of a mailbox gave.
#[derive(Debug)]
pub(crate) enum StoredSchedule {
    /// The mailbox has no schedule. This says nothing about its mail, which
    /// `Mailbox::stored_schedule` looks for.
    Absent,
    Present(Box<Schedule>),
}

/// Reads the schedule of the mailbox `id` in the folder `root`. It creates nothing and takes no
/// lock. Mail with no schedule is an error.
pub(crate) fn stored_schedule(
    root: &Path,
    id: &MailboxId,
    budget: &mut Budget,
) -> Result<StoredSchedule, MailboxError> {
    Mailbox::at(root, id).stored_schedule(budget)
}

impl StoredSchedule {
    /// Reads the schedule of `mailbox`. A caller with the lock gets the last commit.
    pub(super) fn read(mailbox: &Mailbox, budget: &mut Budget) -> Result<Self, MailboxError> {
        match Schedule::read(&mailbox.folder, budget) {
            Err(ScheduleError::Record(RecordError::Missing)) => Ok(Self::Absent),
            schedule => Ok(Self::Present(Box::new(schedule?))),
        }
    }
}

/// The first fields of the schedule. A step that needs no other field reads only these.
#[derive(Clone, Copy, Debug, Deserialize)]
pub(super) struct ScheduleHead {
    layout:                       u64,
    version:                      u64,
    pub(super) writer_generation: u64,
    pub(super) receipt_pages:     NonZeroU64,
}

/// Whether the mailbox takes mail. The writer generation shows it: an odd number takes mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriterState {
    Taking,
    Stopped,
}

impl WriterState {
    pub(super) const fn of(generation: u64) -> Self {
        if generation % 2 == 1 {
            Self::Taking
        } else {
            Self::Stopped
        }
    }
}

/// Whether mail of one priority waits for a delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Nothing,
    Mail,
}

/// The one record that decides when a mailbox has work. The first five fields keep their place,
/// because `ScheduleHead` reads them from the first bytes of the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Schedule {
    layout:                       u64,
    /// It grows by one on each commit.
    pub(super) version:           u64,
    /// The version of the index that belongs to this schedule. Another version in `index.json`
    /// shows that a writer stopped between the two files.
    pub(super) index_version:     u64,
    /// The transfer of a recipient changes it. It has no link to the staff record.
    pub(super) writer_generation: u64,
    /// The number of receipt pages of each group. The page of a message comes from it, so it stays
    /// the same for the life of the mailbox.
    pub(super) receipt_pages:     NonZeroU64,
    /// The server refused a message. All stored mail waits until this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) refused_until:     Option<Timestamp>,
    /// The start of the interval that collects routine mail. It is absent with no routine mail.
    pub(super) batch_start:       Option<Timestamp>,
    pub(super) last_user_prompt:  Option<Timestamp>,
    pub(super) prompt_holds:      Vec<PromptHold>,
    pub(super) deadlines:         Deadlines,
    pub(crate) wake:              Option<ArmedWake>,
    pub(super) reservations:      Vec<Reservation>,
    pub(super) counts:            Counts,
    pub(super) cleanup_position:  CleanupPosition,
    pub(super) delay:             MailDelay,
    pub(super) notices:           Vec<Notice>,
}

impl Schedule {
    pub(crate) const fn writer_state(&self) -> WriterState {
        WriterState::of(self.writer_generation)
    }

    pub(super) fn change_writer_state(&mut self) -> Result<(), ScheduleError> {
        self.writer_generation = self
            .writer_generation
            .checked_add(1)
            .ok_or(ScheduleError::LastGeneration)?;
        self.refused_until = None;
        Ok(())
    }

    /// The schedule of a mailbox with no mail, an index of version `index_version` and
    /// `receipt_pages` pages in each group of receipts.
    pub(super) fn first(index_version: u64, receipt_pages: NonZeroU64) -> Self {
        Self {
            layout: LAYOUT,
            version: index_version,
            index_version,
            writer_generation: FIRST_GENERATION,
            receipt_pages,
            refused_until: None,
            batch_start: None,
            last_user_prompt: None,
            prompt_holds: Vec::new(),
            deadlines: Deadlines::default(),
            wake: None,
            reservations: Vec::new(),
            counts: Counts::default(),
            cleanup_position: CleanupPosition::Complete,
            delay: MailDelay::NotDelayed,
            notices: Vec::new(),
        }
    }

    pub(super) fn read(folder: &Path, budget: &mut Budget) -> Result<Self, ScheduleError> {
        let bytes = record::read_bytes(&folder.join(SCHEDULE_FILE), SCHEDULE_LIMITS, budget)?;
        // A newer layout can have other fields and a larger shape, so its number comes first and
        // has only the limit of the bytes.
        let LayoutRecord { layout } = serde_json::from_slice(&bytes)
            .map_err(JsonError::from)
            .map_err(RecordError::from)?;
        if layout > LAYOUT {
            return Err(ScheduleError::NewerLayout(layout));
        }
        Ok(json_shape::parse(&bytes, SCHEDULE_LIMITS).map_err(RecordError::from)?)
    }

    /// Refuses a writer that read the generation `held` at its first lock and lost the mailbox to a
    /// transfer after that.
    pub(super) const fn require_generation(&self, held: u64) -> Result<(), ScheduleError> {
        require_generation(self.writer_generation, held)
    }

    /// The time of the first work of any kind. A pass does each kind.
    pub(crate) fn earliest_deadline(&self) -> Option<Timestamp> {
        let Deadlines {
            delivery,
            receipt_check,
            retry,
            notice,
            cleanup,
        } = self.deadlines;
        [delivery, receipt_check, retry, notice, cleanup]
            .into_iter()
            .flatten()
            .min()
    }

    /// The first time of the work that cannot wait for a cleanup: the mail, the receipt checks, the
    /// retries and the notices.
    pub(crate) fn urgent_due(&self) -> Option<Timestamp> {
        let Deadlines {
            delivery,
            receipt_check,
            retry,
            notice,
            ..
        } = self.deadlines;
        [delivery, receipt_check, retry, notice]
            .into_iter()
            .flatten()
            .min()
    }

    /// The time of the open notices.
    pub(crate) const fn notice_due(&self) -> Option<Timestamp> { self.deadlines.notice }

    /// The time of the next cleanup.
    pub(crate) const fn cleanup_due(&self) -> Option<Timestamp> { self.deadlines.cleanup }

    /// Keeps the later of the stored prompt time and `at`.
    pub(super) fn record_prompt(&mut self, at: Timestamp) {
        self.last_user_prompt = self.last_user_prompt.max(Some(at));
    }

    /// Returns the latest time among user prompts and unresolved holds.
    pub(super) fn last_prompt(&self) -> LastPrompt {
        self.prompt_holds
            .iter()
            .map(|hold| hold.at)
            .chain(self.last_user_prompt)
            .max()
            .map_or(LastPrompt::None, LastPrompt::At)
    }

    /// Checks whether the schedule has a hold for this thread and turn.
    pub(crate) fn holds_turn(&self, thread: &str, turn: &str) -> bool {
        self.prompt_holds
            .iter()
            .any(|hold| hold.thread == thread && hold.turn == turn)
    }

    /// A full list counts the oldest hold as a user prompt.
    pub(super) fn add_hold(&mut self, hold: PromptHold) {
        self.prompt_holds.push(hold);
        if self.prompt_holds.len() > PROMPT_HOLDS
            && let Some((oldest, _)) = self
                .prompt_holds
                .iter()
                .enumerate()
                .min_by_key(|(_, hold)| hold.at)
        {
            let removed = self.prompt_holds.remove(oldest);
            self.record_prompt(removed.at);
        }
    }

    /// Ends only the hold that the history and the mailbox prove.
    pub(super) fn end_hold(&mut self, hold: &PromptHold, end: HoldEnd) {
        if end != HoldEnd::NotProved
            && let Some(index) = self.prompt_holds.iter().position(|stored| stored == hold)
        {
            self.prompt_holds.remove(index);
            if end == HoldEnd::UserPrompt {
                self.record_prompt(hold.at);
            }
        }
    }

    /// Removes holds whose quiet period ended by `now`.
    pub(super) fn remove_expired_holds(&mut self, now: Timestamp, quiet: Duration) {
        self.prompt_holds.retain(|hold| hold.at.plus(quiet) > now);
    }

    /// The end of the quiet period of the waiting routine mail.
    pub(crate) fn delivery_due(&self, quiet: Duration) -> Option<Timestamp> {
        let start = self.batch_start?;
        Some(
            match self.last_prompt() {
                LastPrompt::None => start,
                LastPrompt::At(at) => start.max(at),
            }
            .plus(quiet),
        )
    }

    /// The time when routine mail can go. It is absent when nothing keeps the mail.
    pub(super) fn routine_due(
        &self,
        attempt_kind: AttemptKind,
        quiet: Duration,
    ) -> Option<Timestamp> {
        let after_prompt = match self.last_prompt() {
            LastPrompt::None => None,
            LastPrompt::At(at) => Some(at.plus(quiet)),
        };
        match attempt_kind {
            AttemptKind::First => self.delivery_due(quiet).or(after_prompt),
            // A retry had its batch interval before the first attempt.
            AttemptKind::Later => after_prompt,
        }
    }

    /// Adds the reservation with its room, and gives the time when its message is due.
    pub(super) fn reserve(
        &mut self,
        reservation: Reservation,
        quiet: Duration,
        now: Timestamp,
    ) -> Timestamp {
        let due = match reservation.priority {
            Priority::Urgent => now,
            Priority::Routine => {
                self.batch_start.get_or_insert(now);
                self.delivery_due(quiet).map_or(now, |due| due.max(now))
            },
        };
        keep_earliest(&mut self.deadlines.delivery, due);
        self.usage(reservation.priority).add(reservation.bytes);
        self.reservations.push(reservation);
        due
    }

    /// The reservations that a repair can end. The others have a notice about an item that stays in
    /// `pending/`, and they wait for the owner of the mailbox or for a new send of the message.
    pub(crate) fn open_reservations(&self) -> impl Iterator<Item = &Reservation> {
        self.reservations.iter().filter(|held| {
            !self.has_notice(MailboxCondition::Damaged {
                message: held.id,
                place:   ItemPlace::Pending,
            })
        })
    }

    /// Removes the reservation of a message that the index has now. The message keeps the room.
    pub(super) fn take_reservation(&mut self, id: MessageId) -> Option<Reservation> {
        let position = self.reservations.iter().position(|held| held.id == id)?;
        Some(self.reservations.remove(position))
    }

    /// Removes the reservation of a message that never entered. Its room and its part of the
    /// delivery deadline go with it.
    pub(super) fn release_reservation(&mut self, id: MessageId, index: &Index, quiet: Duration) {
        if let Some(Reservation {
            priority, bytes, ..
        }) = self.take_reservation(id)
        {
            self.usage(priority).remove(bytes);
            self.restore_delivery(index, quiet);
        }
    }

    /// Sets the delivery deadline again after a reservation went away.
    pub(crate) fn restore_delivery(&mut self, index: &Index, quiet: Duration) {
        let routine = self.waits(index, Priority::Routine);
        let urgent = self.waits(index, Priority::Urgent);
        if routine == Waiting::Nothing {
            self.batch_start = None;
        }
        if urgent == Waiting::Nothing {
            self.deadlines.delivery = self.delivery_due(quiet);
        }
    }

    /// Removes the delivery deadline when no mail waits. Other mail keeps its deadline.
    pub(super) fn clear_delivery(&mut self, index: &Index) {
        let nothing = [Priority::Routine, Priority::Urgent]
            .into_iter()
            .all(|priority| self.waits(index, priority) == Waiting::Nothing);
        if nothing {
            self.batch_start = None;
            self.deadlines.delivery = None;
        }
    }

    fn waits(&self, index: &Index, priority: Priority) -> Waiting {
        if self.writer_state() == WriterState::Stopped {
            return Waiting::Nothing;
        }
        let reserved = || {
            self.open_reservations()
                .any(|held| held.priority == priority)
        };
        if index.oldest_unclaimed(priority).is_some() || reserved() {
            Waiting::Mail
        } else {
            Waiting::Nothing
        }
    }

    pub(super) const fn usage(&mut self, priority: Priority) -> &mut Usage {
        match priority {
            Priority::Routine => &mut self.counts.routine,
            Priority::Urgent => &mut self.counts.urgent,
        }
    }

    /// Whether a pass comes for work that is due at `due` and that version `version` added. The
    /// writer of a later wake read that work. A wake whose time is over brings no pass, and a wake
    /// that is not confirmed can fail to start.
    pub(super) fn has_wake_for(&self, version: u64, due: Timestamp, now: Timestamp) -> bool {
        self.wake.as_ref().is_some_and(|wake| {
            wake.state == WakeState::Confirmed
                && wake.armed_for >= now
                && (wake.version >= version || wake.armed_for <= due)
        })
    }

    /// Stores the confirmed wake `armed` when no later writer stored a wake, and gives the wake
    /// that has no use now.
    pub(super) fn keep_later_wake(&mut self, armed: ArmedWake) -> Option<ArmedWake> {
        match &self.wake {
            Some(stored) if stored.version > armed.version => self.unused(armed),
            _ => self.wake.replace(armed),
        }
    }

    /// Gives back the wake `armed`, which has no place in the schedule, when its timer has no use.
    /// The timer of a stored wake that is not confirmed can fail to start, so `armed` then keeps
    /// its timer.
    pub(super) fn unused(&self, armed: ArmedWake) -> Option<ArmedWake> {
        match &self.wake {
            Some(ArmedWake {
                state: WakeState::Starting,
                ..
            }) => None,
            _ => Some(armed),
        }
    }

    /// Asks the next pass for a notice about `condition`, one time while the condition continues.
    pub(super) fn request_notice(
        &mut self,
        condition: impl Into<NoticeCondition>,
        now: Timestamp,
    ) -> NoticeRequest {
        let condition = condition.into();
        if self.has_notice(condition) {
            return NoticeRequest::Repeated;
        }
        self.notices.push(Notice::open(condition, now));
        self.deadlines.notice = Some(now);
        NoticeRequest::New
    }

    pub(super) fn has_notice(&self, condition: impl Into<NoticeCondition>) -> bool {
        let condition = condition.into();
        self.requested_notices()
            .any(|notice| notice.condition() == condition)
    }

    /// Forgets the notice about a condition that ended.
    pub(super) fn clear_notice(&mut self, condition: impl Into<NoticeCondition>) {
        let condition = condition.into();
        self.notices.retain(|notice| {
            !matches!(notice, Notice::Requested(notice) if notice.condition() == condition)
        });
        self.end_notice_deadline();
    }

    /// Notes at `now` that nothing more is sent about `condition`, also when no notice was open.
    pub(super) fn add_sent_notice(&mut self, condition: DeliveryCondition, now: Timestamp) {
        if !self.has_notice(condition) {
            let notice = RequestedNotice::Delivery(NoticeRecord {
                condition,
                since: now,
                state: DeliveryNoticeState::Sent,
            });
            self.notices.push(Notice::Requested(notice));
        }
    }

    /// Notes at `now` that the sender of `message` knows about the delay.
    pub(super) fn mark_told(&mut self, message: MessageId, now: Timestamp) {
        if !self.told_messages().any(|told| told == message) {
            self.notices.push(Notice::SenderTold(NoticeRecord {
                condition: DelayCondition::Delayed { message },
                since:     now,
                state:     DelayState::Sent,
            }));
        }
    }

    /// The messages whose senders know about the delay.
    pub(super) fn told_messages(&self) -> impl Iterator<Item = MessageId> {
        self.notices.iter().filter_map(|notice| match notice {
            Notice::Requested(_) => None,
            Notice::SenderTold(told) => {
                let DelayCondition::Delayed { message } = told.condition;
                Some(message)
            },
        })
    }

    pub(super) fn requested_notices(&self) -> impl Iterator<Item = &RequestedNotice> {
        self.notices.iter().filter_map(|notice| match notice {
            Notice::Requested(notice) => Some(notice),
            Notice::SenderTold(_) => None,
        })
    }

    /// The notices with a part that is not sent.
    pub(super) fn open_notices(&self) -> impl Iterator<Item = &RequestedNotice> {
        self.requested_notices().filter(|notice| notice.is_open())
    }

    /// Removes the notice deadline when no notice is open.
    pub(super) fn end_notice_deadline(&mut self) {
        if self.open_notices().next().is_none() {
            self.deadlines.notice = None;
        }
    }

    /// Notes at `now` that `cause` keeps the mail. The first time stays, but a time after `now`
    /// comes from another clock setting and becomes `now`.
    pub(super) fn note_delay(&mut self, cause: Cause, now: Timestamp) {
        let since = match self.delay {
            MailDelay::NotDelayed => now,
            MailDelay::Delayed { since, .. } => since.min(now),
        };
        self.delay = MailDelay::Delayed { since, cause };
    }

    /// Lets the message `to` show that its sender knows about the delay, in the place of the
    /// message `from`. With no other message of the sender, nothing shows it.
    pub(super) fn move_marker(&mut self, from: MessageId, to: Option<MessageId>) {
        let marked = DelayCondition::Delayed { message: from };
        self.notices.retain_mut(|notice| match notice {
            Notice::SenderTold(told) if told.condition == marked => match to {
                Some(message) => {
                    told.condition = DelayCondition::Delayed { message };
                    true
                },
                None => false,
            },
            _ => true,
        });
    }

    /// Ends the delay. A later delay gives each sender a new notice.
    pub(super) fn end_delay(&mut self) {
        self.delay = MailDelay::NotDelayed;
        self.notices
            .retain(|notice| matches!(notice, Notice::Requested(_)));
    }

    /// Stores a change that began from `read_version`.
    pub(super) fn commit(
        self,
        lock: &MailboxLock,
        read_version: u64,
        budget: &mut Budget,
    ) -> Result<Self, ScheduleError> {
        Self::check(lock, read_version, budget)?;
        self.store(lock, next_version(read_version)?)
    }

    /// Stores a change of the index and of the schedule that began from `read_version`.
    pub(super) fn commit_with_index(
        self,
        mut index: Index,
        lock: &MailboxLock,
        read_version: u64,
        budget: &mut Budget,
    ) -> Result<(Self, Index), ScheduleError> {
        Self::check(lock, read_version, budget)?;
        let version = next_version(read_version)?;
        index.version = version;
        let schedule = Self {
            version,
            index_version: version,
            ..self
        };
        // Both forms must pass their limits before the first file changes.
        let index_json = index.to_bytes().map_err(|source| ScheduleError::Limit {
            file: INDEX_FILE,
            source,
        })?;
        let schedule_json = schedule.to_bytes()?;
        durable::replace(lock, INDEX_FILE, &index_json)?;
        durable::replace(lock, SCHEDULE_FILE, &schedule_json)?;
        Ok((schedule, index))
    }

    /// Refuses a change that began from an old version.
    fn check(
        lock: &MailboxLock,
        read_version: u64,
        budget: &mut Budget,
    ) -> Result<(), ScheduleError> {
        let stored = ScheduleHead::read(lock.folder(), budget)?;
        if stored.version != read_version {
            return Err(ScheduleError::Stale {
                read:   read_version,
                stored: stored.version,
            });
        }
        Ok(())
    }

    /// Writes the schedule with `version`.
    pub(super) fn store(self, lock: &MailboxLock, version: u64) -> Result<Self, ScheduleError> {
        let schedule = Self { version, ..self };
        durable::replace(lock, SCHEDULE_FILE, &schedule.to_bytes()?)?;
        Ok(schedule)
    }

    fn to_bytes(&self) -> Result<Vec<u8>, ScheduleError> {
        record::to_bytes(self, SCHEDULE_LIMITS).map_err(|source| ScheduleError::Limit {
            file: SCHEDULE_FILE,
            source,
        })
    }
}

impl ScheduleHead {
    /// Reads the first bytes of the schedule. It reads the complete schedule only when these bytes
    /// have another form.
    pub(super) fn read(folder: &Path, budget: &mut Budget) -> Result<Self, ScheduleError> {
        let head = match Self::read_start(folder, budget).map_err(RecordError::from)? {
            Some(head) => head,
            None => Schedule::read(folder, budget)?.into(),
        };
        if head.layout > LAYOUT {
            return Err(ScheduleError::NewerLayout(head.layout));
        }
        Ok(head)
    }

    fn read_start(folder: &Path, budget: &mut Budget) -> Result<Option<Self>, ReadError> {
        // The read of the complete schedule gives the error of a file that does not open.
        let Ok(file) = regular_file::open(&folder.join(SCHEDULE_FILE)) else {
            return Ok(None);
        };
        let mut bytes = bounded::read_start(file, SCHEDULE_HEAD_BYTES, budget)?;
        let end = bytes
            .iter()
            .enumerate()
            .filter(|(_, byte)| **byte == b',')
            .nth(SCHEDULE_HEAD_FIELDS - 1);
        let Some((end, _)) = end else {
            return Ok(None);
        };
        bytes.truncate(end);
        bytes.push(b'}');
        Ok(serde_json::from_slice(&bytes).ok())
    }

    /// Refuses a change that began at the writer generation `held` before a transfer.
    pub(super) const fn require_generation(&self, held: u64) -> Result<(), ScheduleError> {
        require_generation(self.writer_generation, held)
    }
}

impl From<Schedule> for ScheduleHead {
    fn from(schedule: Schedule) -> Self {
        Self {
            layout:            schedule.layout,
            version:           schedule.version,
            writer_generation: schedule.writer_generation,
            receipt_pages:     schedule.receipt_pages,
        }
    }
}

const fn require_generation(stored: u64, held: u64) -> Result<(), ScheduleError> {
    if stored > held {
        return Err(ScheduleError::Superseded { held, stored });
    }
    Ok(())
}

/// Keeps the earlier one of a deadline and `at`.
pub(super) fn keep_earliest(deadline: &mut Option<Timestamp>, at: Timestamp) {
    *deadline = Some(deadline.map_or(at, |stored| stored.min(at)));
}

/// The version of the commit after `version`.
pub(super) fn next_version(version: u64) -> Result<u64, ScheduleError> {
    version.checked_add(1).ok_or(ScheduleError::LastVersion)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::num::NonZeroU64;

    use serde_json::json;

    use super::ArmedWake;
    use super::Cause;
    use super::Checksum;
    use super::CleanupPosition;
    use super::Counts;
    use super::Deadlines;
    use super::DeliveryCondition;
    use super::DeliveryNoticeState;
    use super::MailDelay;
    use super::MailboxCondition;
    use super::Notice;
    use super::NoticeRecord;
    use super::PROMPT_HOLDS;
    use super::PageNumber;
    use super::ProcessIdentity;
    use super::PromptHold;
    use super::ReceiptUsage;
    use super::RequestedNotice;
    use super::Reservation;
    use super::SCHEDULE_LIMITS;
    use super::Schedule;
    use super::Usage;
    use super::WakeState;
    use super::json_shape;
    use crate::identity::DeliveryId;
    use crate::identity::MessageId;
    use crate::identity::Priority;
    use crate::mailbox::constants::CAUSE_BYTES;
    use crate::mailbox::constants::DAMAGED_ITEMS;
    use crate::mailbox::constants::DAMAGED_NOTICES;
    use crate::mailbox::constants::DIRECT_CLAIMS;
    use crate::mailbox::constants::MAILBOX_MESSAGES;
    use crate::mailbox::constants::TEMPORARY_FOLDER;
    use crate::mailbox::constants::TURN_BYTES;
    use crate::mailbox::damaged::ItemPlace;
    use crate::mailbox::fixture;
    use crate::mailbox::fixture::Fixture;
    use crate::message::Timestamp;
    use crate::process::Pid;
    use crate::wake::constants::UNIT_NAME_BYTES;

    /// The bytes of the longest file name.
    const FILE_NAME_BYTES: usize = 255;
    /// The longest form of a process start, which macOS gives.
    const LONGEST_START: &str = "Wed Sep 30 23:59:59 2026";

    /// A schedule with the longest form of each field that has no list.
    fn full_schedule(now: Timestamp) -> Schedule {
        let usage = Usage {
            messages: u64::MAX,
            bytes:    u64::MAX,
        };
        // JSON writes this character as six bytes.
        let name = "\u{1}".repeat(FILE_NAME_BYTES);
        let mut schedule = Schedule {
            version: u64::MAX,
            index_version: u64::MAX,
            writer_generation: u64::MAX,
            receipt_pages: NonZeroU64::MAX,
            refused_until: Some(now),
            batch_start: Some(now),
            last_user_prompt: Some(now),
            deadlines: Deadlines {
                delivery:      Some(now),
                receipt_check: Some(now),
                retry:         Some(now),
                notice:        Some(now),
                cleanup:       Some(now),
            },
            cleanup_position: CleanupPosition::After {
                entry:  format!("{TEMPORARY_FOLDER}/{name}"),
                expiry: Some(now),
            },
            counts: Counts {
                routine:         usage,
                urgent:          usage,
                receipts:        ReceiptUsage { entries: u64::MAX },
                allocated_bytes: u64::MAX,
            },
            delay: MailDelay::Delayed {
                since: now,
                // JSON writes this character as two bytes.
                cause: Cause::new("\\".repeat(CAUSE_BYTES)),
            },
            wake: Some(ArmedWake {
                armed_for: now,
                unit:      "w".repeat(UNIT_NAME_BYTES),
                version:   u64::MAX,
                state:     WakeState::Confirmed,
            }),
            ..fixture::first_schedule()
        };
        for condition in [
            MailboxCondition::Full,
            MailboxCondition::Stalled,
            MailboxCondition::DamagedReceiptPage {
                page:     largest_page(),
                priority: Priority::Routine,
            },
        ] {
            schedule.request_notice(condition, now);
        }
        // No message of the mailbox belongs to a damaged record of direct mail.
        for _ in 0..DIRECT_CLAIMS {
            let delivery = DeliveryId::new();
            schedule.request_notice(DeliveryCondition::Uncertain { delivery }, now);
        }
        schedule
    }

    fn largest_page() -> PageNumber { serde_json::from_value(json!(u64::MAX)).unwrap() }

    fn request_damaged(schedule: &mut Schedule, place: ItemPlace, count: usize, now: Timestamp) {
        for _ in 0..count {
            let message = MessageId::new();
            schedule.request_notice(MailboxCondition::Damaged { message, place }, now);
        }
    }

    /// The limits of a read apply to the bytes and to the count of values.
    fn assert_fits(schedule: &Schedule) {
        let bytes = schedule.to_bytes().unwrap();
        let read: Schedule = json_shape::parse(&bytes, SCHEDULE_LIMITS).unwrap();
        assert_eq!(read, *schedule);
    }

    #[test]
    fn a_full_mailbox_has_room_for_each_notice_about_a_damaged_message() {
        let fixture = Fixture::new();
        let now = fixture::time("2026-02-28T10:00:00.123456Z");
        // A message with a reservation has no claim, so it has no notice about a delivery.
        let largest = Reservation {
            receipt_page: largest_page(),
            writer: ProcessIdentity {
                pid:   Pid::from(u32::MAX),
                start: serde_json::from_value(json!(LONGEST_START)).unwrap(),
            },
            ..fixture::reservation(MessageId::new(), u64::MAX, &fixture.settings)
        };
        let mut schedule = full_schedule(now);
        for _ in 0..PROMPT_HOLDS {
            schedule.add_hold(PromptHold {
                thread: MessageId::new().to_string(),
                turn:   "\u{1}".repeat(TURN_BYTES),
                at:     now,
                digest: Checksum::of("prompt"),
            });
        }
        for _ in 0..MAILBOX_MESSAGES {
            let message = MessageId::new();
            schedule.reservations.push(Reservation {
                id: message,
                ..largest.clone()
            });
            let place = ItemPlace::Pending;
            schedule.request_notice(MailboxCondition::Damaged { message, place }, now);
        }
        request_damaged(&mut schedule, ItemPlace::Damaged, DAMAGED_ITEMS, now);
        assert_fits(&schedule);
    }

    #[test]
    fn a_full_mailbox_has_room_for_each_sender_that_knows_about_a_delay() {
        let now = fixture::time("2026-02-28T10:00:00.123456Z");
        let mut schedule = full_schedule(now);
        for _ in 0..MAILBOX_MESSAGES {
            let message = MessageId::new();
            schedule.mark_told(message, now);
        }
        request_damaged(&mut schedule, ItemPlace::Damaged, DAMAGED_NOTICES, now);
        assert_fits(&schedule);
    }

    #[test]
    fn a_full_mailbox_has_room_for_the_sent_parts_of_each_delivery_notice() {
        let now = fixture::time("2026-02-28T10:00:00.123456Z");
        // The share of a message is the largest when each delivery has one message.
        for state in [
            DeliveryNoticeState::SendersTold,
            DeliveryNoticeState::AlertSent,
        ] {
            let mut schedule = full_schedule(now);
            for _ in 0..MAILBOX_MESSAGES {
                let notice = RequestedNotice::Delivery(NoticeRecord {
                    condition: DeliveryCondition::Uncertain {
                        delivery: DeliveryId::new(),
                    },
                    since:     now,
                    state:     state(vec![MessageId::new()]),
                });
                schedule.notices.push(Notice::Requested(notice));
            }
            request_damaged(&mut schedule, ItemPlace::Damaged, DAMAGED_NOTICES, now);
            assert_fits(&schedule);
        }
    }
}
