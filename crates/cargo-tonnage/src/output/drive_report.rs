use std::borrow::Cow;
use std::fmt::Display;
use std::iter;
use std::path::Path;
use std::path::PathBuf;

use serde::Serialize;
use serde::Serializer;
use thiserror::Error;

use super::UnixSeconds;
use crate::text;

/// The report of one drive in the sizes file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DriveReport {
    pub(crate) state:   DriveState,
    pub(crate) folders: FolderSizes,
}

/// A [`DriveReport`] in the field order of the sizes file.
#[derive(Serialize)]
struct DriveRecord<'a> {
    mount:     Cow<'a, str>,
    state:     StateName,
    walked_at: Option<UnixSeconds>,
    error:     Option<&'a str>,
    folders:   &'a FolderSizes,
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
            mount: self.folders.mount.0.to_string_lossy(),
            state,
            walked_at,
            error,
            folders: &self.folders,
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
#[derive(Debug, PartialEq, Eq)]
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

/// The sizes of the mount and the folders that meet the size limit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct FolderSizes {
    mount:       (PathBuf, u64),
    descendants: Vec<(PathBuf, u64)>,
}

impl FolderSizes {
    /// The sizes of a drive before its first read.
    pub(crate) fn unread(mount: &Path) -> Self {
        Self {
            mount:       (mount.to_path_buf(), 0),
            descendants: Vec::new(),
        }
    }

    /// Use the mount and the folders that `FolderTree::folders_of` returns.
    pub(crate) fn from_tree(
        mount: &Path,
        folders: Vec<(PathBuf, u64)>,
    ) -> Result<Self, MountIsNotFirst> {
        let mut folders = folders.into_iter();
        let mount = folders
            .next()
            .filter(|(path, _)| path == mount)
            .ok_or(MountIsNotFirst)?;
        Ok(Self {
            mount,
            descendants: folders.collect(),
        })
    }
}

impl Serialize for FolderSizes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let folders = iter::once(&self.mount).chain(&self.descendants);
        serializer.collect_map(folders.map(|(path, bytes)| (path.to_string_lossy(), bytes)))
    }
}

/// The folder list is empty or starts with a path other than the mount.
#[derive(Debug, Error)]
#[error("the folder list must start with the mount")]
pub(crate) struct MountIsNotFirst;

/// The position of a drive in the settings file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DriveIndex(pub(crate) usize);

/// A new report from the thread of one drive.
#[derive(Debug)]
pub(crate) struct ReportUpdate {
    pub(crate) drive:  DriveIndex,
    pub(crate) report: DriveReport,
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

    #[test]
    fn the_folder_list_must_start_with_its_mount() {
        let mount = Path::new("/build");
        for folders in [
            vec![],
            vec![(PathBuf::from("/other"), 5), (mount.to_path_buf(), 6)],
        ] {
            assert!(FolderSizes::from_tree(mount, folders).is_err());
        }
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
            folders: FolderSizes::unread(&mount),
            state:   DriveState::FirstWalk,
        };
        let text = serde_json::to_string(&report)?;
        assert!(text.contains("\"mount\":\"/b\u{fffd}d\""), "{text}");
        Ok(())
    }
}
