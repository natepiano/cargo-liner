//! The identity of the peer of a local socket.

use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::Path;

use crate::budget::Budget;
use crate::process;
use crate::process::ProcessError;
use crate::process::ProcessIdentity;
use crate::stream;
use crate::transport::RouteError;

pub(super) fn at_socket(
    socket: &Path,
    budget: &mut Budget,
) -> Result<(UnixStream, ProcessIdentity), RouteError> {
    let stream = stream::connect(socket).map_err(|error| match error.kind() {
        // A server that ended can leave its socket.
        ErrorKind::NotFound | ErrorKind::ConnectionRefused => RouteError::NoServer,
        _ => error.into(),
    })?;
    let pid = process::peer(&stream)?;
    // Another user can put a socket at a path that has no server now. A program of this user can
    // read the mailboxes, so its name proves no more.
    process::require_own(pid).map_err(|error| match error {
        ProcessError::OtherUser(_) => RouteError::NoServer,
        error => error.into(),
    })?;
    let start = process::process_start(pid, budget)?;
    Ok((stream, ProcessIdentity { pid, start }))
}
