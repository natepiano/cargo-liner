//! The selection of the messages of one delivery.

use crate::config::Capacity;
use crate::config::Settings;
use crate::identity::Priority;
use crate::mailbox::delivery::Selection;
use crate::mailbox::index::Index;
use crate::mailbox::schedule::Usage;
use crate::message::QuietPeriod;

/// The oldest messages of `priority` that go together. It uses the sizes of the index and reads no
/// body. Urgent mail and mail with no quiet period go alone.
pub(super) fn select(
    index: &Index,
    priority: Priority,
    quiet: QuietPeriod,
    settings: &Settings,
) -> Option<Selection> {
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
    let later = waiting
        .take_while(|entry| {
            usage.add(entry.bytes);
            usage.messages <= limit.messages && usage.bytes <= limit.bytes
        })
        .map(|entry| entry.id)
        .collect();
    Some(Selection {
        oldest: oldest.id,
        later,
        priority,
    })
}
