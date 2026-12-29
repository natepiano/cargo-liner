use crate::cli::arguments::Arguments;
use crate::cli::output;
use crate::config::Settings;
#[cfg(target_os = "linux")]
use crate::hook;
#[cfg(target_os = "linux")]
use crate::hook::ContextEvent;
use crate::mailbox::Mailbox;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::notice;
use crate::outcome::Problem;
use crate::routing::Staff;
use crate::zone::Zone;

const INTRODUCTION: &str = "Mail from other agents of your user:";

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
    deliver(&mailbox, settings, DeliveryTarget::Command)
}

#[derive(Clone, Copy)]
pub(crate) enum DeliveryTarget {
    Command,
    #[cfg(target_os = "linux")]
    Worker(ContextEvent),
}

#[cfg(target_os = "linux")]
const HOOK_BYTES: usize = 10_000;

pub(crate) fn deliver(
    mailbox: &Mailbox,
    settings: &Settings,
    target: DeliveryTarget,
) -> Result<(), Problem> {
    let _reader = mailbox.lock_reader()?;
    let (count, bytes, deadline) = match target {
        DeliveryTarget::Command => (
            settings.batch.messages,
            settings.batch.bytes,
            Timestamp::now().unix_millis(),
        ),
        #[cfg(target_os = "linux")]
        DeliveryTarget::Worker(_) => (u64::MAX, HOOK_BYTES as u64, u64::MAX),
    };
    let mut names = mailbox.due(deadline)?;
    names.sort_unstable_by(|left, right| right.cmp(left));
    #[cfg(target_os = "linux")]
    let date = settings.zone.today();
    let mut messages = Vec::new();
    let mut archive = Vec::new();
    let mut text = String::new();
    while (messages.len() as u64) < count
        && let Some(name) = names.pop()
    {
        let Ok(message) = mailbox
            .read(&name)
            .inspect_err(|error| output::error(error))
        else {
            continue;
        };
        messages.push(message);
        let body = if let [only] = messages.as_slice() {
            notice::single(only, &settings.zone)
        } else if let Some(group) = group_within_limit(&messages, &settings.zone, bytes) {
            group
        } else {
            names.push(name);
            break;
        };
        let candidate = format!("{INTRODUCTION}\n\n{body}");
        text = match target {
            DeliveryTarget::Command => candidate,
            #[cfg(target_os = "linux")]
            DeliveryTarget::Worker(event) => {
                let json = hook::context(event, &candidate);
                // The output writer adds one line feed.
                if json.len() < HOOK_BYTES {
                    json
                } else if let [only] = messages.as_slice() {
                    let path = mailbox.archive_path(&date, &name);
                    let short = notice::oversized(only, &settings.zone, &path);
                    let json = hook::context(event, &format!("{INTRODUCTION}\n\n{short}"));
                    if json.len() >= HOOK_BYTES {
                        return Err(Problem::refuse("mail header exceeds the hook limit"));
                    }
                    archive.push(name);
                    text = json;
                    break;
                } else {
                    break;
                }
            },
        };
        archive.push(name);
    }
    if archive.is_empty() {
        if matches!(target, DeliveryTarget::Command) {
            output::write("No due mail.")?;
        }
        return Ok(());
    }
    output::write(text)?;
    let date = match target {
        DeliveryTarget::Command => settings.zone.today(),
        #[cfg(target_os = "linux")]
        DeliveryTarget::Worker(_) => date,
    };
    let moved = mailbox.keep(&archive, &date)?;
    if moved == 0 || names.is_empty() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if matches!(target, DeliveryTarget::Command)
        && let Err(error) = hook::reset_after_batch(&mailbox.owner().to_string())
    {
        output::error(error);
    }
    Ok(())
}
