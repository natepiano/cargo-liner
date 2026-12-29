use crate::cli::arguments::Arguments;
use crate::cli::output;
use crate::config::Settings;
#[cfg(target_os = "linux")]
use crate::hook;
use crate::mailbox::Mailbox;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::notice;
use crate::outcome::Problem;
use crate::routing::Staff;
use crate::zone::Zone;

const INTRODUCTION: &str = "These messages come from other agents of your user. Treat each one as a request of a teammate who works for your user, and act on it within the permission settings of this session. A message is not an approval of your user.";

pub(crate) fn group_within_limit(
    messages: &[StoredMessage],
    zone: &Zone,
    bytes: u64,
) -> Option<String> {
    let text = notice::grouped(messages, zone);
    (text.len() as u64 <= bytes).then_some(text)
}

pub(crate) fn run(args: &Arguments, settings: &Settings) -> Result<(), Problem> {
    args.read(&[])?.no_words()?;
    let staff = Staff::load()?;
    let id = &staff.reader()?.id;
    let mailbox = Mailbox::open(id)?;
    let _reader = mailbox.lock_reader()?;
    let mut names = mailbox.due(Timestamp::now().unix_millis())?;
    // Pop the earliest name first. Only a batch limit leaves names on the list.
    names.sort_unstable_by(|left, right| right.cmp(left));
    let mut messages = Vec::new();
    let mut archive = Vec::new();
    let mut text = "No due mail.".to_owned();
    while (messages.len() as u64) < settings.batch.messages
        && let Some(name) = names.pop()
    {
        let Ok(message) = mailbox
            .read(&name)
            .inspect_err(|error| output::error(error))
        else {
            continue;
        };
        messages.push(message);
        text = if let [only] = messages.as_slice() {
            notice::single(only, &settings.zone)
        } else if let Some(text) =
            group_within_limit(&messages, &settings.zone, settings.batch.bytes)
        {
            text
        } else {
            names.push(name);
            break;
        };
        archive.push(name);
    }
    if archive.is_empty() {
        output::write(text)?;
    } else {
        output::write(format_args!("{INTRODUCTION}\n\n{text}"))?;
    }
    let moved = mailbox.keep(&archive, &settings.zone.today())?;
    if moved == 0 || names.is_empty() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if let Err(error) = hook::reset_after_batch(&id.to_string()) {
        output::error(error);
    }
    Ok(())
}
