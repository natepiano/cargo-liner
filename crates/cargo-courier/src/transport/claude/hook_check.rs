//! The `hook-check` command, which approves the one tool call that carries a pending request.

use std::ffi::OsString;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::Command;
use std::process::ExitCode;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::Error as SerdeError;
use serde_json::Value;
use serde_json::json;

use super::constants::ADDRESS_FIELD;
use super::constants::ALLOW;
use super::constants::DENY;
use super::constants::HOOK_EVENT;
use super::constants::HOOK_INPUT_BYTES;
use super::constants::HOOK_LIMITS;
use super::constants::HOOK_TIMEOUT;
use super::constants::MESSAGE_FIELD;
use super::constants::OK;
use super::constants::OTHERWISE_OPTION;
use super::constants::POST_VERIFY;
use super::constants::SEND_TOOL;
use super::constants::UDS_PREFIX;
use super::constants::VERIFY_LIMITS;
use super::endpoint::Endpoint;
use super::endpoint::EndpointError;
use super::http;
use super::http::HttpError;
use super::http::HttpMessage;
use super::peer::PeerError;
use super::peer::Program;
use super::request::Decision;
use super::request::SendFolder;
use super::request::ToolCallFacts;
use crate::bounded;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::OPTION_PREFIX;
use crate::constants::PROGRAM;
use crate::identity::Checksum;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::routing;
use crate::routing::Duty;
use crate::routing::RoutingError;
use crate::stream;

/// Each failure gives the status of a refusal. Claude stops a tool call only at that status or at
/// a denial, and it gives the text of the standard error to the model.
pub(crate) fn run(mut arguments: Arguments) -> ExitCode {
    let result = OtherCheck::read(&mut arguments)
        .map_err(CheckError::from)
        .and_then(|other_check| check(&other_check));
    result.unwrap_or_else(|error| {
        let error = anyhow::Error::from(error);
        arguments.usage_error(format_args!(
            "{error:#}. The other way to send the text is `{PROGRAM} send`."
        ))
    })
}

/// Why the check gives no decision.
#[derive(Debug, thiserror::Error)]
enum CheckError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("read the hook input")]
    Input(#[source] Error),
    #[error("write the decision")]
    Output(#[source] Error),
    #[error("start the `{OTHERWISE_OPTION}` program")]
    Start(#[source] Error),
    #[error("give the input to the `{OTHERWISE_OPTION}` program")]
    OtherCheck(#[source] Error),
    #[error("a signal ended the `{OTHERWISE_OPTION}` program")]
    Stopped,
}

/// Decides about a call to the socket of a request. Each other call needs neither the home folder
/// nor a file of this program.
fn check(other_check: &OtherCheck) -> Result<ExitCode, CheckError> {
    // The other program gets each byte, so the input is complete in memory before its check.
    let mut input = Vec::new();
    let result = io::stdin()
        .lock()
        .take(HOOK_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut input);
    // After an error, the input has the bytes that came before it.
    bounded::count_read(input.len());
    result.map_err(CheckError::Input)?;
    let decision = match HookInput::read(&input)? {
        HookInput::Other => return other_check.run(&input),
        HookInput::Invalid(error) => Err(error.into()),
        HookInput::Courier { run_root, call } => {
            let settings = cli::load_settings()?;
            call.verify(&run_root, &constants::staff_record()?, &settings)
        },
    }
    .unwrap_or_else(|error: DenialError| Decision::Deny {
        reason: format!("{:#}", anyhow::Error::from(error)),
    });
    let mut output = json!({ "hookEventName": HOOK_EVENT, "permissionDecision": ALLOW });
    if let Decision::Deny { reason } = decision {
        output["permissionDecision"] = DENY.into();
        output["permissionDecisionReason"] = reason.into();
    }
    writeln!(
        io::stdout().lock(),
        "{}",
        json!({ "hookSpecificOutput": output })
    )
    .map_err(CheckError::Output)?;
    Ok(ExitCode::SUCCESS)
}

/// What checks a tool call that is not a Courier request.
enum OtherCheck {
    Nothing,
    Program {
        program:   OsString,
        arguments: Vec<OsString>,
    },
}

impl OtherCheck {
    fn read(arguments: &mut Arguments) -> Result<Self, ArgumentError> {
        let Some(option) = arguments.take_word() else {
            return Ok(Self::Nothing);
        };
        if option != OTHERWISE_OPTION {
            let option = option.to_string_lossy().into_owned();
            return Err(if option.starts_with(OPTION_PREFIX) {
                ArgumentError::UnknownOption(option)
            } else {
                ArgumentError::UnexpectedWord(option)
            });
        }
        let program = arguments
            .take_word()
            .ok_or(ArgumentError::MissingValue(OTHERWISE_OPTION))?;
        Ok(Self::Program {
            program,
            arguments: std::iter::from_fn(|| arguments.take_word()).collect(),
        })
    }

    /// Gives the program the exact input. Its output and its exit status are the ones of the hook.
    fn run(&self, input: &[u8]) -> Result<ExitCode, CheckError> {
        let Self::Program { program, arguments } = self else {
            return Ok(ExitCode::SUCCESS);
        };
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(CheckError::Start)?;
        let written = child
            .stdin
            .take()
            .map_or(Ok(()), |mut stdin| stdin.write_all(input));
        finish(&mut child, written)
    }
}

/// The hook input after the check of its shape and of its address.
enum HookInput {
    /// A call to a socket in the folder `run_root`.
    Courier {
        run_root: PathBuf,
        call:     SocketCall,
    },
    /// An input that no check can trust.
    Invalid(JsonError),
    Other,
}

impl HookInput {
    fn read(input: &[u8]) -> Result<Self, HomeError> {
        match json_shape::parse::<ToolCall>(input, HOOK_LIMITS) {
            Ok(call) => {
                let Some(call) = call.socket_call() else {
                    return Ok(Self::Other);
                };
                let run_root = constants::run_root()?;
                Ok(if SendFolder::covers(&run_root, &call.address) {
                    Self::Courier { run_root, call }
                } else {
                    Self::Other
                })
            },
            Err(
                error @ (JsonError::TooLarge | JsonError::TooDeep | JsonError::DuplicateKey(_)),
            ) => Ok(Self::Invalid(error)),
            Err(error) if names_courier_request(input)? => Ok(Self::Invalid(error)),
            Err(_) => Ok(Self::Other),
        }
    }
}

/// Finds the tool and the address in an input that has no known form. A quote inside a JSON text
/// has an escape, so a text cannot hold these words.
fn names_courier_request(input: &[u8]) -> Result<bool, HomeError> {
    let has = |word: String| {
        input
            .windows(word.len())
            .any(|window| window == word.as_bytes())
    };
    if !has(format!("\"{SEND_TOOL}\"")) || !has(format!("\"{UDS_PREFIX}")) {
        return Ok(false);
    }
    let run_root = constants::run_root()?;
    Ok(has(format!("\"{UDS_PREFIX}{}/", run_root.display())))
}

/// The fields of the hook input that the check uses. Another tool can have any value in them.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ToolCall {
    session_id: Value,
    tool_name:  Value,
    tool_input: Value,
}

impl ToolCall {
    /// The call, if it sends a text to the address of a socket.
    fn socket_call(mut self) -> Option<SocketCall> {
        let mut text = |field: &str| match self.tool_input.get_mut(field)?.take() {
            Value::String(text) => Some(text),
            _ => None,
        };
        let address = text(ADDRESS_FIELD).filter(|address| address.starts_with(UDS_PREFIX))?;
        let message = text(MESSAGE_FIELD)?;
        (self.tool_name == SEND_TOOL).then_some(SocketCall {
            session_id: self.session_id,
            address,
            message,
        })
    }
}

/// A tool call that sends a text to the address of a socket.
struct SocketCall {
    session_id: Value,
    address:    String,
    message:    String,
}

impl SocketCall {
    /// Requires that the Courier makes this call, and asks the sender for the approval.
    fn verify(
        self,
        run_root: &Path,
        staff: &Path,
        settings: &Settings,
    ) -> Result<Decision, DenialError> {
        let folder = SendFolder::at_address(run_root, &self.address).ok_or(DenialError::Address)?;
        let session = self
            .session_id
            .as_str()
            .and_then(|id| NativeId::new(Family::Claude, id).ok())
            .ok_or(DenialError::Session)?;

        let limits = settings.new_attempt(settings.delivery.timeout.min(HOOK_TIMEOUT));
        let mut budget = Budget::for_attempt(settings, limits);
        let holder = routing::duty_holder(Duty::ClaudeDelivery, staff, settings, &mut budget)?;
        if session != holder.session {
            return Err(DenialError::Session);
        }
        Endpoint::of_holder(run_root, &holder, &mut budget)?
            .require_descendant(Pid::from(process::id()), &mut budget)?;

        let stream = stream::connect(&folder.request_socket())?;
        Program::current()?.require(&stream)?;
        let facts = serde_json::to_vec(&ToolCallFacts {
            session,
            to: self.address,
            checksum: Checksum::of(&self.message),
            message_bytes: self.message.len(),
        })?;
        http::write(&stream, POST_VERIFY, &facts, budget.deadline)?;
        let reply = HttpMessage::read(&stream, &mut budget)?;
        if reply.start_line != OK {
            return Err(DenialError::Refused);
        }
        Ok(json_shape::parse(&reply.body, VERIFY_LIMITS)?)
    }
}

/// Why a Courier request is denied.
#[derive(Debug, thiserror::Error)]
enum DenialError {
    #[error("the hook input")]
    Input(#[from] JsonError),
    #[error("the address does not name a pending request")]
    Address,
    #[error("the tool call is not from the conversation of the Courier")]
    Session,
    #[error(transparent)]
    Duty(#[from] RoutingError),
    #[error(transparent)]
    Endpoint(#[from] EndpointError),
    #[error(transparent)]
    Peer(#[from] PeerError),
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("the pending request does not answer")]
    Sender(#[from] Error),
    #[error("the pending request does not answer")]
    Reply(#[from] HttpError),
    #[error("write the call to the pending request")]
    Form(#[from] SerdeError),
    #[error("the pending request refused the call")]
    Refused,
}

/// Waits for the end of `child`, also after its input was not `written`.
fn finish(child: &mut Child, written: IoResult<()>) -> Result<ExitCode, CheckError> {
    let status = child.wait().map_err(CheckError::OtherCheck)?;
    match written {
        // The program can end before it reads its input.
        Err(error) if error.kind() != ErrorKind::BrokenPipe => Err(CheckError::OtherCheck(error)),
        _ => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map(ExitCode::from)
            .ok_or(CheckError::Stopped),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::Error;
    use std::process::Command;
    use std::process::Stdio;

    use super::CheckError;

    #[test]
    fn a_write_error_waits_for_the_other_program() {
        let mut child = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let result = super::finish(&mut child, Err(Error::other("a")));
        assert!(matches!(result, Err(CheckError::OtherCheck(_))));
        assert!(child.try_wait().unwrap().is_some());
    }
}
