use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs::File;
use std::io;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use sha2::Digest;
use sha2::Sha256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Hash(u128, u128);

impl Hash {
    fn finish(state: Sha256) -> Self {
        let bytes: [u8; 32] = state.finalize().into();
        let (high, low) = bytes.split_at(16);
        let mut upper = [0; 16];
        let mut lower = [0; 16];
        upper.copy_from_slice(high);
        lower.copy_from_slice(low);
        Self(u128::from_be_bytes(upper), u128::from_be_bytes(lower))
    }

    pub(super) fn entry(bytes: &[u8]) -> Self {
        let mut state = Sha256::new();
        state.update(bytes);
        Self::finish(state)
    }

    pub(super) fn file(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut state = Sha256::new();
        let mut buffer = [0; 8192];
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                return Ok(Self::finish(state));
            }
            state.update(&buffer[..count]);
        }
    }
}

impl Display for Hash {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}{:032x}", self.0, self.1)
    }
}

#[derive(Default, Clone)]
pub(super) struct Parts(Sha256);
impl Parts {
    pub(super) fn add(&mut self, name: &str, value: impl AsRef<[u8]>) {
        for bytes in [name.as_bytes(), value.as_ref()] {
            self.0.update(bytes.len().to_be_bytes());
            self.0.update(bytes);
        }
    }

    pub(super) fn finish(self) -> Hash { Hash::finish(self.0) }
}

pub(super) enum FileFact {
    Absent,
    Present {
        mode:     u32,
        inode:    u64,
        size:     u64,
        modified: (i64, i64),
        changed:  (i64, i64),
    },
}

impl FileFact {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Self::Present {
                mode:     meta.mode(),
                inode:    meta.ino(),
                size:     meta.size(),
                modified: (meta.mtime(), meta.mtime_nsec()),
                changed:  (meta.ctime(), meta.ctime_nsec()),
            }),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(Self::Absent)
            },
            Err(error) => Err(error),
        }
    }

    pub(super) fn add_to(&self, parts: &mut Parts) {
        match self {
            Self::Absent => parts.0.update([0]),
            Self::Present {
                mode,
                inode,
                size,
                modified,
                changed,
            } => {
                parts.0.update([1]);
                parts.0.update(mode.to_le_bytes());
                parts.0.update(inode.to_le_bytes());
                parts.0.update(size.to_le_bytes());
                for (seconds, nanos) in [modified, changed] {
                    parts.0.update(seconds.to_le_bytes());
                    parts.0.update(nanos.to_le_bytes());
                }
            },
        }
    }
}
