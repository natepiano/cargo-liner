//! The rule that makes a message urgent.

use std::borrow::Cow;

use super::RecipientRole;
use super::constants::DIRECTOR_URGENT_PREFIXES;
use super::constants::URGENT_PREFIX;
use crate::identity::Priority;

/// Whether the sender asked for urgent delivery with an option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UrgentFlag {
    Present,
    Absent,
}

/// A message is urgent by the option or by the first word of its body. A director has more such
/// words, in upper or lower case.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
fn priority(flag: UrgentFlag, body: &str, role: RecipientRole) -> Priority {
    let urgent = flag == UrgentFlag::Present
        || body.starts_with(URGENT_PREFIX)
        || (role == RecipientRole::Director
            && DIRECTOR_URGENT_PREFIXES.iter().any(|prefix| {
                body.get(..prefix.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
            }));
    if urgent {
        Priority::Urgent
    } else {
        Priority::Routine
    }
}

/// The body with `URGENT:` in front of urgent mail that does not start with it.
pub(super) fn labelled(body: &str, priority: Priority) -> Cow<'_, str> {
    if priority == Priority::Urgent && !body.starts_with(URGENT_PREFIX) {
        Cow::Owned(format!("{URGENT_PREFIX} {body}"))
    } else {
        Cow::Borrowed(body)
    }
}

#[cfg(test)]
mod tests {
    use super::RecipientRole;
    use super::UrgentFlag;
    use super::labelled;
    use super::priority;
    use crate::identity::Priority;

    #[test]
    fn only_a_director_has_the_other_prefixes() {
        for (body, director, other) in [
            ("URGENT: stop", Priority::Urgent, Priority::Urgent),
            ("urgent: stop", Priority::Urgent, Priority::Routine),
            ("FAULT: stop", Priority::Urgent, Priority::Routine),
            ("Outage: stop", Priority::Urgent, Priority::Routine),
            ("BLOCKED: stop", Priority::Urgent, Priority::Routine),
            (" URGENT: stop", Priority::Routine, Priority::Routine),
            ("BLOCKED", Priority::Routine, Priority::Routine),
            ("BLOCKED\u{e9} stop", Priority::Routine, Priority::Routine),
        ] {
            for (role, expected) in [
                (RecipientRole::Director, director),
                (RecipientRole::Other, other),
            ] {
                assert_eq!(priority(UrgentFlag::Absent, body, role), expected, "{body}");
                assert_eq!(
                    priority(UrgentFlag::Present, body, role),
                    Priority::Urgent,
                    "{body}"
                );
            }
        }
    }

    #[test]
    fn the_label_is_present_one_time() {
        for (flag, body) in [
            (UrgentFlag::Present, "stop"),
            (UrgentFlag::Absent, "URGENT: stop"),
            (UrgentFlag::Present, "URGENT: stop"),
        ] {
            let priority = priority(flag, body, RecipientRole::Other);
            let text = labelled(body, priority);
            assert_eq!(text, "URGENT: stop");
            assert_eq!(labelled(&text, priority), "URGENT: stop");
        }
        assert_eq!(labelled("stop", Priority::Routine), "stop");
    }
}
