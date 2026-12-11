use std::borrow::Cow;
use std::fmt::Display;
use std::path::PathBuf;

use serde::Serialize;
use serde::Serializer;

use super::FolderSizes;
use super::UnixSeconds;
use super::folder_sizes::ExactSamples;
use super::folder_sizes::Refusals;
use crate::roots::Depth;
use crate::roots::FollowMode;
use crate::text;

/// The report of one drive in the sizes file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DriveReport {
    pub(crate) depth:      Depth,
    pub(crate) follow:     FollowMode,
    pub(crate) state:      DriveState,
    pub(crate) folders:    FolderSizes,
    pub(crate) attempt_id: u64,
}

/// A [`DriveReport`] in the field order of the sizes file.
#[derive(Serialize)]
struct DriveRecord<'a> {
    path:           Cow<'a, str>,
    depth:          Depth,
    follow:         FollowMode,
    state:          StateName,
    walked_at:      Option<UnixSeconds>,
    error:          Option<&'a str>,
    folders:        &'a FolderSizes,
    folder_samples: ExactSamples<'a>,
    refusals:       Refusals<'a>,
    attempt_id:     u64,
}

impl Serialize for DriveReport {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (state, history, error) = match &self.state {
            DriveState::FirstWalk => (StateName::Walking, WalkHistory::NeverCompleted, None),
            DriveState::Rewalking(time) => {
                (StateName::Walking, WalkHistory::LastCompleted(*time), None)
            },
            DriveState::Ready(time) => (StateName::Ready, WalkHistory::LastCompleted(*time), None),
            DriveState::Error { message, history } => {
                (StateName::Error, *history, Some(message.as_str()))
            },
        };
        let walked_at = match history {
            WalkHistory::NeverCompleted => None,
            WalkHistory::LastCompleted(time) => Some(time),
        };
        DriveRecord {
            path: self.folders.path().to_string_lossy(),
            depth: self.depth,
            follow: self.follow,
            state,
            walked_at,
            error,
            folders: &self.folders,
            folder_samples: ExactSamples(&self.folders),
            refusals: Refusals(&self.folders),
            attempt_id: self.attempt_id,
        }
        .serialize(serializer)
    }
}

/// The time of the last successful walk, if the drive has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalkHistory {
    /// The drive has no successful walk.
    NeverCompleted,
    /// The last successful walk ended at this time.
    LastCompleted(UnixSeconds),
}

/// What the service knows about a drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DriveState {
    /// The first successful walk is still in progress.
    FirstWalk,
    /// A walk is in progress after a successful walk.
    Rewalking(UnixSeconds),
    /// The sizes are complete.
    Ready(UnixSeconds),
    /// The service cannot measure the drive. `message` is one line.
    Error {
        message: String,
        history: WalkHistory,
    },
}

impl DriveState {
    /// Use the walk history to report a walk in progress.
    pub(crate) const fn walking(history: WalkHistory) -> Self {
        match history {
            WalkHistory::NeverCompleted => Self::FirstWalk,
            WalkHistory::LastCompleted(time) => Self::Rewalking(time),
        }
    }

    pub(super) const fn history(&self) -> WalkHistory {
        match self {
            Self::FirstWalk => WalkHistory::NeverCompleted,
            Self::Rewalking(time) | Self::Ready(time) => WalkHistory::LastCompleted(*time),
            Self::Error { history, .. } => *history,
        }
    }

    /// Record the cause on one line.
    pub(crate) fn error(error: impl Display, history: WalkHistory) -> Self {
        Self::Error {
            message: text::one_line(&error),
            history,
        }
    }
}

/// The name of a [`DriveState`] in the sizes file.
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum StateName {
    Walking,
    Ready,
    Error,
}

/// The position of a drive in the settings file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DriveIndex(pub(crate) usize);

/// A new report from the thread of one drive.
#[derive(Debug)]
pub(crate) struct ReportUpdate {
    pub(crate) drive:    DriveIndex,
    pub(crate) excluded: Vec<PathBuf>,
    pub(crate) report:   DriveReport,
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::path::PathBuf;

    use serde_json::Error;

    use super::DriveReport;
    use super::DriveState;
    use super::FolderSizes;
    use super::WalkHistory;
    use crate::output::FolderSampleLookup;
    use crate::output::SizeSample;
    use crate::output::UnixSeconds;
    use crate::roots::Depth;
    use crate::roots::FollowMode;

    #[test]
    fn the_root_is_reported_before_its_first_read() -> Result<(), Error> {
        let path = Path::new("/build");
        let report = DriveReport {
            attempt_id: 1,
            depth:      Depth::Root,
            follow:     FollowMode::Index,
            state:      DriveState::FirstWalk,
            folders:    FolderSizes::unread_index(path),
        };
        let text = serde_json::to_string(&report)?;
        assert!(
            text.contains(r#""folders":{"/build":{"bytes":0,"measured_at":null}}"#),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn a_sample_cannot_escape_its_root() {
        let root = Path::new("/build/hana");
        let mut sizes = FolderSizes::unread(root);
        let sample = SizeSample::indexed(4096, UnixSeconds::now());
        for path in [Path::new("/other"), Path::new("/build/hana/../other")] {
            sizes.set(path.to_path_buf(), sample.clone());
            assert!(matches!(sizes.get(path), FolderSampleLookup::OutsideReport));
        }
        let child = root.join("data");
        sizes.set(child.clone(), sample.clone());
        assert!(
            matches!(sizes.get(&child), FolderSampleLookup::Present(actual) if actual == &sample)
        );
    }

    #[test]
    fn an_error_is_one_line() {
        for (cause, expected) in [
            ("first\nsecond", "cannot open: first second"),
            ("first\r\nsecond", "cannot open: first  second"),
        ] {
            let error = io::Error::other(cause);
            assert_eq!(
                DriveState::error(
                    format_args!("cannot open: {error}"),
                    WalkHistory::NeverCompleted
                ),
                DriveState::Error {
                    message: expected.to_owned(),
                    history: WalkHistory::NeverCompleted,
                }
            );
        }
    }

    #[test]
    fn a_name_that_is_not_utf8_has_replacement_characters() -> Result<(), Error> {
        let mount = PathBuf::from(OsStr::from_bytes(b"/b\xffd"));
        let report = DriveReport {
            attempt_id: 1,
            depth:      Depth::Root,
            follow:     FollowMode::Index,
            folders:    FolderSizes::unread(&mount),
            state:      DriveState::FirstWalk,
        };
        let text = serde_json::to_string(&report)?;
        assert!(text.contains("\"path\":\"/b\u{fffd}d\""), "{text}");
        Ok(())
    }
}
