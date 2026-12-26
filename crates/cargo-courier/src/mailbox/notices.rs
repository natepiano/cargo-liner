//! The open notices of a mailbox and the facts that their texts name.
//!
//! The sender of the notices stores them in other mailboxes, so it holds no lock then. It lists the
//! notices, reads the facts of each one and stores its sent parts in separate changes.

use std::num::NonZeroU32;
use std::path::PathBuf;

use super::MailboxError;
use super::claim;
use super::claim::ClaimContent;
use super::claim::ClaimError;
use super::claim::LastCheck;
use super::claim::RejectedClaim;
use super::claim::StoredClaim;
use super::claim::UncertainClaim;
use super::constants::NOTICE_MESSAGES;
use super::damaged;
use super::index::EntryState;
use super::index::IndexEntry;
use super::pending;
use super::receipts;
use super::record::RecordError;
use super::schedule;
use super::schedule::DeliveryCondition;
use super::schedule::DeliveryNoticeState;
use super::schedule::MailboxCondition;
use super::schedule::Notice;
use super::schedule::NoticeCondition;
use super::schedule::RequestedNotice;
use super::schedule::Usage;
use super::settlement::Books;
use crate::budget::Budget;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::SenderKey;
use crate::message::Timestamp;

/// A notice with a part that is not sent. A condition that ended and started again has another
/// start, so it is another notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OpenNotice {
    condition:        NoticeCondition,
    /// The start of the condition.
    pub(crate) since: Timestamp,
}

impl From<&RequestedNotice> for OpenNotice {
    fn from(notice: &RequestedNotice) -> Self {
        Self {
            condition: notice.condition(),
            since:     notice.since(),
        }
    }
}

/// What the text of a notice names.
#[derive(Debug)]
pub(crate) enum NoticeFacts {
    Delivery(DeliveryFacts),
    /// The claim gives no content, and no message of the mailbox belongs to it.
    DamagedClaim {
        delivery: DeliveryId,
        /// The present place of the claim.
        path:     PathBuf,
    },
    /// The file of the message gave no message.
    Damaged {
        message: MessageId,
        item:    DamagedItem,
    },
    /// The routine mailbox has no room.
    Full(Usage),
    /// A pass used its processor time, and no work moved.
    Stalled,
    /// The path of the receipt page.
    DamagedReceiptPage(PathBuf),
}

/// A delivery that ended with no confirmed receipt.
#[derive(Debug)]
pub(crate) struct DeliveryFacts {
    pub(crate) delivery: DeliveryId,
    pub(crate) end:      DeliveryEnd,
    /// The parts of the notice that were sent.
    pub(crate) state:    DeliveryNoticeState,
    pub(crate) mail:     Vec<NoticedMail>,
}

/// How a delivery ended.
#[derive(Debug)]
pub(crate) enum DeliveryEnd {
    Failed {
        tries: NonZeroU32,
        cause: String,
    },
    /// The delivery failed, and the file with its tries and its cause cannot be read.
    FailedUnread,
    Uncertain,
    /// The result is uncertain, because the last check stopped for this cause.
    Stopped(String),
}

impl DeliveryEnd {
    /// The word for each end that gets the same notice.
    pub(crate) const fn word(&self) -> &'static str {
        match self {
            Self::Failed { .. } | Self::FailedUnread => "failed",
            Self::Uncertain | Self::Stopped(_) => "uncertain",
        }
    }
}

/// Where the item of a damaged message is now.
#[derive(Debug)]
pub(crate) enum DamagedItem {
    Kept(PathBuf),
    Absent,
}

/// One message that a notice names. It holds no text of the message.
#[derive(Debug)]
pub(crate) struct NoticedMail {
    pub(crate) id:     MessageId,
    pub(crate) origin: MailOrigin,
}

#[derive(Debug)]
pub(crate) enum MailOrigin {
    Known {
        sender:      Sender,
        /// The recipient address as the sender wrote it.
        to:          String,
        /// Absent when a reply cannot reach the sender.
        reply_route: Option<ReplyRoute>,
    },
    /// The file of the message cannot be read, so only the index names the sender.
    Unread(SenderKey),
}

impl Books<'_> {
    /// Whether the time of the notices about the conditions came.
    pub(crate) fn condition_notices_are_due(&self) -> bool {
        self.schedule
            .notice_due()
            .is_some_and(|at| at <= self.terms.now)
    }

    /// The open notices when their time came.
    pub(crate) fn due_notices(&self) -> Vec<OpenNotice> {
        if self.condition_notices_are_due() {
            self.schedule.open_notices().map(OpenNotice::from).collect()
        } else {
            Vec::new()
        }
    }

    /// What the text of `notice` names, or `None` when its condition ended. A damaged claim that no
    /// message belongs to first moves to `damaged/`.
    pub(crate) fn notice_facts(
        &self,
        notice: OpenNotice,
        budget: &mut Budget,
    ) -> Result<Option<NoticeFacts>, MailboxError> {
        let Some(stored) = self
            .schedule
            .open_notices()
            .find(|open| OpenNotice::from(*open) == notice)
        else {
            return Ok(None);
        };
        let folder = &self.mailbox.folder;
        Ok(Some(match stored {
            RequestedNotice::Delivery(stored) => {
                let delivery = stored.condition.delivery();
                let claim = self.claim_content(delivery, budget)?;
                // The index names the mail of each delivery, but no message of direct mail.
                if matches!(stored.condition, DeliveryCondition::Uncertain { .. })
                    && matches!(claim, ClaimContent::Damaged)
                    && self.claimed(delivery).next().is_none()
                {
                    return Ok(Some(NoticeFacts::DamagedClaim {
                        delivery,
                        path: damaged::keep_claim(self.lock, delivery)?,
                    }));
                }
                NoticeFacts::Delivery(DeliveryFacts {
                    delivery,
                    end: delivery_end(stored.condition, claim),
                    state: stored.state.clone(),
                    mail: self
                        .claimed(delivery)
                        .map(|entry| self.noticed_mail(entry, budget))
                        .collect::<Result<_, _>>()?,
                })
            },
            RequestedNotice::Mailbox(stored) => match stored.condition {
                MailboxCondition::Damaged { message, place } => NoticeFacts::Damaged {
                    message,
                    item: place
                        .item(folder, message)?
                        .map_or(DamagedItem::Absent, DamagedItem::Kept),
                },
                MailboxCondition::Full => NoticeFacts::Full(self.schedule.counts.routine),
                MailboxCondition::Stalled => NoticeFacts::Stalled,
                MailboxCondition::DamagedReceiptPage { page, priority } => {
                    NoticeFacts::DamagedReceiptPage(
                        folder.join(receipts::file_name(page, priority)),
                    )
                },
            },
        }))
    }

    /// The content of the claim `delivery`. An absent file gives no content, as a damaged one.
    fn claim_content(
        &self,
        delivery: DeliveryId,
        budget: &Budget,
    ) -> Result<ClaimContent, MailboxError> {
        match StoredClaim::read_content(self.mailbox, delivery, budget.deadline) {
            Err(ClaimError::Record(_, RecordError::Missing)) => Ok(ClaimContent::Damaged),
            claim => Ok(claim?),
        }
    }

    /// Reads who sent the message of `entry`. An absent or damaged file is no error.
    fn noticed_mail(
        &self,
        entry: &IndexEntry,
        budget: &mut Budget,
    ) -> Result<NoticedMail, MailboxError> {
        let origin = match pending::read(&self.mailbox.folder, entry.id, budget) {
            Err(error) if error.is_lost() => MailOrigin::Unread(entry.sender.clone()),
            message => {
                let message = message?;
                MailOrigin::Known {
                    sender:      message.from,
                    to:          message.to,
                    reply_route: message.reply_route,
                }
            },
        };
        Ok(NoticedMail {
            id: entry.id,
            origin,
        })
    }

    /// The messages that `delivery` has.
    fn claimed(&self, delivery: DeliveryId) -> impl Iterator<Item = &IndexEntry> {
        self.index
            .entries
            .iter()
            .filter(move |entry| entry.state == EntryState::Claimed(delivery))
    }

    /// Asks for the notice about `condition`. No notice follows the notices of the
    /// delivery service, so a delivery with only these gets none. The messages do not wait for the
    /// recipient after this, so other mail of the same sender then shows that the sender knows
    /// about the delay.
    pub(super) fn request_delivery_notice(&mut self, condition: DeliveryCondition) {
        let delivery = condition.delivery();
        let service = SenderKey::from(&Sender::delivery_service());
        let messages: Vec<_> = self.claimed(delivery).map(|entry| entry.id).collect();
        let only_notices =
            !messages.is_empty() && self.claimed(delivery).all(|entry| entry.sender == service);
        self.leave_markers(delivery, &messages);
        if only_notices {
            self.schedule.add_sent_notice(condition, self.terms.now);
        } else {
            self.schedule.request_notice(condition, self.terms.now);
        }
    }

    /// Lets other mail of the same senders show that they know about the delay, in the place of the
    /// `messages` of `delivery`, which wait no more.
    pub(super) fn leave_markers(&mut self, delivery: DeliveryId, messages: &[MessageId]) {
        let marked: Vec<_> = self
            .schedule
            .told_messages()
            .filter(|told| messages.contains(told))
            .collect();
        for message in marked {
            let other = self
                .index
                .find(message)
                .and_then(|entry| self.other_mail(&entry.sender, delivery));
            self.schedule.move_marker(message, other);
        }
    }

    /// A message of `sender` that can still go and that `ended` does not have.
    fn other_mail(&self, sender: &SenderKey, ended: DeliveryId) -> Option<MessageId> {
        self.index
            .entries
            .iter()
            .find(|entry| {
                entry.sender == *sender
                    && match entry.state {
                        EntryState::Pending => true,
                        EntryState::Claimed(delivery) => {
                            delivery != ended
                                && !self
                                    .schedule
                                    .has_notice(DeliveryCondition::Failed { delivery })
                                && !self
                                    .schedule
                                    .has_notice(DeliveryCondition::Uncertain { delivery })
                        },
                    }
            })
            .map(|entry| entry.id)
    }

    /// Stores which parts of `notice` about a delivery were sent. A condition that ended has no
    /// notice.
    pub(crate) fn set_delivery_notice_state(
        &mut self,
        notice: OpenNotice,
        state: DeliveryNoticeState,
    ) {
        if let Some(RequestedNotice::Delivery(stored)) = self.stored_notice(notice) {
            stored.state = state;
        }
        self.schedule.end_notice_deadline();
    }

    /// Stores that `notice` was sent. A condition that ended has no notice.
    pub(crate) fn mark_notice_sent(&mut self, notice: OpenNotice) {
        if let Some(stored) = self.stored_notice(notice) {
            stored.mark_sent();
        }
        self.schedule.end_notice_deadline();
    }

    /// Ends `notice` about the damaged claim `delivery` after its alert. A claim that stays in
    /// `delivery/` keeps the sent notice, so no later pass sends the alert again.
    pub(crate) fn end_damaged_claim(
        &mut self,
        notice: OpenNotice,
        delivery: DeliveryId,
    ) -> Result<(), MailboxError> {
        if damaged::is_present(&self.mailbox.folder.join(claim::file_name(delivery)))? {
            self.mark_notice_sent(notice);
        } else {
            self.schedule
                .clear_notice(DeliveryCondition::Uncertain { delivery });
            schedule::keep_earliest(&mut self.schedule.deadlines.cleanup, self.terms.now);
        }
        Ok(())
    }

    fn stored_notice(&mut self, notice: OpenNotice) -> Option<&mut RequestedNotice> {
        self.schedule
            .notices
            .iter_mut()
            .find_map(|stored| match stored {
                Notice::Requested(stored) if OpenNotice::from(&*stored) == notice => Some(stored),
                _ => None,
            })
    }

    /// Puts the notices `failed` after the others, so the next pass tries the others first.
    pub(crate) fn move_last(&mut self, failed: &[OpenNotice]) {
        self.schedule.notices.sort_by_key(|notice| match notice {
            Notice::Requested(notice) => failed.contains(&OpenNotice::from(notice)),
            Notice::SenderTold(_) => false,
        });
    }

    /// Makes the notices that are still open wait for the repair interval.
    pub(crate) fn postpone_notices(&mut self) {
        if self.schedule.open_notices().next().is_some() {
            self.schedule.deadlines.notice = Some(self.repair_time());
        }
    }

    /// Asks for one notice about a pass that used its processor time while no work moved.
    pub(crate) fn request_stall_notice(&mut self) {
        self.schedule
            .request_notice(MailboxCondition::Stalled, self.terms.now);
    }

    /// Ends the stall after a pass that did all of its due work.
    pub(crate) fn end_stall(&mut self) { self.schedule.clear_notice(MailboxCondition::Stalled); }

    /// Reads who sent the first ones of `messages`, as many as a notice names. A message that left
    /// the mailbox is not in the answer.
    pub(crate) fn first_mail(
        &self,
        messages: &[MessageId],
        budget: &mut Budget,
    ) -> Result<Vec<NoticedMail>, MailboxError> {
        messages
            .iter()
            .filter_map(|id| self.index.find(*id))
            .take(NOTICE_MESSAGES)
            .map(|entry| self.noticed_mail(entry, budget))
            .collect()
    }
}

/// The end that the content `claim` shows. A claim that cannot be read shows only what `condition`
/// says.
fn delivery_end(condition: DeliveryCondition, claim: ClaimContent) -> DeliveryEnd {
    let ClaimContent::Readable(claim) = claim else {
        return match condition {
            DeliveryCondition::Failed { .. } => DeliveryEnd::FailedUnread,
            DeliveryCondition::Uncertain { .. } => DeliveryEnd::Uncertain,
        };
    };
    match *claim {
        StoredClaim::Rejected(RejectedClaim { facts, cause, .. }) => DeliveryEnd::Failed {
            tries: facts.attempt,
            cause: cause.to_string(),
        },
        StoredClaim::Uncertain(UncertainClaim {
            last_check: LastCheck::Stopped(cause),
            ..
        }) => DeliveryEnd::Stopped(cause.to_string()),
        _ => DeliveryEnd::Uncertain,
    }
}
