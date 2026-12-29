//! The `prompt record` command.

use std::path::Path;
use std::process::ExitCode;

use anyhow::Error;

use super::constants::AT;
use super::constants::NATIVE;
use super::constants::RECORD_OPTIONS;
use super::constants::RECORD_TIMEOUT;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::identity::IdentityError;
use crate::identity::MailboxId;
use crate::identity::NativeId;
use crate::mailbox;
use crate::mailbox::MailboxError;
use crate::message::Timestamp;
use crate::message::TimestampError;
use crate::routing;
use crate::routing::CurrentMember;
use crate::routing::RoutingError;

#[derive(Debug, thiserror::Error)]
pub(super) enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{NATIVE}`: {0}")]
    Native(IdentityError),
    #[error("`{AT}`: {0}")]
    At(TimestampError),
    #[error("`{AT}`: `{0}` is in the future")]
    Future(Timestamp),
}

/// Why a mailbox possibly does not have the time of the prompt. None of these causes proves that
/// the mailbox stayed as it was.
#[derive(Debug, thiserror::Error)]
enum PromptError {
    #[error("the staff member of the conversation is not known")]
    Member(#[source] RoutingError),
    #[error("the prompt time in the mailbox `{id}` is not confirmed")]
    Mailbox {
        id:     MailboxId,
        source: MailboxError,
    },
}

/// One prompt that the user typed.
struct Prompt {
    /// The conversation that got the prompt.
    native_id: NativeId,
    /// The time of the prompt, which is never after the present.
    at:        Timestamp,
}

impl Prompt {
    /// Reads the options. A time after `now` is an error when it is more than the permitted
    /// difference between two clocks. Another time after `now` holds mail too long, so it counts
    /// as `now`.
    fn read(
        arguments: &Arguments,
        now: Timestamp,
        settings: &Settings,
    ) -> Result<Self, OptionError> {
        let read_arguments = arguments.read(&RECORD_OPTIONS)?;
        read_arguments.no_words()?;
        let native_id =
            NativeId::try_from(read_arguments.required(NATIVE)?).map_err(OptionError::Native)?;
        let at = prompt_time(read_arguments.required(AT)?, now, settings)?;
        Ok(Self { native_id, at })
    }

    /// Records the time in the mailbox of the conversation and in the mailbox of its staff member.
    /// The mailboxes are in the folder `root`. An error in one mailbox does not stop the other one.
    fn record(self, root: &Path, settings: &Settings) -> Vec<PromptError> {
        // This deadline is for the search only. Each mailbox gets a new one, and only the read
        // allowance is common to all steps.
        let mut budget = Budget::for_attempt(settings, settings.new_attempt(RECORD_TIMEOUT));
        let search = mailboxes(self.native_id, &mut budget);
        mailbox::record_prompt(
            root,
            search.ids,
            self.at,
            || Deadline::after(RECORD_TIMEOUT),
            &mut budget,
        )
        .into_iter()
        .map(|(id, source)| PromptError::Mailbox { id, source })
        .chain(search.member.err().map(PromptError::Member))
        .collect()
    }
}

pub(super) fn prompt_time(
    text: &str,
    now: Timestamp,
    settings: &Settings,
) -> Result<Timestamp, OptionError> {
    let at = Timestamp::try_from(text).map_err(OptionError::At)?;
    if at.since(now) > settings.clock_skew {
        return Err(OptionError::Future(at));
    }
    Ok(at.min(now))
}

pub(super) struct MailboxSearch {
    pub(super) ids:    Vec<MailboxId>,
    pub(super) member: Result<(), RoutingError>,
}

/// The conversation still gets the prompt when the staff lookup fails.
pub(super) fn mailboxes(native: NativeId, budget: &mut Budget) -> MailboxSearch {
    let member = routing::current_member(&native, budget);
    let mut ids = vec![MailboxId::Conversation(native)];
    let member = member.map(|found| {
        if let CurrentMember::Known(staff) = found {
            ids.push(MailboxId::Staff(staff));
        }
    });
    MailboxSearch { ids, member }
}

/// Records the time of one prompt. It prints nothing to the standard output, because the output of
/// a prompt hook goes to the model.
pub(super) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let prompt = match Prompt::read(&arguments, Timestamp::now(), settings) {
        Ok(prompt) => prompt,
        Err(error) => return arguments.usage_error(error),
    };
    let root = match mailbox::root() {
        Ok(root) => root,
        Err(error) => return arguments.failure(error),
    };
    let causes: Vec<_> = prompt
        .record(&root, settings)
        .into_iter()
        .map(|error| format!("{:#}", Error::from(error)))
        .collect();
    if causes.is_empty() {
        ExitCode::SUCCESS
    } else {
        arguments.failure(causes.join("; "))
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use tempfile::TempDir;

    use super::AT;
    use super::NATIVE;
    use super::OptionError;
    use super::Prompt;
    use crate::cli::arguments::Arguments;
    use crate::config::Settings;
    use crate::message::Timestamp;
    use crate::prompt::constants::RECORD_COMMAND;

    const NOW: &str = "2026-02-28T10:12:00Z";

    #[test]
    fn a_time_after_the_present_counts_as_the_present() {
        let folder = TempDir::new().unwrap();
        let settings = Settings::load(folder.path());
        let now = Timestamp::try_from(NOW).unwrap();
        let read = |at: Timestamp| {
            let words = [NATIVE, "session:c-1", AT, &at.to_string()].map(Into::into);
            let arguments = Arguments::new(RECORD_COMMAND, words.into_iter());
            Prompt::read(&arguments, now, &settings).map(|prompt| prompt.at)
        };
        let earlier = Timestamp::try_from("2026-02-28T10:11:00Z").unwrap();
        assert_eq!(read(earlier).unwrap(), earlier);

        let latest = now.plus(settings.clock_skew);
        assert_eq!(read(latest).unwrap(), now);
        let result = read(latest.plus(Duration::from_secs(1)));
        assert!(matches!(result, Err(OptionError::Future(_))), "{result:?}");
    }
}
