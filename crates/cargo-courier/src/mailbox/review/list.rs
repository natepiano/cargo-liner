//! The list of the mail that needs its owner. It reads no text of a message and changes no file.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use super::MessageList;
use super::ReviewError;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::claim;
use crate::mailbox::claim::Cause;
use crate::mailbox::claim::ClaimContent;
use crate::mailbox::claim::LastCheck;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::RejectedClaim;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::claim::UncertainClaim;
use crate::mailbox::damaged;
use crate::mailbox::damaged::KeptItem;
use crate::mailbox::index::Index;
use crate::mailbox::schedule::Schedule;
use crate::wake::repair;
use crate::wake::repair::OpenRequest;

/// The mail and the wake of one mailbox that need its owner. The text has one line for each item.
pub(super) struct Review {
    claims:  Vec<ReviewedClaim>,
    /// The items that gave no message.
    items:   Vec<KeptItem>,
    request: OpenRequest,
    /// The number of messages that no delivery has.
    waiting: usize,
}

/// A claim that no pass continues.
struct ReviewedClaim {
    delivery: DeliveryId,
    messages: Vec<MessageId>,
    end:      ClaimEnd,
}

/// Why no pass continues a claim.
enum ClaimEnd {
    /// The content of its file gives no claim, so its messages come from the index.
    Damaged,
    Failed(Cause),
    Uncertain(LastCheck),
}

impl Review {
    /// Reads the repair request, and then the mailbox with its lock. The versions of the index and
    /// of the schedule can differ, because a change that stopped also needs a review.
    pub(super) fn read(
        mailbox: &Mailbox,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Self, ReviewError> {
        let request =
            repair::open_request(&mailbox.id, settings, budget).map_err(ReviewError::Request)?;
        let lock = mailbox.lock(budget)?;
        let folder = lock.folder();
        let schedule = Schedule::read(folder, budget)?;
        let index = Index::read(folder, budget).map_err(MailboxError::Index)?;
        let mut claims = Vec::new();
        for delivery in claim::list(folder)? {
            let content = StoredClaim::read_content(mailbox, delivery, budget.deadline)?;
            claims.extend(ReviewedClaim::new(delivery, content, &index));
        }
        Ok(Self {
            claims,
            items: damaged::items(folder, &schedule)?,
            request,
            waiting: index.unclaimed(Priority::Routine).count()
                + index.unclaimed(Priority::Urgent).count(),
        })
    }
}

impl ReviewedClaim {
    /// Gives nothing for a claim that a pass continues. The sender of a direct message gets the
    /// notice about it.
    fn new(delivery: DeliveryId, content: ClaimContent, index: &Index) -> Option<Self> {
        let (messages, end) = match content {
            ClaimContent::Damaged => (
                index.claimed(delivery).map(|entry| entry.id).collect(),
                ClaimEnd::Damaged,
            ),
            ClaimContent::Readable(claim) => match *claim {
                StoredClaim::Rejected(RejectedClaim {
                    facts,
                    next_attempt: NextAttempt::Never,
                    cause,
                }) => (facts.messages, ClaimEnd::Failed(cause)),
                StoredClaim::Uncertain(UncertainClaim {
                    facts, last_check, ..
                }) => (facts.messages, ClaimEnd::Uncertain(last_check)),
                StoredClaim::Prepared(_)
                | StoredClaim::Submitting(_)
                | StoredClaim::Rejected(_)
                | StoredClaim::Confirmed(_)
                | StoredClaim::Direct(_) => return None,
            },
        };
        Some(Self {
            delivery,
            messages,
            end,
        })
    }
}

impl Display for Review {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        for claim in &self.claims {
            writeln!(formatter, "{claim}")?;
        }
        for KeptItem {
            message,
            path,
            bytes,
        } in &self.items
        {
            let path = path.display();
            writeln!(formatter, "damaged {message}: {bytes} bytes in {path}")?;
        }
        match &self.request {
            OpenRequest::Absent => {},
            OpenRequest::Damaged => writeln!(formatter, "repair: the request is damaged")?,
            OpenRequest::Open { error } => writeln!(formatter, "repair: {error}")?,
        }
        write!(formatter, "waiting: {}", self.waiting)
    }
}

impl Display for ReviewedClaim {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let Self {
            delivery,
            messages,
            end,
        } = self;
        let state = match end {
            ClaimEnd::Damaged => "damaged",
            ClaimEnd::Failed(_) => "failed",
            ClaimEnd::Uncertain(_) => "uncertain",
        };
        let messages = MessageList(messages);
        write!(formatter, "{state} {delivery}: {messages}")?;
        match end {
            ClaimEnd::Damaged => Ok(()),
            ClaimEnd::Failed(cause) => write!(formatter, "; {cause}"),
            ClaimEnd::Uncertain(LastCheck::NoStop) => {
                formatter.write_str("; no receipt check found proof")
            },
            ClaimEnd::Uncertain(LastCheck::Stopped(cause)) => {
                write!(formatter, "; the last check stopped: {cause}")
            },
        }
    }
}
