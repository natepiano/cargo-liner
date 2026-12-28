//! The `receive` command, which does one request of another machine.

use std::io;
use std::io::BufReader;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Stdin;
use std::io::Write;
use std::process::ExitCode;

use rustix::event::PollFd;
use rustix::event::PollFlags;
use rustix::io as system_io;

use super::answer::Answer;
use super::constants::LINE_LIMITS;
use super::constants::PROTOCOL_VERSION;
use super::line;
use super::protocol;
use super::protocol::Action;
use super::protocol::Mail;
use super::protocol::Reply;
use super::protocol::Request;
use super::protocol::RequestError;
use crate::address::Address;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::RemainingBudget;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::Admitted;
use crate::mailbox::ResultQuery;
use crate::mailbox::SETTLEMENT_TIME;
use crate::message::Timestamp;
use crate::routing;
use crate::stream;

/// Why the receiver does not know what the sender wants.
#[derive(Debug, thiserror::Error)]
enum HeaderError {
    #[error("the header cannot be read")]
    Read(#[source] ReadError),
    #[error("the header is not in the known form")]
    Form(#[from] JsonError),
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
            perform(request, &mut input, &mut budget, settings),
        ),
        // An unreadable header names no action, and it can be a retry.
        Err(error) => (None, Answer::unknown(error)),
    };
    output.write_all(&protocol::to_line(&Reply {
        version: PROTOCOL_VERSION,
        id,
        answer,
        // The buffer can have a part of a text that no reader took.
        bytes_read: budget.reads.used() + input.buffer().len() as u64,
    })?)
}

fn read_request(
    input: &mut BufReader<TimedInput>,
    budget: &mut Budget,
) -> Result<Request, HeaderError> {
    let line = line::read_line(input, budget).map_err(HeaderError::Read)?;
    Ok(json_shape::parse(&line, LINE_LIMITS)?)
}

/// Does the request and gives its answer.
fn perform(
    request: Request,
    input: &mut BufReader<TimedInput>,
    budget: &mut Budget,
    settings: &Settings,
) -> Answer {
    *budget = sender_budget(request.remaining, budget, settings);
    input.get_mut().deadline = budget.deadline;

    let now = Timestamp::now();
    let checked = request.check(now, settings);
    match request.action {
        Action::New(mail) => checked
            .and_then(|()| admit(*mail, input, now, budget, settings))
            .map_or_else(Answer::from, Answer::from),
        Action::Retry(mail) => {
            let query = ResultQuery::from(&mail.admit_request.message);
            let admitted = checked.and_then(|()| admit(*mail, input, now, budget, settings));
            retry_answer(admitted, || stored_result(&query, budget))
        },
        // The question changes nothing, so it needs no equal versions and no equal clocks.
        Action::Status(query) => stored_result(&query, budget),
    }
}

/// The budget of the sender, inside the limits of this machine. The bytes of the header count
/// in it.
fn sender_budget(remaining: RemainingBudget, used: &Budget, settings: &Settings) -> Budget {
    let limits = settings.new_attempt(settings.delivery.remote_timeout);
    // The settings are in both budgets, so only the header moves to the new one.
    let header_bytes = used.reads.used().saturating_sub(settings.bytes_read);
    let mut budget = Budget::for_attempt(settings, remaining.within(limits));
    budget.deadline = budget.deadline.settled_within(SETTLEMENT_TIME);
    budget.reads.debit(header_bytes);
    budget
}

/// Reads the text and stores the message when its address names the same recipient on this machine.
fn admit(
    mail: Mail,
    input: &mut BufReader<TimedInput>,
    now: Timestamp,
    budget: &mut Budget,
    settings: &Settings,
) -> Result<Admitted, RequestError> {
    let admit_request = mail.read_text(input, budget, settings)?;
    let message = &admit_request.message;
    let address = Address::try_from(message.to.as_str())?;
    let recipient = routing::resolve_here(&address, settings, budget)?;
    if recipient.bound != message.recipient {
        return Err(RequestError::OtherRecipient(message.to.clone()));
    }
    Ok(mailbox::admit(&admit_request, now, settings, budget)?)
}

/// The answer to a repeated request. The first request can have stored the message, so an error
/// proves nothing, and the answer is the `stored` one. `InProgress` and `Unsettled` say more than
/// `stored`, because no result of the message can be read before its admission ends.
fn retry_answer(
    admitted: Result<Admitted, RequestError>,
    stored: impl FnOnce() -> Answer,
) -> Answer {
    match admitted {
        Ok(admitted) => admitted.into(),
        Err(RequestError::Admission(
            refusal @ (AdmitRefusal::InProgress | AdmitRefusal::Unsettled),
        )) => refusal.into(),
        Err(_) => stored(),
    }
}

/// A mailbox that cannot be read proves nothing about the message, so its result is unknown.
fn stored_result(query: &ResultQuery, budget: &mut Budget) -> Answer {
    mailbox::stored_result(query, budget).map_or_else(Answer::unknown, Answer::from)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use tempfile::TempDir;

    use super::AdmitRefusal;
    use super::Answer;
    use super::Budget;
    use super::Deadline;
    use super::RemainingBudget;
    use super::RequestError;
    use super::SETTLEMENT_TIME;
    use super::Settings;
    use super::retry_answer;
    use super::sender_budget;
    use crate::budget::tests;
    use crate::mailbox;

    fn request_deadline() -> Deadline {
        let folder = TempDir::new().unwrap();
        let settings = Settings::load(folder.path());
        let limits = settings.new_attempt(settings.delivery.remote_timeout);
        let used = Budget::for_attempt(&settings, limits);
        let clock = tests::controlled(Duration::ZERO).clock;
        let mut deadline = sender_budget(limits, &used, &settings).deadline;
        deadline.clock = clock;
        deadline
    }

    #[test]
    fn a_late_settlement_keeps_the_end_of_the_request() {
        let deadline = request_deadline();
        let end = tests::end(deadline);
        deadline
            .clock
            .advance(end.saturating_duration_since(deadline.clock.now()) + SETTLEMENT_TIME / 2);
        assert_eq!(
            tests::end(deadline.for_settlement(SETTLEMENT_TIME)),
            end + SETTLEMENT_TIME
        );
    }

    #[test]
    fn a_slow_store_leaves_only_the_rest_of_the_settlement_time() {
        mailbox::assert_received_withdrawals(request_deadline);
    }

    #[test]
    fn a_repeated_request_keeps_the_answer_of_an_admission_that_did_not_end() {
        let answer =
            |refusal| retry_answer(Err(RequestError::Admission(refusal)), || Answer::NoRecord);
        assert_eq!(answer(AdmitRefusal::InProgress), Answer::InProgress);
        assert_eq!(
            answer(AdmitRefusal::Unsettled),
            Answer::from(AdmitRefusal::Unsettled)
        );
        assert_eq!(answer(AdmitRefusal::ClockSkew), Answer::NoRecord);
    }

    #[test]
    fn a_sender_does_not_increase_the_limits_of_this_machine() {
        let folder = TempDir::new().unwrap();
        let settings = Settings::load(folder.path());
        let time = settings.delivery.remote_timeout;
        let own = Budget::for_attempt(&settings, settings.new_attempt(time));
        let of_sender =
            |bytes, time| sender_budget(RemainingBudget::new(bytes, time), &own, &settings);

        let large = of_sender(u64::MAX, Duration::MAX);
        assert_eq!(large.reads.remaining(), own.reads.remaining());
        assert!(large.deadline.remaining().unwrap() <= time);

        let small = of_sender(settings.bytes_read + 1, time / 2);
        assert_eq!(small.reads.remaining(), 1);
        assert!(small.deadline.remaining().unwrap() <= time / 2);
    }
}
