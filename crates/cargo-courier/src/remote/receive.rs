//! The `receive` command, which does one request of another machine.

use std::io;
use std::io::BufReader;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Stdin;
use std::io::Write;
use std::process::ExitCode;
use std::string::FromUtf8Error;

use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::io as system_io;

use super::answer;
use super::answer::Answer;
use super::constants::LINE_LIMITS;
use super::constants::PROTOCOL_VERSION;
use super::line;
use super::protocol;
use super::protocol::Action;
use super::protocol::Mail;
use super::protocol::Reply;
use super::protocol::Request;
use crate::address::Address;
use crate::address::AddressError;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::Admitted;
use crate::mailbox::ResultQuery;
use crate::message::Timestamp;
use crate::outcome::Outcome;
use crate::routing;
use crate::routing::RoutingError;
use crate::stream;

/// Why a request got no result of a mailbox. Nothing is stored.
#[derive(Debug, thiserror::Error)]
enum RequestError {
    #[error("the header cannot be read")]
    Header(#[source] ReadError),
    #[error("the header is not in the known form")]
    Form(#[from] JsonError),
    #[error("the request has protocol version {0}, and this program has {PROTOCOL_VERSION}")]
    ProtocolVersion(u64),
    #[error("the sender has settings version {sender}, and this machine has {receiver}")]
    SettingsVersion { sender: u64, receiver: u64 },
    #[error("the clocks of the two machines differ too much")]
    ClockSkew,
    #[error("the header has the text of the message")]
    TextInHeader,
    #[error("the text of the message cannot be read")]
    Text(#[source] ReadError),
    #[error("the text of the message does not have its checksum")]
    Checksum,
    #[error("the text of the message is not UTF-8")]
    NotText(#[from] FromUtf8Error),
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error(transparent)]
    Routing(#[from] RoutingError),
    #[error("`{0}` is another recipient on this machine")]
    OtherRecipient(String),
}

impl From<RequestError> for Answer {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::Routing(ref cause) if cause.outcome() == Outcome::Failed => {
                Self::Failed {
                    detail: answer::detail(error),
                }
            },
            error => Self::Refused {
                detail: answer::detail(error),
            },
        }
    }
}

/// The standard input, whose reads end at a deadline.
struct TimedInput {
    input:    Stdin,
    deadline: Deadline,
}

impl Read for TimedInput {
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        let mut inputs = [PollFd::new(&self.input, PollFlags::IN)];
        while inputs[0].revents().is_empty() {
            stream::wait(&mut inputs, &self.deadline)?;
        }
        Ok(system_io::read(&self.input, buffer)?)
    }
}

/// Writes the ready line, does the request and writes the reply. The answer is in the reply, so the
/// exit code tells only about the reply.
pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    if let Err(error) = arguments.read(&[]).and_then(|read| read.no_words()) {
        return arguments.usage_error(error);
    }
    match serve(settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format!("write the reply: {error}")),
    }
}

fn serve(settings: &Settings) -> IoResult<()> {
    let mut output = io::stdout().lock();
    writeln!(output, "{}", protocol::ready_line())?;
    output.flush()?;
    let limits = settings.new_attempt(settings.delivery.timeout);
    let mut budget = Budget::for_attempt(settings, limits);
    let mut input = BufReader::new(TimedInput {
        input:    io::stdin(),
        deadline: budget.deadline,
    });
    let (id, answer) = match read_request(&mut input, &mut budget) {
        Ok(request) => (
            Some(request.action.id()),
            perform(request, &mut input, &mut budget, settings).unwrap_or_else(Answer::from),
        ),
        Err(error) => (None, error.into()),
    };
    output.write_all(&protocol::to_line(&Reply {
        version: PROTOCOL_VERSION,
        id,
        answer,
        bytes_read: budget.reads.used(),
    })?)
}

fn read_request(
    input: &mut BufReader<TimedInput>,
    budget: &mut Budget,
) -> Result<Request, RequestError> {
    let line = line::read_line(input, budget).map_err(RequestError::Header)?;
    Ok(json_shape::parse(&line, LINE_LIMITS)?)
}

/// Does the request inside the budget of its sender.
fn perform(
    request: Request,
    input: &mut BufReader<TimedInput>,
    budget: &mut Budget,
    settings: &Settings,
) -> Result<Answer, RequestError> {
    let now = Timestamp::now();
    request.check(now, settings)?;
    // The settings are in both budgets, so only the header moves to the new one.
    let header_bytes = budget.reads.used().saturating_sub(settings.bytes_read);
    *budget = Budget::for_attempt(settings, request.remaining);
    budget.reads.debit(header_bytes);
    input.get_mut().deadline = budget.deadline;

    match request.action {
        Action::New(mail) => {
            let admit_request = mail.read_text(input, budget, settings)?;
            Ok(admit(&admit_request, now, budget, settings)?
                .map_or_else(Answer::from, Answer::from))
        },
        Action::Retry(mail) => {
            let admit_request = mail.read_text(input, budget, settings)?;
            Ok(match admit(&admit_request, now, budget, settings)? {
                Err(AdmitRefusal::Expired) => {
                    stored_result(&ResultQuery::from(&admit_request.message), budget, settings)
                },
                result => result.map_or_else(Answer::from, Answer::from),
            })
        },
        Action::Status(query) => Ok(stored_result(&query, budget, settings)),
    }
}

impl Request {
    fn check(&self, now: Timestamp, settings: &Settings) -> Result<(), RequestError> {
        if self.version != PROTOCOL_VERSION {
            return Err(RequestError::ProtocolVersion(self.version));
        }
        if self.settings_version != settings.version {
            return Err(RequestError::SettingsVersion {
                sender:   self.settings_version,
                receiver: settings.version,
            });
        }
        // One of the two is zero.
        let skew = now
            .since(self.sender_clock)
            .max(self.sender_clock.since(now));
        if skew > settings.clock_skew {
            return Err(RequestError::ClockSkew);
        }
        Ok(())
    }
}

impl Mail {
    /// Reads the text after the header and gives it to the message. A text that is too large gets
    /// no read.
    fn read_text(
        self,
        input: &mut BufReader<TimedInput>,
        budget: &mut Budget,
        settings: &Settings,
    ) -> Result<AdmitRequest, RequestError> {
        let mut admit_request = self.admit_request;
        if !admit_request.message.body.is_empty() {
            return Err(RequestError::TextInHeader);
        }
        let length = bounded::check_length(self.body_bytes, settings.body_bytes)
            .map_err(RequestError::Text)?;
        let text = bounded::read_capped(input.take(self.body_bytes), length, budget)
            .map_err(RequestError::Text)?;
        if text.len() < length {
            let error = Error::from(ErrorKind::UnexpectedEof);
            return Err(RequestError::Text(error.into()));
        }
        if Checksum::of(&text) != self.body_checksum {
            return Err(RequestError::Checksum);
        }
        admit_request.message.body = String::from_utf8(text)?;
        Ok(admit_request)
    }
}

/// Stores the message when its address names the same recipient on this machine.
fn admit(
    admit_request: &AdmitRequest,
    now: Timestamp,
    budget: &mut Budget,
    settings: &Settings,
) -> Result<Result<Admitted, AdmitRefusal>, RequestError> {
    let message = &admit_request.message;
    let address = Address::try_from(message.to.as_str())?;
    let recipient = routing::resolve_here(&address, settings, budget)?;
    if recipient.bound != message.recipient {
        return Err(RequestError::OtherRecipient(message.to.clone()));
    }
    Ok(mailbox::admit(admit_request, now, settings, budget))
}

/// A mailbox that cannot be read proves nothing about the message, so its result is unknown.
fn stored_result(query: &ResultQuery, budget: &mut Budget, settings: &Settings) -> Answer {
    mailbox::stored_result(query, settings, budget).map_or_else(Answer::unknown, Answer::from)
}
