//! Production and the integration fixtures use the same registration mark.

use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;

use super::checkout_names::CHECKOUTS;
use super::checkout_names::MAIN;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum BirthMark {
    Main,
    Linked {
        seconds:     i64,
        #[serde(deserialize_with = "fraction")]
        nanoseconds: NonZeroU32,
    },
    LinkedWholeSecond {
        seconds: i64,
        inode:   u64,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Registration {
    Main,
    Linked {
        birth: Duration,
        inode: u64,
        mark:  BirthMark,
    },
}

impl Registration {
    pub(crate) fn linked(path: &Path) -> io::Result<Self> {
        Self::from_metadata(path, &fs::symlink_metadata(path)?)
    }

    pub(crate) fn from_metadata(path: &Path, metadata: &fs::Metadata) -> io::Result<Self> {
        if metadata.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{} is a symbolic link. Replace the link with a separate commondir file that contains the same Git path.",
                    path.display()
                ),
            ));
        }
        if !metadata.is_file() {
            return Err(io::Error::other("commondir must be a file"));
        }
        if metadata.nlink() > 1 {
            let folder = path
                .parent()
                .and_then(Path::parent)
                .ok_or_else(|| io::Error::other("missing registration directory"))?;
            for item in fs::read_dir(folder)? {
                let item = item?;
                let other = item.path().join("commondir");
                if other == path || item.file_type()?.is_file() {
                    continue;
                }
                match fs::symlink_metadata(&other) {
                    Ok(found) if found.dev() == metadata.dev() && found.ino() == metadata.ino() => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!(
                                "{} and {} share one file. Write one of these files again as its own file.",
                                path.display(),
                                other.display()
                            ),
                        ));
                    },
                    Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                    _ => {},
                }
            }
        }
        let birth = metadata
            .created()
            .map_err(|_| Self::missing_birth(path))?
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let seconds = metadata.mtime();
        let inode = metadata.ino();
        let nanos = u32::try_from(metadata.mtime_nsec()).map_err(io::Error::other)?;
        let mark = match NonZeroU32::new(nanos) {
            Some(nanoseconds) => BirthMark::Linked {
                seconds,
                nanoseconds,
            },
            None => BirthMark::LinkedWholeSecond { seconds, inode },
        };
        Ok(Self::Linked { birth, inode, mark })
    }

    pub(super) fn missing_birth(path: &Path) -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "No birth time for {}. cargo-berth cannot work on this disk.",
                path.display()
            ),
        )
    }

    pub(crate) const fn mark(self) -> BirthMark {
        match self {
            Self::Main => BirthMark::Main,
            Self::Linked { mark, .. } => mark,
        }
    }

    pub(crate) fn entry(self, ledger: &Path) -> PathBuf {
        match self {
            Self::Main => ledger.join(MAIN),
            Self::Linked { birth, inode, .. } => ledger.join(CHECKOUTS).join(format!(
                "{}-{:09}-{inode}",
                birth.as_secs(),
                birth.subsec_nanos()
            )),
        }
    }
}

fn fraction<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<NonZeroU32, D::Error> {
    let value = NonZeroU32::deserialize(decoder)?;
    if value.get() >= 1_000_000_000 {
        return Err(serde::de::Error::custom("invalid fractional second"));
    }
    Ok(value)
}
