//! The earliest delivery time for routine mail in one mailbox.

use std::fs::File;
use std::io;
use std::path::Path;

use rustix::fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;

use super::MailName;
use crate::identity::Priority;

pub(crate) const QUIET_UNTIL: &str = "quiet-until";

pub(crate) struct QuietPeriod {
    until: u64,
}

impl QuietPeriod {
    pub(crate) fn read(folder: &Path) -> Self {
        // A missing file, a link, a read error or an invalid time imposes no delay.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let until = fs::open(folder.join(QUIET_UNTIL), flags, Mode::empty())
            .ok()
            .and_then(|fd| io::read_to_string(File::from(fd)).ok())
            .filter(|text| !text.trim().starts_with('+'))
            .and_then(|text| text.trim().parse().ok())
            .unwrap_or_default();
        Self { until }
    }

    pub(crate) fn due(&self, mail: &MailName) -> u64 {
        match mail.priority {
            Priority::Routine => mail.due.max(self.until),
            Priority::Urgent => mail.due,
        }
    }
}
