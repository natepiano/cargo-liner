//! Converts rewalk targets to and from request lines.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use thiserror::Error;

use crate::constants::REWALK_REQUEST;

/// The drives that a rewalk request selects.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RewalkTarget {
    /// Walk each drive.
    AllRoots,
    /// Walk the drive at this mount.
    OneRoot(PathBuf),
}

/// A request line that the service cannot parse.
#[derive(Debug, Error)]
#[error("unknown request")]
pub(super) struct InvalidRequestLineError;

/// A mount that would break the request line.
#[derive(Debug, Error)]
#[error("a root in a rewalk request cannot contain a newline")]
pub(super) struct RootWithNewlineError;

impl RewalkTarget {
    pub(super) fn parse(line: &[u8]) -> Result<Self, InvalidRequestLineError> {
        let rest = line
            .strip_suffix(b"\n")
            .and_then(|line| line.strip_prefix(REWALK_REQUEST.as_bytes()))
            .ok_or(InvalidRequestLineError)?;
        if rest.is_empty() {
            return Ok(Self::AllRoots);
        }
        rest.strip_prefix(b" ")
            .filter(|mount| !mount.is_empty())
            .map(|mount| Self::OneRoot(PathBuf::from(OsStr::from_bytes(mount))))
            .ok_or(InvalidRequestLineError)
    }

    pub(super) fn request_line(&self) -> Result<Vec<u8>, RootWithNewlineError> {
        let mut request = REWALK_REQUEST.as_bytes().to_vec();
        if let Self::OneRoot(drive) = self {
            let mount = drive.as_os_str().as_bytes();
            if mount.contains(&b'\n') {
                return Err(RootWithNewlineError);
            }
            request.push(b' ');
            request.extend_from_slice(mount);
        }
        request.push(b'\n');
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::RewalkTarget;

    #[test]
    fn each_request_line_is_read() {
        assert_eq!(
            RewalkTarget::parse(b"rewalk\n").ok(),
            Some(RewalkTarget::AllRoots)
        );
        assert_eq!(
            RewalkTarget::parse(b"rewalk /build\n").ok(),
            Some(RewalkTarget::OneRoot(PathBuf::from("/build")))
        );
        assert!(RewalkTarget::parse(b"rewalks\n").is_err());
        assert!(RewalkTarget::parse(b"stop\n").is_err());
        assert!(RewalkTarget::parse(b"").is_err());
        assert!(RewalkTarget::parse(b"rewalk /build").is_err());
        assert!(RewalkTarget::parse(b"rewalk \n").is_err());
    }
}
