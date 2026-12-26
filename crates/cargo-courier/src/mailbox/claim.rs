//! The claims of a mailbox. A claim is the durable record of one delivery, and it holds no body.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::io::Error as IoError;
use std::num::NonZeroU32;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::Mailbox;
use super::capacity;
use super::constants::CAUSE_BYTES;
use super::constants::CLAIM_LIMITS;
use super::constants::DELIVERY_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::direct::DirectClaim;
use super::direct::DirectFacts;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::outcome;
use crate::process::ProcessError;
use crate::process::ProcessIdentity;
use crate::transport::Destination;
use crate::transport::ProvenRoute;
use crate::transport::RejectionReason;

/// What each claim knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ClaimFacts {
    pub(super) delivery:    DeliveryId,
    /// In arrival order. A claim has at least one message.
    pub(super) messages:    Vec<MessageId>,
    pub(super) priority:    Priority,
    pub(super) destination: Destination,
    /// The number of this submission. The first one is 1.
    pub(super) attempt:     NonZeroU32,
    /// The process that made the attempt.
    pub(super) owner:       ProcessIdentity,
}

/// The submission that can have reached the recipient.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Sent {
    pub(super) text_checksum:   Checksum,
    pub(super) route:           ProvenRoute,
    pub(super) submitted_at:    Timestamp,
    pub(super) checks_done:     usize,
    /// The bytes that the later receipt checks can still read. It is the smallest number that is
    /// sure, so a process that stops never gives bytes back.
    pub(super) read_bytes_left: u64,
}

/// What a prepared claim knows about the attempt before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EarlierAttempt {
    /// This attempt is the first one.
    NoAttempt,
    /// It failed for this cause.
    Failed(Cause),
}

/// The transport has no permission to write yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreparedClaim {
    pub(super) facts:   ClaimFacts,
    pub(super) earlier: EarlierAttempt,
}

/// A write is possible, and more receipt checks come. It is never submitted again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubmittingClaim {
    pub(super) facts: ClaimFacts,
    pub(super) sent:  Sent,
}

/// Why an attempt failed, why a receipt check gave no answer or why mail waits. It is one line of
/// at most `CAUSE_BYTES` bytes, and it has no text of a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Cause(String);

/// How the last receipt check of an uncertain claim ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "cause",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum LastCheck {
    /// Nothing stopped it. It found no proof, or it did not start.
    NoStop,
    Stopped(Cause),
}

/// The receipt checks ended with no proof. It is never submitted again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UncertainClaim {
    pub(super) facts:      ClaimFacts,
    pub(super) sent:       Sent,
    pub(super) last_check: LastCheck,
}

/// When the mail of a rejected attempt goes again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NextAttempt {
    At(Timestamp),
    /// No attempt remains.
    Never,
}

/// Proof exists that the recipient got nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RejectedClaim {
    pub(super) facts:        ClaimFacts,
    pub(super) next_attempt: NextAttempt,
    pub(super) cause:        Cause,
}

/// The recipient has the messages. Their receipts and the deletion of their files can be open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ConfirmedClaim {
    pub(super) facts: ClaimFacts,
}

/// A claim as its file has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ClaimRecord", into = "ClaimRecord")]
pub(super) enum StoredClaim {
    Prepared(PreparedClaim),
    Submitting(SubmittingClaim),
    Uncertain(UncertainClaim),
    Rejected(RejectedClaim),
    Confirmed(ConfirmedClaim),
    /// It has no message in the mailbox.
    Direct(Box<DirectClaim>),
}

/// What the file of a claim has.
#[derive(Debug)]
pub(super) enum ClaimContent {
    /// The content gives no claim, also after a later read.
    Damaged,
    Readable(Box<StoredClaim>),
}

/// Why a claim was not read or not changed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ClaimError {
    #[error("claim {0} cannot be read")]
    Record(DeliveryId, #[source] RecordError),
    #[error("the file has claim {found}, not claim {expected}")]
    OtherClaim {
        expected: DeliveryId,
        found:    DeliveryId,
    },
    #[error("the claims of the mailbox cannot be listed")]
    List(#[source] IoError),
    #[error("this process does not own claim {0}")]
    NotOwner(DeliveryId),
    #[error("claim {0} is not ready for this step")]
    NotReady(DeliveryId),
    #[error("message {0} does not wait for a delivery")]
    NotWaiting(MessageId),
    #[error("the owner of a claim is not known")]
    Process(#[from] ProcessError),
    #[error("the claim has no JSON form in its limits")]
    Form(#[from] JsonError),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// The file form of a claim.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRecord {
    delivery:        DeliveryId,
    state:           StateRecord,
    messages:        Vec<MessageId>,
    priority:        Priority,
    destination:     Destination,
    attempt:         NonZeroU32,
    owner:           ProcessIdentity,
    text_checksum:   Option<Checksum>,
    route:           Option<ProvenRoute>,
    submitted_at:    Option<Timestamp>,
    checks_done:     usize,
    read_bytes_left: Option<u64>,
    /// The time of the next attempt. It is absent when no attempt remains.
    retry_at:        Option<Timestamp>,
    /// A rejected claim has the cause of its attempt, and a prepared retry the cause of the
    /// attempt before it.
    cause:           Option<Cause>,
    /// Only an uncertain claim has it.
    last_check:      Option<LastCheck>,
    /// Only a direct claim has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct:          Option<DirectFacts>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StateRecord {
    Prepared,
    Submitting,
    Uncertain,
    Rejected,
    Confirmed,
    Direct,
}

/// The state of the claim and its other fields do not agree.
#[derive(Debug, thiserror::Error)]
#[error("claim {0} has a state that does not agree with its fields")]
struct ClaimFormError(DeliveryId);

impl Cause {
    /// Keeps the start of the text of `cause`. The caller gives no text that quotes a message.
    pub(super) fn new(cause: impl Display) -> Self {
        let mut text = outcome::one_line(&cause.to_string());
        text.truncate(text.floor_char_boundary(CAUSE_BYTES));
        Self(text)
    }
}

impl Sent {
    /// The agent family of the route.
    pub(super) const fn family(&self) -> Family {
        match self.route {
            ProvenRoute::Claude(_) => Family::Claude,
            ProvenRoute::Codex(_) => Family::Codex,
        }
    }
}

impl Display for Cause {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl PreparedClaim {
    /// Stores that a write is possible. The transport can write only after this call.
    /// The caller compared the claim with its file under `lock`.
    pub(super) fn begin_submission(
        self,
        lock: &MailboxLock,
        sent: Sent,
    ) -> Result<SubmittingClaim, ClaimError> {
        let claim = SubmittingClaim {
            facts: self.facts,
            sent,
        };
        StoredClaim::from(claim.clone()).save(lock)?;
        Ok(claim)
    }

    /// Refuses a claim that changed, or that another process made.
    pub(super) fn require_owner(
        &self,
        mailbox: &Mailbox,
        budget: &mut Budget,
    ) -> Result<(), ClaimError> {
        let delivery = self.facts.delivery;
        let stored = StoredClaim::read(mailbox, delivery, budget)?;
        if stored != Self::clone(self).into()
            || self.facts.owner != ProcessIdentity::current(budget)?
        {
            return Err(ClaimError::NotOwner(delivery));
        }
        Ok(())
    }
}

impl RejectedClaim {
    /// The next attempt of the same delivery, which this process makes.
    pub(super) fn retry(self, destination: Destination, owner: ProcessIdentity) -> PreparedClaim {
        PreparedClaim {
            facts:   ClaimFacts {
                destination,
                attempt: self.facts.attempt.saturating_add(1),
                owner,
                ..self.facts
            },
            earlier: EarlierAttempt::Failed(self.cause),
        }
    }
}

impl StoredClaim {
    pub(super) const fn facts(&self) -> &ClaimFacts {
        match self {
            Self::Prepared(PreparedClaim { facts, .. })
            | Self::Submitting(SubmittingClaim { facts, .. })
            | Self::Uncertain(UncertainClaim { facts, .. })
            | Self::Rejected(RejectedClaim { facts, .. })
            | Self::Confirmed(ConfirmedClaim { facts }) => facts,
            Self::Direct(claim) => &claim.facts,
        }
    }

    pub(super) fn save(&self, lock: &MailboxLock) -> Result<(), ClaimError> {
        let json = record::to_bytes(self, CLAIM_LIMITS)?;
        Ok(durable::replace(
            lock,
            &file_name(self.facts().delivery),
            &json,
        )?)
    }

    pub(super) fn read(
        mailbox: &Mailbox,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<Self, ClaimError> {
        let path = mailbox.folder.join(file_name(delivery));
        let claim: Self = record::read(&path, CLAIM_LIMITS, budget)
            .map_err(|error| ClaimError::Record(delivery, error))?;
        let found = claim.facts().delivery;
        if found != delivery {
            return Err(ClaimError::OtherClaim {
                expected: delivery,
                found,
            });
        }
        Ok(claim)
    }

    /// Reads a claim that other work must not wait for. Damaged content is no error. An error of
    /// the system stays an error. Each claim has an allowance of its own, so the number of claims
    /// cannot stop the work of a pass.
    pub(super) fn read_content(
        mailbox: &Mailbox,
        delivery: DeliveryId,
        deadline: Deadline,
    ) -> Result<ClaimContent, ClaimError> {
        let mut budget = Budget {
            // The read needs one more byte to find the end of the file.
            reads: ReadAllowance::new(CLAIM_LIMITS.bytes as u64 + 1),
            deadline,
        };
        match Self::read(mailbox, delivery, &mut budget) {
            Ok(claim) => Ok(ClaimContent::Readable(Box::new(claim))),
            Err(ClaimError::OtherClaim { .. }) => Ok(ClaimContent::Damaged),
            Err(ClaimError::Record(_, error)) if error.is_damaged() => Ok(ClaimContent::Damaged),
            Err(error) => Err(error),
        }
    }
}

impl From<NextAttempt> for Option<Timestamp> {
    fn from(next_attempt: NextAttempt) -> Self {
        match next_attempt {
            NextAttempt::At(at) => Some(at),
            NextAttempt::Never => None,
        }
    }
}

impl From<Option<Timestamp>> for NextAttempt {
    fn from(retry_at: Option<Timestamp>) -> Self { retry_at.map_or(Self::Never, Self::At) }
}

impl From<PreparedClaim> for StoredClaim {
    fn from(claim: PreparedClaim) -> Self { Self::Prepared(claim) }
}

impl From<SubmittingClaim> for StoredClaim {
    fn from(claim: SubmittingClaim) -> Self { Self::Submitting(claim) }
}

impl From<UncertainClaim> for StoredClaim {
    fn from(claim: UncertainClaim) -> Self { Self::Uncertain(claim) }
}

impl From<RejectedClaim> for StoredClaim {
    fn from(claim: RejectedClaim) -> Self { Self::Rejected(claim) }
}

impl From<ConfirmedClaim> for StoredClaim {
    fn from(claim: ConfirmedClaim) -> Self { Self::Confirmed(claim) }
}

impl From<DirectClaim> for StoredClaim {
    fn from(claim: DirectClaim) -> Self { Self::Direct(Box::new(claim)) }
}

impl From<StoredClaim> for ClaimRecord {
    fn from(claim: StoredClaim) -> Self {
        let mut retry_at = None;
        let mut cause = None;
        let mut last_check = None;
        let mut direct = None;
        let (state, facts, sent) = match claim {
            StoredClaim::Prepared(claim) => {
                cause = match claim.earlier {
                    EarlierAttempt::NoAttempt => None,
                    EarlierAttempt::Failed(cause) => Some(cause),
                };
                (StateRecord::Prepared, claim.facts, None)
            },
            StoredClaim::Submitting(claim) => {
                (StateRecord::Submitting, claim.facts, Some(claim.sent))
            },
            StoredClaim::Uncertain(claim) => {
                last_check = Some(claim.last_check);
                (StateRecord::Uncertain, claim.facts, Some(claim.sent))
            },
            StoredClaim::Rejected(claim) => {
                retry_at = claim.next_attempt.into();
                cause = Some(claim.cause);
                (StateRecord::Rejected, claim.facts, None)
            },
            StoredClaim::Confirmed(claim) => (StateRecord::Confirmed, claim.facts, None),
            StoredClaim::Direct(claim) => {
                direct = Some(claim.direct);
                (StateRecord::Direct, claim.facts, Some(claim.sent))
            },
        };
        let mut record = Self {
            delivery: facts.delivery,
            state,
            messages: facts.messages,
            priority: facts.priority,
            destination: facts.destination,
            attempt: facts.attempt,
            owner: facts.owner,
            text_checksum: None,
            route: None,
            submitted_at: None,
            checks_done: 0,
            read_bytes_left: None,
            retry_at,
            cause,
            last_check,
            direct,
        };
        if let Some(sent) = sent {
            record.text_checksum = Some(sent.text_checksum);
            record.route = Some(sent.route);
            record.submitted_at = Some(sent.submitted_at);
            record.checks_done = sent.checks_done;
            record.read_bytes_left = Some(sent.read_bytes_left);
        }
        record
    }
}

impl TryFrom<ClaimRecord> for StoredClaim {
    type Error = ClaimFormError;

    fn try_from(record: ClaimRecord) -> Result<Self, Self::Error> {
        let delivery = record.delivery;
        if record.messages.is_empty() {
            return Err(ClaimFormError(delivery));
        }
        let facts = ClaimFacts {
            delivery,
            messages: record.messages,
            priority: record.priority,
            destination: record.destination,
            attempt: record.attempt,
            owner: record.owner,
        };
        let sent = match (
            record.text_checksum,
            record.route,
            record.submitted_at,
            record.read_bytes_left,
        ) {
            (Some(text_checksum), Some(route), Some(submitted_at), Some(read_bytes_left)) => {
                Some(Sent {
                    text_checksum,
                    route,
                    submitted_at,
                    checks_done: record.checks_done,
                    read_bytes_left,
                })
            },
            (None, None, None, None) => None,
            _ => return Err(ClaimFormError(delivery)),
        };
        let ending = (record.retry_at, record.cause, record.last_check);
        if let Some(direct) = record.direct {
            return match (record.state, sent, ending) {
                (StateRecord::Direct, Some(sent), (None, None, None)) => Ok(DirectClaim {
                    facts,
                    sent,
                    direct,
                }
                .into()),
                _ => Err(ClaimFormError(delivery)),
            };
        }
        match (record.state, sent, ending) {
            (StateRecord::Prepared, None, (None, cause, None)) => {
                let earlier = if facts.attempt == NonZeroU32::MIN {
                    EarlierAttempt::NoAttempt
                } else {
                    // The file of a later attempt can have no cause.
                    let cause = cause.unwrap_or_else(|| Cause::new(RejectionReason::Stopped));
                    EarlierAttempt::Failed(cause)
                };
                Ok(PreparedClaim { facts, earlier }.into())
            },
            (StateRecord::Submitting, Some(sent), (None, None, None)) => {
                Ok(SubmittingClaim { facts, sent }.into())
            },
            (StateRecord::Uncertain, Some(sent), (None, None, Some(last_check))) => {
                Ok(UncertainClaim {
                    facts,
                    sent,
                    last_check,
                }
                .into())
            },
            (StateRecord::Rejected, None, (retry_at, Some(cause), None)) => Ok(RejectedClaim {
                facts,
                next_attempt: retry_at.into(),
                cause,
            }
            .into()),
            (StateRecord::Confirmed, None, (None, None, None)) => {
                Ok(ConfirmedClaim { facts }.into())
            },
            _ => Err(ClaimFormError(delivery)),
        }
    }
}

/// The deliveries that have a claim, in the order of their IDs.
pub(super) fn list(folder: &Path) -> Result<Vec<DeliveryId>, ClaimError> {
    let mut deliveries = Vec::new();
    for file in fs::read_dir(folder.join(DELIVERY_FOLDER)).map_err(ClaimError::List)? {
        let name = file.map_err(ClaimError::List)?.file_name();
        deliveries.extend(name.to_str().and_then(capacity::record_id::<DeliveryId>));
    }
    deliveries.sort_unstable();
    Ok(deliveries)
}

/// Removes the files of claims that ended.
pub(super) fn remove(lock: &MailboxLock, deliveries: &[DeliveryId]) -> Result<(), ClaimError> {
    let files: Vec<_> = deliveries.iter().copied().map(file_name).collect();
    durable::remove(lock, &files)?;
    Ok(())
}

/// The file of claim `delivery` in the folder of the mailbox.
pub(super) fn file_name(delivery: DeliveryId) -> String {
    format!("{DELIVERY_FOLDER}/{delivery}{RECORD_SUFFIX}")
}
