//! The claims of a mailbox. A claim is the durable record of one delivery, and it holds no body.

use std::fs;
use std::io::Error as IoError;
use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::Mailbox;
use super::constants::CLAIM_MESSAGE_BYTES;
use super::constants::CLAIM_MESSAGE_VALUES;
use super::constants::DELIVERY_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use super::schedule::Writer;
use crate::budget::Budget;
use crate::budget::RemainingBudget;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::process::ProcessError;
use crate::transport::Destination;
use crate::transport::ProvenRoute;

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
    pub(super) owner:       Writer,
}

/// The submission that can have reached the recipient.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Sent {
    pub(super) text_checksum: Checksum,
    pub(super) route:         ProvenRoute,
    pub(super) submitted_at:  Timestamp,
    pub(super) checks_done:   usize,
    /// What the later receipt checks can still use.
    pub(super) remaining:     RemainingBudget,
}

/// The transport has no permission to write yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PreparedClaim {
    pub(super) facts: ClaimFacts,
}

/// A write is possible, and more receipt checks come. It is never submitted again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubmittingClaim {
    pub(super) facts: ClaimFacts,
    pub(super) sent:  Sent,
}

/// The receipt checks ended with no proof. It is never submitted again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct UncertainClaim {
    pub(super) facts: ClaimFacts,
    pub(super) sent:  Sent,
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
    #[error("the claim has no JSON form")]
    Form(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// The file form of a claim.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRecord {
    delivery:      DeliveryId,
    state:         StateRecord,
    messages:      Vec<MessageId>,
    priority:      Priority,
    destination:   Destination,
    attempt:       NonZeroU32,
    owner:         Writer,
    text_checksum: Option<Checksum>,
    route:         Option<ProvenRoute>,
    submitted_at:  Option<Timestamp>,
    checks_done:   usize,
    remaining:     Option<RemainingBudget>,
    /// The time of the next attempt. It is absent when no attempt remains.
    retry_at:      Option<Timestamp>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StateRecord {
    Prepared,
    Submitting,
    Uncertain,
    Rejected,
    Confirmed,
}

/// The state of the claim and its other fields do not agree.
#[derive(Debug, thiserror::Error)]
#[error("claim {0} has a state that does not agree with its fields")]
struct ClaimFormError(DeliveryId);

impl PreparedClaim {
    /// Stores that a write is possible. The transport can write only after this call.
    pub(super) fn begin_submission(
        self,
        mailbox: &Mailbox,
        lock: &MailboxLock,
        sent: Sent,
        budget: &mut Budget,
    ) -> Result<SubmittingClaim, ClaimError> {
        self.require_owner(mailbox, budget)?;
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
        if stored != Self::clone(self).into() || self.facts.owner != Writer::current(budget)? {
            return Err(ClaimError::NotOwner(delivery));
        }
        Ok(())
    }
}

impl RejectedClaim {
    /// The next attempt of the same delivery, which this process makes.
    pub(super) fn retry(self, destination: Destination, owner: Writer) -> PreparedClaim {
        PreparedClaim {
            facts: ClaimFacts {
                destination,
                attempt: self.facts.attempt.saturating_add(1),
                owner,
                ..self.facts
            },
        }
    }
}

impl StoredClaim {
    pub(super) const fn facts(&self) -> &ClaimFacts {
        match self {
            Self::Prepared(PreparedClaim { facts })
            | Self::Submitting(SubmittingClaim { facts, .. })
            | Self::Uncertain(UncertainClaim { facts, .. })
            | Self::Rejected(RejectedClaim { facts, .. })
            | Self::Confirmed(ConfirmedClaim { facts }) => facts,
        }
    }

    pub(super) fn save(&self, lock: &MailboxLock) -> Result<(), ClaimError> {
        let path = path(lock.folder(), self.facts().delivery);
        Ok(durable::replace(lock, &path, &serde_json::to_vec(self)?)?)
    }

    pub(super) fn read(
        mailbox: &Mailbox,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<Self, ClaimError> {
        let limits =
            record::list_limits(mailbox.entries, CLAIM_MESSAGE_BYTES, CLAIM_MESSAGE_VALUES);
        let claim: Self = record::read(&path(&mailbox.folder, delivery), limits, budget)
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
    /// the system or of the budget stays an error.
    pub(super) fn read_content(
        mailbox: &Mailbox,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<ClaimContent, ClaimError> {
        match Self::read(mailbox, delivery, budget) {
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

impl From<StoredClaim> for ClaimRecord {
    fn from(claim: StoredClaim) -> Self {
        let (state, facts, sent, retry_at) = match claim {
            StoredClaim::Prepared(claim) => (StateRecord::Prepared, claim.facts, None, None),
            StoredClaim::Submitting(claim) => {
                (StateRecord::Submitting, claim.facts, Some(claim.sent), None)
            },
            StoredClaim::Uncertain(claim) => {
                (StateRecord::Uncertain, claim.facts, Some(claim.sent), None)
            },
            StoredClaim::Rejected(claim) => (
                StateRecord::Rejected,
                claim.facts,
                None,
                claim.next_attempt.into(),
            ),
            StoredClaim::Confirmed(claim) => (StateRecord::Confirmed, claim.facts, None, None),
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
            remaining: None,
            retry_at,
        };
        if let Some(sent) = sent {
            record.text_checksum = Some(sent.text_checksum);
            record.route = Some(sent.route);
            record.submitted_at = Some(sent.submitted_at);
            record.checks_done = sent.checks_done;
            record.remaining = Some(sent.remaining);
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
            record.remaining,
        ) {
            (Some(text_checksum), Some(route), Some(submitted_at), Some(remaining)) => Some(Sent {
                text_checksum,
                route,
                submitted_at,
                checks_done: record.checks_done,
                remaining,
            }),
            (None, None, None, None) => None,
            _ => return Err(ClaimFormError(delivery)),
        };
        match (record.state, sent, record.retry_at) {
            (StateRecord::Prepared, None, None) => Ok(PreparedClaim { facts }.into()),
            (StateRecord::Submitting, Some(sent), None) => {
                Ok(SubmittingClaim { facts, sent }.into())
            },
            (StateRecord::Uncertain, Some(sent), None) => Ok(UncertainClaim { facts, sent }.into()),
            (StateRecord::Rejected, None, retry_at) => Ok(RejectedClaim {
                facts,
                next_attempt: retry_at.into(),
            }
            .into()),
            (StateRecord::Confirmed, None, None) => Ok(ConfirmedClaim { facts }.into()),
            _ => Err(ClaimFormError(delivery)),
        }
    }
}

/// The deliveries that have a claim, in the order of their IDs.
pub(super) fn list(folder: &Path) -> Result<Vec<DeliveryId>, ClaimError> {
    let mut deliveries = Vec::new();
    for file in fs::read_dir(folder.join(DELIVERY_FOLDER)).map_err(ClaimError::List)? {
        let name = file.map_err(ClaimError::List)?.file_name();
        deliveries.extend(
            name.to_str()
                .and_then(|name| name.strip_suffix(RECORD_SUFFIX))
                .and_then(|id| DeliveryId::try_from(id).ok()),
        );
    }
    deliveries.sort_unstable();
    Ok(deliveries)
}

/// Removes the files of claims that ended.
pub(super) fn remove(lock: &MailboxLock, deliveries: &[DeliveryId]) -> Result<(), ClaimError> {
    let paths: Vec<_> = deliveries
        .iter()
        .map(|delivery| path(lock.folder(), *delivery))
        .collect();
    durable::remove(lock, &paths)?;
    Ok(())
}

fn path(folder: &Path, delivery: DeliveryId) -> PathBuf {
    folder
        .join(DELIVERY_FOLDER)
        .join(format!("{delivery}{RECORD_SUFFIX}"))
}
