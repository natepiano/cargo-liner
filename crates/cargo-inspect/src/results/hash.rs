use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs::File;
use std::io;
use std::io::Read;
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
