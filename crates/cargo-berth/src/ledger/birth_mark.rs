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

impl BirthMark {
    pub(super) fn entry(self, ledger: &Path) -> PathBuf {
        match self {
            Self::Main => ledger.join(MAIN),
            Self::Linked {
                seconds,
                nanoseconds,
            } => ledger
                .join(CHECKOUTS)
                .join(format!("{seconds}-{nanoseconds:09}")),
            Self::LinkedWholeSecond { seconds, inode } => {
                ledger.join(CHECKOUTS).join(format!("{seconds}-i{inode}"))
            },
        }
    }

    pub(super) fn linked(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() {
            return Err(io::Error::other("commondir must be a file"));
        }
        let seconds = metadata.mtime();
        let nanos = u32::try_from(metadata.mtime_nsec()).map_err(io::Error::other)?;
        Ok(match NonZeroU32::new(nanos) {
            Some(nanoseconds) => Self::Linked {
                seconds,
                nanoseconds,
            },
            None => Self::LinkedWholeSecond {
                seconds,
                inode: metadata.ino(),
            },
        })
    }
}

fn fraction<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<NonZeroU32, D::Error> {
    let value = NonZeroU32::deserialize(decoder)?;
    if value.get() >= 1_000_000_000 {
        return Err(serde::de::Error::custom("invalid fractional second"));
    }
    Ok(value)
}
