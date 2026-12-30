use crate::cli::arguments::Arguments;
use crate::cli::output;
use crate::config::Settings;
#[cfg(target_os = "linux")]
use crate::hook;
#[cfg(target_os = "linux")]
use crate::hook::ContextEvent;
use crate::identity::Priority;
use crate::mailbox::MailName;
use crate::mailbox::Mailbox;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::notice;
use crate::outcome::Problem;
use crate::routing::Pause;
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
    let reader = staff.reader()?;
    let mailbox = Mailbox::open(&reader.id)?;
    let target = if reader.paused == Pause::Active && !reader.is_worker() {
        DeliveryTarget::Paused
    } else {
        DeliveryTarget::Command
    };
    deliver(&mailbox, settings, target)
}

#[derive(Clone, Copy)]
pub(crate) enum DeliveryTarget {
    Command,
    Paused,
    #[cfg(target_os = "linux")]
    Worker(ContextEvent),
}

#[cfg(target_os = "linux")]
const HOOK_BYTES: usize = 10_000;

fn due_mail(mailbox: &Mailbox, target: DeliveryTarget) -> Result<(Vec<MailName>, usize), Problem> {
    let now = Timestamp::now().unix_millis();
    let mut held = 0;
    let names = match target {
        DeliveryTarget::Command => mailbox.due(now)?,
        DeliveryTarget::Paused => {
            // Count future routine mail too. Only urgent mail can enter the batch.
            let mut names = mailbox.due(u64::MAX)?;
            names.retain(|name| {
                if name.priority == Priority::Routine {
                    held += 1;
                    false
                } else {
                    name.due <= now
                }
            });
            names
        },
        #[cfg(target_os = "linux")]
        DeliveryTarget::Worker(_) => mailbox.due(u64::MAX)?,
    };
    Ok((names, held))
}

fn print_batch(text: &str, held: usize) -> Result<(), Problem> {
    let batch = if text.is_empty() {
        "No due mail."
    } else {
        text
    };
    match held {
        0 => output::write(batch),
        1 => output::write(format_args!(
            "{batch}\n1 message waits for the end of the pause."
        )),
        _ => output::write(format_args!(
            "{batch}\n{held} messages wait for the end of the pause."
        )),
    }?;
    Ok(())
}

pub(crate) fn deliver(
    mailbox: &Mailbox,
    settings: &Settings,
    target: DeliveryTarget,
) -> Result<(), Problem> {
    let _reader = mailbox.lock_reader()?;
    let (count, bytes) = match target {
        DeliveryTarget::Command | DeliveryTarget::Paused => {
            (settings.batch.messages, settings.batch.bytes)
        },
        #[cfg(target_os = "linux")]
        DeliveryTarget::Worker(_) => (u64::MAX, HOOK_BYTES as u64),
    };
    let (mut names, held) = due_mail(mailbox, target)?;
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
            DeliveryTarget::Command | DeliveryTarget::Paused => candidate,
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
    let date = match target {
        DeliveryTarget::Command | DeliveryTarget::Paused => {
            print_batch(&text, held)?;
            settings.zone.today()
        },
        #[cfg(target_os = "linux")]
        DeliveryTarget::Worker(_) => {
            if archive.is_empty() {
                return Ok(());
            }
            output::write(text)?;
            date
        },
    };
    let moved = if archive.is_empty() {
        0
    } else {
        mailbox.keep(&archive, &date)?
    };
    let partial = moved > 0 && !names.is_empty();
    if held == 0 && !partial {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if matches!(target, DeliveryTarget::Command | DeliveryTarget::Paused)
        && let Err(error) = hook::reset_after_batch(&mailbox.owner().to_string(), partial)
    {
        output::error(error);
    }
    Ok(())
}
