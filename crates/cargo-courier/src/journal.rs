//! Report undelivered program mail when the alert holder cannot receive it.

use std::io;
use std::io::Write;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixDatagram;
use std::path::Path;

#[cfg(target_os = "linux")]
use crate::constants::PROGRAM;
use crate::message::SenderKind;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::phone_alert;

pub(crate) const SOCKET: &str = "/run/systemd/journal/socket";

pub(crate) fn error(socket: &Path, text: &str) {
    destination(socket, &outcome::one_line(text), &mut io::stderr().lock());
}

pub(crate) fn report(
    socket: &Path,
    sender: SenderKind<'_>,
    to: &str,
    problem: &Problem,
    text: &str,
) -> (Outcome, String) {
    let destination = destination(socket, text, &mut io::stderr().lock());
    if let SenderKind::Program(program) = sender {
        phone_alert::send(socket, program, to, problem);
    }
    problem.undelivered(destination)
}

fn destination(socket: &Path, text: &str, errors: &mut impl Write) -> &'static str {
    #[cfg(target_os = "linux")]
    if send(socket, text).is_ok() {
        return "in the system journal";
    }
    #[cfg(not(target_os = "linux"))]
    let _ = socket;
    if writeln!(errors, "{text}")
        .and_then(|()| errors.flush())
        .is_ok()
    {
        "on standard error"
    } else {
        "lost"
    }
}

#[cfg(target_os = "linux")]
fn send(socket: &Path, text: &str) -> io::Result<usize> {
    let mut data = format!("PRIORITY=3\nSYSLOG_IDENTIFIER={PROGRAM}\nMESSAGE\n").into_bytes();
    data.extend_from_slice(&(text.len() as u64).to_le_bytes());
    data.extend_from_slice(text.as_bytes());
    data.push(b'\n');
    let sender = UnixDatagram::unbound()?;
    sender.set_nonblocking(true)?;
    sender.send_to(&data, socket)
}

#[cfg(test)]
mod tests {
    use std::io;

    use tempfile::TempDir;

    #[test]
    fn a_failed_error_write_loses_the_text() -> io::Result<()> {
        let folder = TempDir::new()?;
        let mut full: &mut [u8] = &mut [];
        assert_eq!(
            super::destination(&folder.path().join("absent"), "report", &mut full),
            "lost"
        );
        Ok(())
    }
}
