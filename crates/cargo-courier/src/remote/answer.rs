//! What a machine knows about one message after a request.

use anyhow::Error;
use serde::Deserialize;
use serde::Serialize;

use super::constants::DETAIL_LENGTH;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::Admitted;
use crate::mailbox::StoredResult;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::HandoffWait;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub(crate) enum Answer {
    /// The mailbox stored the message now.
    Kept {
        due:  Timestamp,
        /// What the message waits for.
        wait: HandoffWait,
    },
    /// The repeat rule held this copy.
    Held {
        detail: String,
    },
    /// Nothing is stored, because the request does not fit.
    Refused {
        detail: String,
    },
    /// Proof exists that the message is not delivered.
    Failed {
        detail: String,
    },
    /// Another process stores the message now.
    InProgress,
    Saved,
    Claimed,
    Confirmed,
    /// The mailbox has no record of the message from its sender. It never means a failure.
    NoRecord,
    /// No result is known because of `detail`. It never means a failure.
    Unknown {
        detail: String,
    },
}

impl Answer {
    /// The answer for a message that `error` proves not to be delivered.
    pub(crate) fn failed(error: impl Into<Error>) -> Self {
        Self::Failed {
            detail: detail(error),
        }
    }

    /// The answer to a question that got no result because of `error`.
    pub(crate) fn unknown(error: impl Into<Error>) -> Self {
        Self::Unknown {
            detail: detail(error),
        }
    }
}

impl From<StoredResult> for Answer {
    fn from(result: StoredResult) -> Self {
        match result {
            StoredResult::Saved => Self::Saved,
            StoredResult::Claimed { .. } => Self::Claimed,
            StoredResult::Confirmed { .. } => Self::Confirmed,
            StoredResult::Failed { at } => Self::Failed {
                detail: format!("the delivery failed at {at}"),
            },
            StoredResult::Unknown => Self::NoRecord,
        }
    }
}

impl From<Admitted> for Answer {
    fn from(admitted: Admitted) -> Self {
        match admitted {
            Admitted::Stored { due, wait } => Self::Kept { due, wait },
            Admitted::AlreadyStored(result) => result.into(),
        }
    }
}

impl From<AdmitRefusal> for Answer {
    fn from(refusal: AdmitRefusal) -> Self {
        match refusal {
            AdmitRefusal::RoutineFull
            | AdmitRefusal::UrgentReserveFull
            | AdmitRefusal::ReceiptPageFull
            | AdmitRefusal::IdReused
            | AdmitRefusal::Expired
            | AdmitRefusal::ClockSkew
            | AdmitRefusal::StaleGeneration => Self::Refused {
                detail: detail(refusal),
            },
            AdmitRefusal::RepeatHeld { .. } => Self::Held {
                detail: detail(refusal),
            },
            AdmitRefusal::Inconsistent
            | AdmitRefusal::WakeFailed(..)
            | AdmitRefusal::Storage(..) => Self::failed(refusal),
            AdmitRefusal::InProgress => Self::InProgress,
            // The mailbox completes the message, so a new send can give two copies.
            AdmitRefusal::Unsettled => Self::unknown(refusal),
        }
    }
}

/// One line that names `error` and its causes.
pub(super) fn detail(error: impl Into<Error>) -> String {
    outcome::one_line(&format!("{:#}", error.into()))
        .chars()
        .take(DETAIL_LENGTH)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::Answer;
    use crate::identity::DeliveryId;
    use crate::mailbox::AdmitRefusal;
    use crate::mailbox::MailboxError;
    use crate::mailbox::StoredResult;
    use crate::message::Timestamp;

    #[test]
    fn each_stored_result_has_its_answer() {
        let at = Timestamp::now();
        let delivery = DeliveryId::new();
        for (result, answer) in [
            (StoredResult::Saved, Answer::Saved),
            (StoredResult::Claimed { delivery }, Answer::Claimed),
            (StoredResult::Confirmed { at }, Answer::Confirmed),
            (
                StoredResult::Failed { at },
                Answer::Failed {
                    detail: format!("the delivery failed at {at}"),
                },
            ),
            (StoredResult::Unknown, Answer::NoRecord),
        ] {
            assert_eq!(Answer::from(result), answer);
        }
    }

    #[test]
    fn each_refusal_has_its_answer() {
        for refusal in [
            AdmitRefusal::RoutineFull,
            AdmitRefusal::UrgentReserveFull,
            AdmitRefusal::ReceiptPageFull,
            AdmitRefusal::IdReused,
            AdmitRefusal::Expired,
            AdmitRefusal::ClockSkew,
            AdmitRefusal::StaleGeneration,
        ] {
            let detail = refusal.to_string();
            assert_eq!(Answer::from(refusal), Answer::Refused { detail });
        }
        for refusal in [
            AdmitRefusal::Inconsistent,
            AdmitRefusal::Storage(MailboxError::ScheduleMissing),
        ] {
            let detail = refusal.to_string();
            assert_eq!(Answer::from(refusal), Answer::Failed { detail });
        }
        let held = AdmitRefusal::RepeatHeld { copy: 3 };
        let detail = held.to_string();
        assert_eq!(Answer::from(held), Answer::Held { detail });
        assert_eq!(Answer::from(AdmitRefusal::InProgress), Answer::InProgress);
    }

    #[test]
    fn an_unsettled_admission_is_unknown_and_not_a_failure() {
        assert_eq!(
            Answer::from(AdmitRefusal::Unsettled),
            Answer::Unknown {
                detail: "the message has its final file, and the mailbox completes it".to_owned(),
            }
        );
    }
}
