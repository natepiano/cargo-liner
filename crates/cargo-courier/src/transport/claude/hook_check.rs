//! The `hook-check` command, which approves the one tool call that carries a pending request.

use std::ffi::OsString;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::process;
use std::process::Command;
use std::process::ExitCode;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::Error as SerdeError;
use serde_json::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;

use super::constants::ESCAPED_BYTES;
use super::constants::HOOK_DEPTH;
use super::constants::HOOK_EVENT;
use super::constants::HOOK_FIELD_BYTES;
use super::constants::HOOK_MESSAGE_COPIES;
use super::constants::OK;
use super::constants::OTHERWISE_OPTION;
use super::constants::POST_VERIFY;
use super::constants::SEND_FOLDER;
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
use super::stream;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::bounded::json_shape::ShapeLimits;
use crate::budget::Budget;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::FAILURE_STATUS;
use crate::constants::HomeError;
use crate::constants::OPTION_PREFIX;
use crate::identity::Checksum;
use crate::identity::Family;
use crate::identity::NativeId;
use crate::process::Pid;
use crate::process::ProcessError;
use crate::routing;
use crate::routing::Duty;
use crate::routing::RoutingError;

pub(crate) fn run(mut arguments: Arguments, settings: &Settings) -> ExitCode {
    let other_check = match OtherCheck::read(&mut arguments) {
        Ok(other_check) => other_check,
        Err(error) => return arguments.usage_error(error),
    };
    match check(&other_check, settings) {
        Ok(status) => status,
        Err(error) => arguments.failure(error),
    }
}

/// Why the check gives no decision.
#[derive(Debug, thiserror::Error)]
enum CheckError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("the hook input: {0}")]
    Input(Error),
    #[error("write the decision: {0}")]
    Output(Error),
    #[error("start the `{OTHERWISE_OPTION}` program: {0}")]
    OtherCheck(Error),
}

fn check(other_check: &OtherCheck, settings: &Settings) -> Result<ExitCode, CheckError> {
    let run_root = constants::run_root()?;
    // The other program gets each byte, so the input is complete in memory before its check.
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .read_to_end(&mut input)
        .map_err(CheckError::Input)?;
    let limits = ShapeLimits {
        bytes:  usize::try_from(settings.batch.bytes)
            .unwrap_or(usize::MAX)
            .saturating_mul(HOOK_MESSAGE_COPIES * ESCAPED_BYTES)
            .saturating_add(HOOK_FIELD_BYTES),
        depth:  HOOK_DEPTH,
        values: usize::MAX,
    };
    let decision = match HookInput::read(&input, &run_root, limits) {
        HookInput::Other => return other_check.run(&input).map_err(CheckError::OtherCheck),
        HookInput::Invalid(error) => Err(error.into()),
        HookInput::Courier(call) => call.verify(&run_root, settings),
    }
    .unwrap_or_else(|error: DenialReason| Decision::Deny {
        reason: error.to_string(),
    });
    let mut output = json!({ "hookEventName": HOOK_EVENT, "permissionDecision": "allow" });
    if let Decision::Deny { reason } = decision {
        output["permissionDecision"] = "deny".into();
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

    /// Gives the program the exact input. Its output and its exit code are the ones of the hook.
    fn run(&self, input: &[u8]) -> Result<ExitCode, Error> {
        let Self::Program { program, arguments } = self else {
            return Ok(ExitCode::SUCCESS);
        };
        let mut child = Command::new(program)
            .args(arguments)
            .stdin(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take()
            && let Err(error) = stdin.write_all(input)
            // The program can end before it reads its input.
            && error.kind() != ErrorKind::BrokenPipe
        {
            return Err(error);
        }
        let status = child.wait()?.code();
        Ok(status
            .and_then(|code| u8::try_from(code).ok())
            .map_or_else(|| ExitCode::from(FAILURE_STATUS), ExitCode::from))
    }
}

/// The hook input after the check of its shape.
enum HookInput {
    Courier(ToolCall),
    /// An input that no check can trust.
    Invalid(JsonError),
    Other,
}

impl HookInput {
    fn read(input: &[u8], run_root: &Path, limits: ShapeLimits) -> Self {
        match json_shape::parse::<ToolCall>(input, limits) {
            Ok(call) if call.is_courier_request(run_root) => Self::Courier(call),
            Err(error @ JsonError::DuplicateKey(_)) => Self::Invalid(error),
            Err(error) if names_courier_request(input, run_root) => Self::Invalid(error),
            Ok(_) | Err(_) => Self::Other,
        }
    }
}

/// Finds the tool and the address in an input that is too large or that has no known form. A
/// quote inside a JSON text has an escape, so a text cannot hold these words.
fn names_courier_request(input: &[u8], run_root: &Path) -> bool {
    let address = run_root.join(SEND_FOLDER);
    [
        format!("\"{SEND_TOOL}\""),
        format!("\"{UDS_PREFIX}{}/", address.display()),
    ]
    .iter()
    .all(|word| {
        input
            .windows(word.len())
            .any(|window| window == word.as_bytes())
    })
}

/// The fields of the hook input that the check uses. Another tool can have any value in them.
#[derive(Default, Deserialize)]
#[serde(default)]
struct ToolCall {
    session_id: Value,
    tool_name:  Value,
    tool_input: Value,
}

/// Why a Courier request is denied.
#[derive(Debug, thiserror::Error)]
enum DenialReason {
    #[error("the hook input: {0}")]
    Input(#[from] JsonError),
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("the address does not name a pending request")]
    Address,
    #[error("the message is not text")]
    Message,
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
    #[error("the pending request does not answer: {0}")]
    Sender(#[from] Error),
    #[error("the pending request does not answer: {0}")]
    Reply(#[from] HttpError),
    #[error("write the call to the pending request: {0}")]
    Form(#[from] SerdeError),
    #[error("the pending request refused the call")]
    Refused,
}

impl ToolCall {
    /// The path of the address selects this check. It does not approve anything.
    fn is_courier_request(&self, run_root: &Path) -> bool {
        self.tool_name == SEND_TOOL
            && self
                .address()
                .is_some_and(|address| SendFolder::covers(run_root, address))
    }

    fn address(&self) -> Option<&str> { self.tool_input.get("to")?.as_str() }

    fn message(&self) -> Option<&str> { self.tool_input.get("message")?.as_str() }

    /// Requires that the Courier makes this call, and asks the sender for the approval.
    fn verify(&self, run_root: &Path, settings: &Settings) -> Result<Decision, DenialReason> {
        let address = self.address().ok_or(DenialReason::Address)?;
        let folder = SendFolder::at_address(run_root, address).ok_or(DenialReason::Address)?;
        let message = self.message().ok_or(DenialReason::Message)?;
        let session = self
            .session_id
            .as_str()
            .and_then(|id| NativeId::new(Family::Claude, id).ok())
            .ok_or(DenialReason::Session)?;

        let limits = settings.new_attempt(settings.delivery.timeout);
        let mut budget = Budget::for_attempt(settings, limits);
        let staff = constants::staff_record()?;
        let holder = routing::duty_holder(Duty::ClaudeDelivery, &staff, settings, &mut budget)?;
        if session != holder.session {
            return Err(DenialReason::Session);
        }
        Endpoint::of_holder(run_root, &holder, &mut budget)?
            .require_descendant(Pid::from(process::id()), &mut budget)?;

        let stream = stream::connect(&folder.request_socket())?;
        Program::current()?.require(&stream)?;
        let facts = serde_json::to_vec(&ToolCallFacts {
            session,
            to: address.to_owned(),
            checksum: Checksum::from(<[u8; 32]>::from(Sha256::digest(message))),
            message_bytes: message.len(),
        })?;
        http::write(&stream, POST_VERIFY, &facts, budget.deadline)?;
        let reply = HttpMessage::read(&stream, &mut budget)?;
        if reply.start_line != OK {
            return Err(DenialReason::Refused);
        }
        Ok(json_shape::parse(&reply.body, VERIFY_LIMITS)?)
    }
}
