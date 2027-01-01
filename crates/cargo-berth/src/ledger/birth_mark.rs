//! Production and the integration fixtures use the same registration mark.

use std::fs;
use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::checkout_names::CHECKOUTS;
use super::checkout_names::MAIN;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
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

/// The inode distinguishes registrations that Git creates in one clock tick.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Registration {
    Main,
    Linked {
        seconds:     i64,
        nanoseconds: u32,
        inode:       u64,
    },
}

impl Registration {
    pub(crate) fn linked(path: &Path) -> io::Result<Self> {
        Self::from_metadata(&fs::metadata(path)?)
    }

    pub(crate) fn from_metadata(metadata: &fs::Metadata) -> io::Result<Self> {
        if !metadata.is_file() {
            return Err(io::Error::other("commondir must be a file"));
        }
        Ok(Self::Linked {
            seconds:     metadata.mtime(),
            nanoseconds: u32::try_from(metadata.mtime_nsec()).map_err(io::Error::other)?,
            inode:       metadata.ino(),
        })
    }

    pub(crate) const fn mark(self) -> BirthMark {
        match self {
            Self::Main => BirthMark::Main,
            Self::Linked {
                seconds,
                nanoseconds,
                inode,
            } => match NonZeroU32::new(nanoseconds) {
                Some(nanoseconds) => BirthMark::Linked {
                    seconds,
                    nanoseconds,
                },
                None => BirthMark::LinkedWholeSecond { seconds, inode },
            },
        }
    }

    pub(crate) fn entry(self, ledger: &Path) -> PathBuf {
        match self {
            Self::Main => ledger.join(MAIN),
            Self::Linked {
                seconds,
                nanoseconds,
                inode,
            } => ledger
                .join(CHECKOUTS)
                .join(format!("{seconds}-{nanoseconds:09}-{inode}")),
        }
    }

    pub(super) fn from_entry(ledger: &Path, path: &Path) -> Option<Self> {
        let (time, inode) = path.file_name()?.to_str()?.rsplit_once('-')?;
        let (seconds, nanos) = time.rsplit_once('-')?;
        let registration = Self::Linked {
            seconds:     seconds.parse().ok()?,
            nanoseconds: nanos.parse().ok()?,
            inode:       inode.parse().ok()?,
        };
        (registration.entry(ledger) == path).then_some(registration)
    }

    pub(super) const fn time(self) -> (i64, u32) {
        match self {
            Self::Linked {
                seconds,
                nanoseconds,
                ..
            } => (seconds, nanoseconds),
            Self::Main => (0, 0),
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
