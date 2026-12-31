//! Only times survive a wait. Read the current staff and settings on each eligible scan.

use std::fs;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;
use std::time::UNIX_EPOCH;

use super::constants::SIGNALED;
use super::mail;
use super::mail::Batch;
use super::mail::Deadline;
use super::mail::StaffWatch;
use super::signals;
use super::waiter::Agent;
use crate::config::Settings;
use crate::constants;
use crate::constants::NEW;
use crate::identity::StaffId;
use crate::mailbox;
use crate::mailbox::MailName;
use crate::mailbox::Mailbox;
use crate::message::SenderIdentity;
use crate::message::SenderKind;
use crate::message::StoredMessage;
use crate::notice;
use crate::outcome::Problem;
use crate::routing::Caller;
use crate::routing::Pause;
use crate::routing::Staff;
use crate::routing::StaffMatch;
use crate::routing::StaffRow;

#[derive(Default)]
pub(super) struct UnreadClock {
    awaiting_recipient: bool,
    earliest:           Duration,
    last_stamp:         Duration,
    observed:           Duration,
}

fn modified(folder: &Path) -> Result<Duration, Problem> {
    Ok(fs::symlink_metadata(folder.join(SIGNALED))?
        .modified()?
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default())
}

impl UnreadClock {
    pub(super) fn deadline(
        &mut self,
        agent: &Agent,
        folder: &Path,
        id: &str,
        batch: &Batch,
        events: &OwnedFd,
        watch: &mut StaffWatch,
    ) -> Deadline {
        let mut idle = || {
            *self = Self::default();
            if !batch.held {
                let _ = watch.stop(events);
            }
            batch.deadline
        };
        if batch.names.is_empty() {
            return idle();
        }
        let Ok(owner) = StaffId::try_from(id) else {
            return idle();
        };
        let eligible = needs_notice(&batch.names, &owner);
        if matches!(eligible, Ok(false)) || !agent.alive() {
            return idle();
        }
        let settings = match Settings::load() {
            Ok(settings) => settings,
            Err(fault) => {
                let caller = Staff::load().and_then(|staff| {
                    let StaffMatch::Unique(row) = staff.member(&owner)? else {
                        return Err(Problem::refuse("missing recipient"));
                    };
                    row.session(agent.family())
                        .map(Caller::Agent)
                        .map_err(Problem::refuse)
                });
                let _ = notice::store_settings(&fault, caller, false);
                return batch.deadline;
            },
        };
        let _ = notice::clear_settings();
        let period = Duration::from_secs(settings.stall_minutes.saturating_mul(60));
        let pending = PendingNotices {
            agent,
            folder,
            owner: &owner,
            settings: &settings,
        };
        let result = eligible.and_then(|_| {
            let deadline = self.check(&pending, period, events, watch)?;
            if !batch.held && !self.awaiting_recipient {
                watch.stop(events)?;
            }
            Ok(deadline)
        });
        let deadline = result.unwrap_or_else(|_| {
            self.earliest = mail::now();
            Deadline::At(self.earliest.saturating_add(period))
        });
        batch.deadline.min(deadline)
    }

    fn check(
        &mut self,
        pending: &PendingNotices<'_>,
        period: Duration,
        events: &OwnedFd,
        watch: &mut StaffWatch,
    ) -> Result<Deadline, Problem> {
        if matches!(
            recipient(&Staff::load()?, pending.owner),
            StaffMatch::NoMatch
        ) {
            self.awaiting_recipient = true;
            if matches!(watch, StaffWatch::Inactive) {
                watch.start(events, &constants::staff_record().map_err(Problem::refuse)?)?;
                // Check for a rename during watch installation.
                return self.check(pending, period, events, watch);
            }
            return Ok(Deadline::OnChange);
        }
        if self.awaiting_recipient {
            self.awaiting_recipient = false;
            self.earliest = mail::now();
        }
        let stamp = modified(pending.folder)?;
        let now = mail::now();
        if stamp != self.last_stamp {
            self.last_stamp = stamp;
            self.observed = stamp.min(now);
        }
        let due = self.observed.max(self.earliest).saturating_add(period);
        if due > now {
            return Ok(Deadline::At(due));
        }
        let next = pending.report(stamp)?;
        // The second staff check found a pause or an unavailable row. Its end starts a new period.
        self.awaiting_recipient = matches!(next, Deadline::At(_));
        Ok(next)
    }
}

fn needs_notice(names: &str, owner: &StaffId) -> Result<bool, Problem> {
    let mailbox = Mailbox::for_status(owner.clone())?;
    let reported = notice::reported(&mailbox)?;
    let pending = signals::records(names)
        .any(|(name, _)| MailName::try_from(name).is_ok_and(|mail| !reported.contains(&mail.id)));
    Ok(pending && !mailbox.in_turn()?)
}

fn recipient<'a>(staff: &'a Staff, owner: &StaffId) -> StaffMatch<'a> {
    match staff.member(owner) {
        Ok(StaffMatch::Unique(row))
            if row.active() && !row.is_worker() && row.paused == Pause::Inactive =>
        {
            StaffMatch::Unique(row)
        },
        _ => StaffMatch::NoMatch,
    }
}

struct PendingNotices<'a> {
    agent:    &'a Agent,
    folder:   &'a Path,
    owner:    &'a StaffId,
    settings: &'a Settings,
}

impl PendingNotices<'_> {
    fn report(&self, stamp: Duration) -> Result<Deadline, Problem> {
        let mailbox = Mailbox::open(self.owner)?;
        let mut next = Deadline::OnChange;
        let _reader = mailbox.lock_reader()?;
        let mut waiting = Vec::new();
        for item in mailbox::files(&self.folder.join(NEW))? {
            let (name, entry) = item?;
            if entry.file_type()?.is_file() {
                waiting.push(name);
            }
        }
        notice::update_unread(&mailbox, &waiting, |reported| {
            let staff = Staff::load()?;
            let StaffMatch::Unique(row) = recipient(&staff, self.owner) else {
                // The next scan installs the staff watch if the row still blocks delivery.
                next = Deadline::At(Duration::ZERO);
                return Ok(());
            };
            let state = signals::read_state(&self.folder.join(SIGNALED))?;
            // Release the recipient mailbox lock before storage to avoid deadlock between two
            // senders.
            if mailbox.in_turn()? || modified(self.folder)? != stamp {
                return Ok(());
            }
            let mut result = Ok(());
            for (text, _) in signals::records(&state) {
                let Ok(name) = MailName::try_from(text) else {
                    continue;
                };
                if reported.contains(&name.id) || !waiting.contains(&name) {
                    continue;
                }
                if !self.agent.alive() {
                    break;
                }
                let sent = mailbox
                    .inspect(&name)
                    .map_err(Problem::from)
                    .and_then(|message| self.send(&staff, row, &message));
                if sent.is_ok() {
                    reported.insert(name.id);
                } else {
                    result = result.and(sent);
                }
            }
            result
        })?;
        Ok(next)
    }

    fn send(&self, staff: &Staff, row: &StaffRow, original: &StoredMessage) -> Result<(), Problem> {
        if matches!(original.from.kind(), SenderKind::Program(_)) {
            return Ok(());
        }
        let sender = match &original.from.identity {
            SenderIdentity::Staff { staff_id, .. } => staff.member(staff_id)?,
            SenderIdentity::Session { native_id } => staff.conversation(native_id)?,
            SenderIdentity::Unavailable { .. } => return Ok(()),
        };
        let StaffMatch::Unique(sender) = sender else {
            return Ok(());
        };
        if sender.id == row.id || !sender.active() {
            return Ok(());
        }
        let session = row.session(self.agent.family()).map_err(Problem::refuse)?;
        notice::stalled(row, sender, self.settings, original, staff.sender(session)?)
    }
}
