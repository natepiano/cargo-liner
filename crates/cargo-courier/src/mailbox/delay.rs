//! The delay of due mail that something keeps, and the senders that must learn it.
//!
//! Only a pass changes `MailDelay`. It uses the `DeliveryEvidence` of its deliveries and the
//! `SeenRecipient` that it found. An attempt of another process leaves its result to the next pass.

use super::claim::Cause;
use super::constants::DELAY_NOTICE;
use super::constants::NO_TIME_CAUSE;
use super::constants::SEND_LIMIT_CAUSE;
use super::delivery::Delivered;
use super::delivery::DeliveryError;
use super::index::EntryState;
use super::index::IndexEntry;
use super::schedule::MailDelay;
use super::settlement::AttemptKind;
use super::settlement::Books;
use super::settlement::ClaimTime;
use super::settlement::ClaimWork;
use super::support;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Sender;
use crate::message::SenderKey;
use crate::message::Timestamp;
use crate::transport::RouteError;
use crate::wake::slots::SlotError;

/// The due mail of one sender that must learn about the delay.
#[derive(Debug)]
pub(crate) struct DelayedMail {
    /// The start of the delay.
    pub(crate) since:    Timestamp,
    /// What keeps the mail.
    pub(crate) cause:    String,
    pub(crate) messages: Vec<MessageId>,
}

/// What a pass saw of the recipient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SeenRecipient {
    /// The staff record names a conversation. Only a delivery shows whether it is live.
    Listed,
    /// The recipient has no staff row or no conversation.
    Missing,
    /// A hold or the settings keep the mail, so nobody expects its delivery.
    Excused,
}

/// What the deliveries of one pass showed about the mail that still waits.
#[derive(Debug, Default)]
pub(crate) enum DeliveryEvidence {
    /// No delivery showed anything.
    #[default]
    Nothing,
    /// An attempt had the proof of its route, and nothing kept other mail that the pass tried.
    Reached,
    /// This first cause kept mail.
    Kept(String),
}

impl DeliveryEvidence {
    /// Adds the result of one delivery.
    pub(crate) fn add(&mut self, delivered: &Result<Delivered, DeliveryError>) {
        const REFUSED: &str = "the recipient refused a message";
        let cause = match delivered {
            Ok(Delivered::RouteRefused(refusal)) => support::text_with_causes(refusal),
            Ok(Delivered::Rejected(retry)) if retry.pause_end().is_some() => REFUSED.to_owned(),
            Err(DeliveryError::AfterRefusal(_)) => REFUSED.to_owned(),
            Ok(Delivered::Paused(_)) => "the recipient refused an earlier message".to_owned(),
            Ok(Delivered::SlotBusy) => SlotError::Busy.to_string(),
            Ok(Delivered::Later(_)) => SEND_LIMIT_CAUSE.to_owned(),
            Err(error) if !error.is_done_elsewhere() => support::text_with_causes(error),
            Ok(
                Delivered::Confirmed
                | Delivered::ConfirmedOpen
                | Delivered::Submitted
                | Delivered::Uncertain
                | Delivered::Rejected(_),
            ) => {
                if matches!(self, Self::Nothing) {
                    *self = Self::Reached;
                }
                return;
            },
            Ok(Delivered::Postponed | Delivered::Lost) | Err(_) => return,
        };
        self.keep(cause);
    }

    /// Adds mail that a pass with no processor time left did not try.
    pub(crate) fn add_untried(&mut self) { self.keep(NO_TIME_CAUSE.to_owned()); }

    fn keep(&mut self, cause: String) {
        if !matches!(self, Self::Kept(_)) {
            *self = Self::Kept(cause);
        }
    }
}

/// What a pass did with the mail of its mailbox.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PassMail<'a> {
    pub(crate) evidence:           &'a DeliveryEvidence,
    /// The times of the claims at the start of the pass.
    pub(crate) claims_before:      &'a [ClaimTime],
    /// The priorities of the due mail that the pass did not try.
    pub(crate) untried_priorities: &'a [Priority],
}

impl Books<'_> {
    /// Notes what a pass learned about the mail that waits, whose claims have `claim_times` now.
    /// Only mail that waits has a delay. Kept mail that the pass did not try keeps an earlier
    /// delay.
    pub(crate) fn record_delay(
        &mut self,
        seen: SeenRecipient,
        mail: PassMail<'_>,
        claim_times: &[ClaimTime],
    ) {
        if seen == SeenRecipient::Excused || self.waiting(claim_times).next().is_none() {
            self.schedule.end_delay();
            return;
        }
        let cause = match (mail.evidence, seen) {
            (DeliveryEvidence::Kept(cause), _) => Cause::new(cause),
            _ if self.terms.refusal_pause(&self.schedule).is_some()
                && self
                    .waiting(claim_times)
                    .any(|entry| self.due_time(entry) <= self.terms.now) =>
            {
                Cause::new("the recipient refused an earlier message")
            },
            (_, SeenRecipient::Missing) => Cause::new(RouteError::NotLive),
            (DeliveryEvidence::Reached, _) => {
                if !self.has_untried_mail(mail, claim_times) {
                    self.schedule.end_delay();
                }
                return;
            },
            (DeliveryEvidence::Nothing, _) => return,
        };
        self.schedule.note_delay(cause, self.terms.now);
    }

    /// Whether mail waits that a pass did not try and that something can keep. New mail that is not
    /// due does not count, because nothing kept it. A try gives another time to a retry.
    fn has_untried_mail(&self, mail: PassMail<'_>, claim_times: &[ClaimTime]) -> bool {
        self.waiting(claim_times).any(|entry| match entry.state {
            EntryState::Pending => mail.untried_priorities.contains(&entry.priority),
            EntryState::Claimed(delivery) => claim_times
                .iter()
                .any(|claim| claim.delivery == delivery && mail.claims_before.contains(claim)),
        })
    }

    /// The mail that waits for a submission, also after an earlier one.
    fn waiting(&self, claim_times: &[ClaimTime]) -> impl Iterator<Item = &IndexEntry> {
        self.index
            .entries
            .iter()
            .filter(move |entry| match entry.state {
                EntryState::Pending => true,
                EntryState::Claimed(delivery) => claim_times.iter().any(|claim| {
                    claim.delivery == delivery
                        && matches!(claim.work, ClaimWork::Retry(_) | ClaimWork::Attempt)
                }),
            })
    }

    /// The due mail of each sender that must learn that the mail waits for `DELAY_NOTICE`. A sender
    /// learns it one time while the delay continues, also when the cause changes.
    pub(crate) fn delayed_mail(&self, claim_times: &[ClaimTime]) -> Vec<DelayedMail> {
        let MailDelay::Delayed { since, cause } = &self.schedule.delay else {
            return Vec::new();
        };
        let mut told = vec![SenderKey::from(&Sender::delivery_service())];
        told.extend(
            self.schedule
                .told_messages()
                .filter_map(|message| self.index.find(message))
                .map(|entry| entry.sender.clone()),
        );
        let mut senders: Vec<(&SenderKey, Vec<MessageId>)> = Vec::new();
        for entry in self.waiting(claim_times) {
            let is_late = self.due_time(entry).max(*since).plus(DELAY_NOTICE) <= self.terms.now;
            if !is_late || told.contains(&entry.sender) {
                continue;
            }
            match senders.iter_mut().find(|(key, _)| **key == entry.sender) {
                Some((_, messages)) => messages.push(entry.id),
                None => senders.push((&entry.sender, vec![entry.id])),
            }
        }
        senders
            .into_iter()
            .map(|(_, messages)| DelayedMail {
                since: *since,
                cause: cause.to_string(),
                messages,
            })
            .collect()
    }

    /// The time when the message of `entry` can go, by the rule of the delivery. The message was
    /// never due before it came.
    fn due_time(&self, entry: &IndexEntry) -> Timestamp {
        let attempt_kind = match entry.state {
            EntryState::Pending => AttemptKind::First,
            EntryState::Claimed(_) => AttemptKind::Later,
        };
        let due = match entry.priority {
            Priority::Routine => self.schedule.routine_due(attempt_kind, self.terms.quiet),
            Priority::Urgent => None,
        };
        due.map_or(entry.sent_at, |due| due.max(entry.sent_at))
    }

    /// Notes that the sender of `message` knows about the delay that began at `told_since`. Nothing
    /// changes when the delay ended, or when a later one began. A clock that went back can give the
    /// same delay an earlier start.
    pub(crate) fn mark_sender_told(&mut self, message: MessageId, told_since: Timestamp) {
        if let MailDelay::Delayed { since, .. } = self.schedule.delay
            && since <= told_since
        {
            self.schedule.mark_told(message, self.terms.now);
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::Books;
    use super::Cause;
    use super::DeliveryEvidence;
    use super::MailDelay;
    use super::PassMail;
    use super::Priority;
    use super::SeenRecipient;
    use crate::mailbox::delivery_tests;
    use crate::mailbox::delivery_tests::QUIET;
    use crate::mailbox::delivery_tests::Scene;
    use crate::mailbox::fixture;
    use crate::mailbox::fixture::Fixture;
    use crate::mailbox::settlement::Terms;

    #[test]
    fn a_pause_from_another_sender_keeps_only_due_mail_delayed() {
        let now = delivery_tests::due();
        for (evidence, priority) in [
            (DeliveryEvidence::Nothing, Priority::Urgent),
            (DeliveryEvidence::Reached, Priority::Urgent),
            (DeliveryEvidence::Reached, Priority::Routine),
        ] {
            let fixture = Fixture::new();
            let scene = Scene::open(fixture.root());
            match priority {
                Priority::Urgent => {
                    scene.add_urgent("waiting", delivery_tests::arrival());
                },
                Priority::Routine => {
                    scene.add_new("waiting", now);
                },
            }
            let budget = &mut fixture::budget();
            let lock = scene.mailbox.lock(budget).unwrap();
            let terms = Terms {
                settings: &scene.settings,
                now,
                quiet: QUIET,
            };
            let mut books = Books::open(&scene.mailbox, &lock, terms, budget).unwrap();
            books.schedule.refused_until = Some(now.plus(scene.settings.delivery.retry_delays[0]));
            let expected = if matches!(evidence, DeliveryEvidence::Reached) {
                let earlier = delivery_tests::arrival();
                books.schedule.note_delay(Cause::new("cause"), earlier);
                earlier
            } else {
                now
            };
            let mail = PassMail {
                evidence:           &evidence,
                claims_before:      &[],
                untried_priorities: &[],
            };
            books.record_delay(SeenRecipient::Listed, mail, &[]);
            match priority {
                Priority::Urgent => assert!(
                    matches!(books.schedule.delay, MailDelay::Delayed { since, .. } if since == expected)
                ),
                Priority::Routine => assert!(matches!(books.schedule.delay, MailDelay::NotDelayed)),
            }
        }
    }

    #[test]
    fn a_late_mark_does_not_count_for_a_later_delay() {
        let now = delivery_tests::due();
        for (delayed_since, told_since, is_marked) in [
            (delivery_tests::arrival(), delivery_tests::arrival(), true),
            (now, delivery_tests::arrival(), false),
            // The clock went back, so the same delay has an earlier start.
            (delivery_tests::arrival(), now, true),
        ] {
            let fixture = Fixture::new();
            let scene = Scene::open(fixture.root());
            let message = scene.add_new("body", delivery_tests::arrival());
            scene.change(|schedule| schedule.note_delay(Cause::new("cause"), delayed_since));

            let budget = &mut fixture::budget();
            let lock = scene.mailbox.lock(budget).unwrap();
            let terms = Terms {
                settings: &scene.settings,
                now,
                quiet: QUIET,
            };
            let mut books = Books::open(&scene.mailbox, &lock, terms, budget).unwrap();
            books.mark_sender_told(message.id, told_since);
            let is_told = books
                .schedule
                .told_messages()
                .any(|told| told == message.id);
            assert_eq!(is_told, is_marked);
        }
    }
}
