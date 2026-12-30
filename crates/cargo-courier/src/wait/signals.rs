//! Track the signals for each unread message between resets.

use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;

use rustix::fs;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::io::Errno;

use super::constants::AGAIN;
use super::constants::TWICE;
use crate::mailbox::MailName;
use crate::outcome;
use crate::outcome::Problem;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum SignalState {
    #[default]
    Unsent,
    Once,
    Again,
    Twice,
}

impl SignalState {
    pub(super) const fn after_signal(self) -> Self {
        match self {
            Self::Unsent => Self::Once,
            Self::Again => Self::Twice,
            Self::Once | Self::Twice => self,
        }
    }

    pub(crate) fn append(self, name: &str, text: &mut String) {
        let word = match self {
            Self::Unsent => return,
            Self::Once => "",
            Self::Again => AGAIN,
            Self::Twice => TWICE,
        };
        text.push_str(name);
        if !word.is_empty() {
            text.push(' ');
            text.push_str(word);
        }
        text.push('\n');
    }
}

pub(crate) fn records(text: &str) -> impl Iterator<Item = (&str, SignalState)> {
    text.lines().filter_map(|line| {
        let (name, state) = match line.split_once(' ') {
            None => (line, SignalState::Once),
            Some((name, AGAIN)) => (name, SignalState::Again),
            Some((name, TWICE)) => (name, SignalState::Twice),
            Some(_) => return None,
        };
        // Only a valid mail name can select a file under new/.
        MailName::try_from(name).ok()?;
        Some((name, state))
    })
}

pub(crate) fn read_state(path: &Path) -> Result<String, Problem> {
    // Closing another descriptor for waiter.lock would release the process lock.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = fs::open(path, flags, Mode::empty()).map_err(io::Error::from);
    let mut bytes = Vec::new();
    match file.and_then(|fd| File::from(fd).read_to_end(&mut bytes)) {
        // An invalid byte invalidates only the name on its line.
        Ok(_) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        // A missing file or a symbolic link holds no prior signals.
        Err(error)
            if error.kind() == ErrorKind::NotFound
                || error.raw_os_error() == Some(Errno::LOOP.raw_os_error()) =>
        {
            Ok(String::new())
        },
        Err(error) => outcome::at("read signaled names from", path, Err(error)).map_err(Into::into),
    }
}

#[cfg(test)]
mod tests {
    use super::SignalState;
    use super::records;

    #[test]
    fn only_complete_signal_records_round_trip() {
        let name = "1-urgent-01900000-0000-7000-8000-00000000000b";
        let marked = format!("{name}-0123456789abcdef");
        for name in [name, marked.as_str()] {
            for (suffix, state) in [
                ("", SignalState::Once),
                (" again", SignalState::Again),
                (" twice", SignalState::Twice),
            ] {
                let line = format!("{name}{suffix}\n");
                assert_eq!(records(&line).collect::<Vec<_>>(), [(name, state)]);
                let mut text = String::new();
                state.append(name, &mut text);
                assert_eq!(text, line);
            }
        }
        for suffix in [" ", " aga", " unknown"] {
            assert_eq!(records(&format!("{name}{suffix}")).count(), 0);
        }
    }
}
