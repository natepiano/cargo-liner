//! A request to another machine through `ssh`.

use std::io::BufReader;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Result as IoResult;
use std::io::Write;
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::time::Duration;

use super::answer::Answer;
use super::constants::BATCH_MODE;
use super::constants::CONNECT_TIMEOUT;
use super::constants::LINE_BYTES;
use super::constants::LINE_LIMITS;
use super::constants::OPTION_END;
use super::constants::PROTOCOL_VERSION;
use super::constants::SETTINGS_VERSION;
use super::constants::SSH;
use super::constants::SSH_OPTION;
use super::line;
use super::protocol;
use super::protocol::Action;
use super::protocol::Reply;
use super::protocol::Request;
use crate::bounded::json_shape;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::RemainingBudget;
use crate::config::Settings;
use crate::constants::PROGRAM;
use crate::constants::RECEIVE;
use crate::identity::MachineName;
use crate::identity::MessageId;
use crate::message::Timestamp;
use crate::stream::TimedStream;

/// Why a request got no answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SshError {
    /// No byte of the request left this program.
    #[error("the request did not go to the other machine")]
    NotSent(#[source] Error),
    /// The other machine can have the complete request.
    #[error("no complete reply came from the other machine")]
    ReplyLost(#[source] Error),
}

/// A running `ssh` process. The drop ends it.
struct Connection {
    process: Child,
    /// The input and the output of the process.
    stream:  UnixStream,
}

impl Connection {
    /// Writes each part and then ends the input of the process.
    fn send(&self, parts: &[&[u8]], deadline: Deadline) -> IoResult<()> {
        let mut output = TimedStream::new(&self.stream, deadline);
        for part in parts {
            output.write_all(part)?;
        }
        self.stream.shutdown(Shutdown::Write)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// The program that connects to another machine.
#[derive(Debug)]
pub(crate) struct Ssh {
    program: PathBuf,
}

impl Ssh {
    /// Sends one request, with the text of its message after the header, and waits for the answer.
    pub(crate) fn call(
        &self,
        machine: &MachineName,
        mut action: Action,
        budget: &mut Budget,
        settings: &Settings,
    ) -> Result<Answer, SshError> {
        let deadline = budget.deadline.within(settings.delivery.remote_timeout);
        let connection = self.connect(machine, settings).map_err(SshError::NotSent)?;
        let mut input = BufReader::new(TimedStream::new(&connection.stream, deadline));
        expect_ready(&mut input, budget).map_err(SshError::NotSent)?;
        let id = action.id();
        let text = action.take_text();
        let header = header(action, &deadline, budget).map_err(SshError::NotSent)?;

        let sent = connection.send(&[&header, text.as_bytes()], deadline);
        // The receiver can answer before it reads the whole request, so a reply counts also after
        // an error of the write.
        match read_reply(&mut input, id, budget) {
            Ok(reply) => {
                budget.reads.debit(reply.bytes_read);
                Ok(reply.answer)
            },
            Err(error) => Err(SshError::ReplyLost(sent.err().unwrap_or(error))),
        }
    }

    fn connect(&self, machine: &MachineName, settings: &Settings) -> IoResult<Connection> {
        let (stream, other_end) = UnixStream::pair()?;
        stream.set_nonblocking(true)?;
        let connect_timeout = whole_seconds(settings.machines.connect_timeout);
        // The command ends with this statement and closes its two copies of the other end. Then the
        // end of the process ends the input.
        let process = Command::new(&self.program)
            .args([SSH_OPTION, BATCH_MODE, SSH_OPTION])
            .arg(format!("{CONNECT_TIMEOUT}{connect_timeout}"))
            .arg(machine.to_string())
            .args([OPTION_END, PROGRAM, RECEIVE])
            .stdin(OwnedFd::from(other_end.try_clone()?))
            .stdout(OwnedFd::from(other_end))
            .spawn()?;
        Ok(Connection { process, stream })
    }
}

impl Default for Ssh {
    /// The start of the process finds the program in `PATH`.
    fn default() -> Self {
        Self {
            program: PathBuf::from(SSH),
        }
    }
}

/// Requires the exact first line of `receive`. A login shell or a different version gives other
/// text.
fn expect_ready(input: &mut BufReader<TimedStream<'_>>, budget: &mut Budget) -> IoResult<()> {
    let line = line::read_line(input, budget).map_err(Error::other)?;
    let ready_line = protocol::ready_line();
    if line != ready_line.as_bytes() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            format!("the first line of the other machine is not `{ready_line}`"),
        ));
    }
    Ok(())
}

fn header(action: Action, deadline: &Deadline, budget: &Budget) -> IoResult<Vec<u8>> {
    let time_left = deadline
        .remaining()
        .map_err(|error| Error::new(ErrorKind::TimedOut, error))?;
    let header = protocol::to_line(&Request {
        version: PROTOCOL_VERSION,
        settings_version: SETTINGS_VERSION,
        sender_clock: Timestamp::now(),
        remaining: RemainingBudget::new(budget.reads.remaining(), time_left),
        action,
    })?;
    if header.len() > LINE_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("the header is larger than {LINE_BYTES} bytes"),
        ));
    }
    Ok(header)
}

/// Reads the reply about the message `id`.
fn read_reply(
    input: &mut BufReader<TimedStream<'_>>,
    id: MessageId,
    budget: &mut Budget,
) -> IoResult<Reply> {
    let line = line::read_line(input, budget).map_err(Error::other)?;
    let reply: Reply = json_shape::parse(&line, LINE_LIMITS).map_err(Error::other)?;
    if reply.version != PROTOCOL_VERSION || reply.id.is_some_and(|other| other != id) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "the reply is not about this request",
        ));
    }
    Ok(reply)
}

/// The seconds that `ssh` takes, which are whole.
fn whole_seconds(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() > 0)
}

/// The failures of a connection. Each script stands for `ssh`.
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::Action;
    use super::Answer;
    use super::BATCH_MODE;
    use super::CONNECT_TIMEOUT;
    use super::OPTION_END;
    use super::PROTOCOL_VERSION;
    use super::RECEIVE;
    use super::SSH;
    use super::SSH_OPTION;
    use super::Ssh;
    use super::SshError;
    use super::protocol;
    use crate::budget::Budget;
    use crate::budget::Deadline;
    use crate::budget::DeadlineError;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::config::Settings;
    use crate::constants::PROGRAM;
    use crate::identity::MachineName;
    use crate::remote::fixture;
    use crate::remote::fixture::ID;
    use crate::shared_fixture;

    const BODY: &str = "secret text";
    /// Sufficient time for a script that ends by itself.
    const LONG: Duration = Duration::from_secs(10);
    const OTHER_ID: &str = "01900000-0000-7000-8000-000000000002";
    /// The extension of the file with the script of the program.
    const SCRIPT: &str = "script";
    /// The time for a wait that only the deadline ends.
    const SHORT: Duration = Duration::from_millis(150);

    /// Writes the script that stands for `ssh`. Each script in `folder` has the same program,
    /// because macOS checks each new program at its first start, which is slow.
    fn ssh(folder: &Path, script: &str) -> Ssh {
        let program = folder.join(SSH);
        if !program.exists() {
            fs::write(&program, format!("#!/bin/sh\n. \"$0.{SCRIPT}\"\n")).unwrap();
            fs::set_permissions(&program, PermissionsExt::from_mode(0o700)).unwrap();
        }
        shared_fixture::replace_file(&program.with_extension(SCRIPT), script);
        Ssh { program }
    }

    fn call(folder: &Path, script: &str, time: Duration) -> Result<Answer, SshError> {
        call_program(&ssh(folder, script), Deadline::after(time))
    }

    /// Calls the program with a message that has the text `BODY`.
    fn call_program(ssh: &Ssh, deadline: Deadline) -> Result<Answer, SshError> {
        let action = Action::New(Box::new(fixture::mail(ID, BODY)));
        let mut budget = Budget {
            reads: ReadAllowance::new(1_024 * 1_024),
            deadline,
        };
        // The folder of the program has no settings file.
        let settings = Settings::load(ssh.program.parent().unwrap());
        let machine = MachineName::try_from("server").unwrap();
        ssh.call(&machine, action, &mut budget, &settings)
    }

    /// A reply about the message `id`, which the mailbox does not have.
    fn reply(id: &str) -> String {
        format!(r#"{{"v":{PROTOCOL_VERSION},"id":"{id}","result":"no_record","bytes_read":0}}"#)
    }

    #[test]
    fn a_connection_that_never_was_ready_got_no_request() {
        let folder = TempDir::new().unwrap();
        let input = folder.path().join("input");
        let ready_line = protocol::ready_line();
        // The scripts copy each byte that they get, so an early request is visible.
        let copy = format!(
            "while IFS= read -r line; do echo \"$line\" >> '{}'; done",
            input.display()
        );
        for (script, time) in [
            ("exit 255".to_owned(), LONG),
            (format!("echo '{{\"v\":1'\n{copy}"), LONG),
            (format!("echo other\n{copy}"), LONG),
            // The text of a login shell comes before the line.
            (format!("echo Welcome\necho '{ready_line}'\n{copy}"), LONG),
            (format!("echo '{ready_line}0'\n{copy}"), LONG),
            (
                format!(
                    r#": > "${{0%/*}}/waiting"
{copy}"#
                ),
                SHORT,
            ),
        ] {
            let result = if time == SHORT {
                let ssh = ssh(folder.path(), &script);
                let deadline = tests::controlled(time);
                tests::after_signal(folder.path(), deadline, time, || {
                    call_program(&ssh, deadline)
                })
            } else {
                call(folder.path(), &script, time)
            };
            assert!(
                matches!(result, Err(SshError::NotSent(_))),
                "{script}: {result:?}"
            );
            assert!(!input.exists(), "{script}");
        }

        let program = folder.path().join("absent");
        let result = call_program(&Ssh { program }, Deadline::after(LONG));
        assert!(matches!(result, Err(SshError::NotSent(_))), "{result:?}");
    }

    #[test]
    fn a_ready_connection_with_no_complete_reply_lost_it() {
        let folder = TempDir::new().unwrap();
        let ready = format!("echo '{}'", protocol::ready_line());
        for script in [
            format!("{ready}\nexit 255"),
            format!("{ready}\nwhile read -r line; do :; done"),
            format!("{ready}\nread -r line\nprintf '{{\"v\":1,'"),
            format!("{ready}\nread -r line\necho other"),
            // A reply about another message.
            format!("{ready}\nread -r line\necho '{}'", reply(OTHER_ID)),
        ] {
            let result = call(folder.path(), &script, LONG);
            assert!(
                matches!(result, Err(SshError::ReplyLost(_))),
                "{script}: {result:?}"
            );
        }
    }

    #[test]
    fn a_reply_that_never_comes_ends_at_the_deadline() {
        let folder = TempDir::new().unwrap();
        // The script reads the whole request and keeps its output open.
        let script = format!(
            "echo '{}'\nwhile read -r line; do :; done\n{}",
            protocol::ready_line(),
            tests::STOP,
        );
        let ssh = ssh(folder.path(), &script);
        let deadline = tests::controlled(SHORT);
        let result = tests::after_signal(folder.path(), deadline, SHORT, || {
            call_program(&ssh, deadline)
        });
        assert!(
            matches!(
                &result,
                Err(SshError::ReplyLost(error))
                    if error.to_string() == DeadlineError::Passed.to_string()
            ),
            "{result:?}"
        );
    }

    #[test]
    fn the_text_of_a_message_is_not_in_the_words() {
        let folder = TempDir::new().unwrap();
        let words = folder.path().join("words");
        let body = folder.path().join("body");
        let script = format!(
            "echo \"$*\" > '{}'\necho '{}'\nread -r line\nIFS= read -r body\n\
             printf '%s' \"$body\" > '{}'\n\
             echo '{}'",
            words.display(),
            protocol::ready_line(),
            body.display(),
            reply(ID)
        );
        assert_eq!(
            call(folder.path(), &script, LONG).unwrap(),
            Answer::NoRecord
        );
        assert_eq!(
            fs::read_to_string(words).unwrap(),
            format!(
                "{SSH_OPTION} {BATCH_MODE} {SSH_OPTION} {CONNECT_TIMEOUT}5 server {OPTION_END} \
                 {PROGRAM} {RECEIVE}\n"
            )
        );
        assert_eq!(fs::read_to_string(body).unwrap(), BODY);
    }
}
