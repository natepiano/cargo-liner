//! The selection of the messages of one delivery.

use crate::config::Capacity;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox::index::Index;
use crate::mailbox::schedule::Usage;
use crate::message::QuietPeriod;

/// The mail that a delivery takes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Mail {
    Message {
        id:       MessageId,
        priority: Priority,
    },
    /// The oldest messages of a priority that go together.
    Oldest(Priority),
}

impl Mail {
    pub(super) const fn priority(self) -> Priority {
        match self {
            Self::Message { priority, .. } | Self::Oldest(priority) => priority,
        }
    }

    /// The messages that are known before the selection.
    pub(super) fn messages(self) -> Vec<MessageId> {
        match self {
            Self::Message { id, .. } => vec![id],
            Self::Oldest(_) => Vec::new(),
        }
    }
}

/// The messages of one new claim in arrival order.
#[derive(Clone, Debug)]
pub(in crate::mailbox) struct Selection {
    pub(in crate::mailbox) messages: Vec<MessageId>,
    /// The bytes of the file of each message.
    pub(super) sizes:                Vec<u64>,
    pub(in crate::mailbox) priority: Priority,
}

impl Selection {
    /// The messages of `mail`. It uses the sizes of the index and reads no body. `Mail::Oldest`
    /// gives `None` when no mail waits.
    pub(in crate::mailbox) fn of(
        mail: Mail,
        index: &Index,
        quiet: QuietPeriod,
        settings: &Settings,
    ) -> Option<Self> {
        match mail {
            // The claim refuses a message that is not in the index.
            Mail::Message { id, priority } => Some(Self {
                messages: vec![id],
                sizes: vec![index.find(id).map_or(0, |entry| entry.bytes)],
                priority,
            }),
            Mail::Oldest(priority) => Self::oldest(index, priority, quiet, settings),
        }
    }

    /// The oldest messages of `priority` that go together. Urgent mail and mail with no quiet
    /// period go alone.
    fn oldest(
        index: &Index,
        priority: Priority,
        quiet: QuietPeriod,
        settings: &Settings,
    ) -> Option<Self> {
        let limit = match (priority, quiet) {
            (Priority::Routine, QuietPeriod::Minutes(_)) => settings.batch,
            (Priority::Urgent, _) | (_, QuietPeriod::None) => Capacity {
                messages: 1,
                ..settings.batch
            },
        };
        let mut waiting = index.unclaimed(priority);
        let oldest = waiting.next()?;
        let mut usage = Usage::default();
        usage.add(oldest.bytes);
        let mut selection = Self {
            messages: vec![oldest.id],
            sizes: vec![oldest.bytes],
            priority,
        };
        for entry in waiting {
            usage.add(entry.bytes);
            if usage.messages > limit.messages || usage.bytes > limit.bytes {
                break;
            }
            selection.messages.push(entry.id);
            selection.sizes.push(entry.bytes);
        }
        Some(selection)
    }

    /// Keeps the first `count` messages. The others wait for the next group.
    pub(super) fn truncate(&mut self, count: usize) {
        self.messages.truncate(count);
        self.sizes.truncate(count);
    }

    pub(super) fn bytes(&self) -> u64 { self.sizes.iter().sum() }
}
