use crate::cli::arguments::Arguments;
use crate::cli::output;
use crate::config::Settings;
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
    let mailbox = Mailbox::open(&staff.reader()?.id)?;
    let _reader = mailbox.lock_reader()?;
    let mut names = mailbox.due(Timestamp::now().unix_millis())?;
    names.sort_unstable();
    let mut messages = Vec::new();
    let mut archive = Vec::new();
    let mut text = "No due mail.".to_owned();
    for name in names {
        if messages.len() as u64 >= settings.batch.messages {
            break;
        }
        let Ok(message) = mailbox
            .read(&name)
            .inspect_err(|error| output::error(error))
        else {
            continue;
        };
        messages.push(message);
        text = match messages.as_slice() {
            [only] => notice::single(only, &settings.zone),
            group => match group_within_limit(group, &settings.zone, settings.batch.bytes) {
                Some(text) => text,
                None => break,
            },
        };
        archive.push(name);
    }
    if archive.is_empty() {
        output::write(text)?;
    } else {
        output::write(format_args!("{INTRODUCTION}\n\n{text}"))?;
    }
    mailbox.keep(&archive, &settings.zone.today())?;
    Ok(())
}
