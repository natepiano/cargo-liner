//! The commands of the Claude Courier.

#[path = "support/command_output.rs"]
mod command_output;
mod support;

use std::fs;
use std::fs::Permissions;
use std::io;
use std::io::Read;
use std::io::Write;
use std::iter;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;
use support::courier;
use support::courier_with;
use tempfile::Builder;
use tempfile::TempDir;

/// The end of a failure of the hook check.
const ADVICE: &str = ". The other way to send the text is `cargo-courier send`.\n";
const ENDPOINT_FILE: &str = "endpoint.json";
const FIRST_SESSION: Session = Session {
    id:     "c-1",
    folder: "a6f7ef47ee8dc84a",
};
/// The most levels of the input of the hook check.
const HOOK_DEPTH: usize = 128;
/// The largest input of the hook check.
const HOOK_INPUT_BYTES: usize = 18_907_136;
const LISTEN: &str = "listen";
const OTHERWISE: &str = "--otherwise";
/// The exit status of the program after `--otherwise`.
const OTHER_STATUS: i32 = 7;
const PEER_REFUSAL: &str = "cargo-courier listen: the peer runs a different program";
const PROGRAM: &str = env!("CARGO_BIN_EXE_cargo-courier");
/// The name of the folder of one request.
const REQUEST: &str = "00000000000070008000000000000000";
/// The folder of the sockets in the tests of the hook check. It does not exist.
const RUN_ROOT: &str = "/r/cargo-courier";
const RUNTIME_FOLDER: &str = "/r";
const RUNTIME_VARIABLE: &str = "XDG_RUNTIME_DIR";
const SECOND_SESSION: Session = Session {
    id:     "c-2",
    folder: "6260cd1bca682c8e",
};
const SESSIONS_VARIABLE: &str = "NOTIFIER_SESSIONS_DIR";
const SHELL: &str = "/bin/sh";
/// Starts the command of its arguments after it reads one line. A shell gives a background command
/// no input, so the command gets a copy of it.
const SHELL_SCRIPT: &str = r#"read -r line; exec 3<&0; "$0" "$@" <&3 & wait"#;
/// The exit status that stops a tool call.
const STOP_STATUS: i32 = 2;
/// The longest wait for a change of `listen`. A test that passes does not wait so long.
const WAIT_LIMIT: Duration = Duration::from_secs(30);
const WAKE_SOCKET: &str = "wake.sock";

/// A conversation of the Courier.
struct Session {
    /// The ID without its family.
    id:     &'static str,
    /// The first digits of the SHA-256 checksum of `id`, which name the folder of the endpoint.
    folder: &'static str,
}

/// A `listen` process that a test started. The drop ends it.
struct Listen {
    process: Child,
}

impl Listen {
    /// Closes the input and waits for the end of the process.
    fn finish(mut self) -> io::Result<Output> {
        drop(self.process.stdin.take());
        let status = self.wait()?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        if let Some(mut stream) = self.process.stdout.take() {
            stream.read_to_end(&mut stdout)?;
        }
        if let Some(mut stream) = self.process.stderr.take() {
            stream.read_to_end(&mut stderr)?;
        }
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    fn write_line(&mut self) -> io::Result<()> {
        let input = self.process.stdin.as_mut();
        input.ok_or(io::ErrorKind::BrokenPipe)?.write_all(b"\n")
    }

    /// Waits until `is_ready` gives true. The end of the process is an error.
    fn wait_for(&mut self, is_ready: impl Fn() -> bool) -> io::Result<()> {
        wait_until(|| {
            if let Some(status) = self.process.try_wait()? {
                return Err(io::Error::other(status.to_string()));
            }
            Ok(is_ready())
        })
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        let mut status = None;
        wait_until(|| {
            status = self.process.try_wait()?;
            Ok(status.is_some())
        })?;
        status.ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}

impl Drop for Listen {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// A folder that holds the sockets of `listen`. Its path leaves room for the path of a socket.
struct Runtime {
    folder: TempDir,
}

impl Runtime {
    fn new() -> io::Result<Self> {
        Ok(Self {
            folder: Builder::new().tempdir_in("/tmp")?,
        })
    }

    fn sessions(&self) -> PathBuf { self.folder.path().join("sessions") }

    /// Writes the session record of the process `pid`, as Claude does.
    fn write_record(&self, pid: u32, session: &Session) -> io::Result<()> {
        let record = json!({
            "pid": pid,
            "sessionId": session.id,
            "procStart": process_start(pid)?,
        });
        fs::create_dir_all(self.sessions())?;
        fs::write(
            self.sessions().join(format!("{pid}.json")),
            record.to_string(),
        )
    }

    fn run_root(&self) -> PathBuf { self.folder.path().join("cargo-courier") }

    fn endpoint_folder(&self, session: &Session) -> PathBuf {
        self.run_root().join("claude").join(session.folder)
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", self.folder.path())
            .env(RUNTIME_VARIABLE, self.folder.path())
            .env(SESSIONS_VARIABLE, self.sessions());
        command
    }

    /// Runs `listen --check` with an input that is not a pipe.
    fn check(&self, session: &Session) -> io::Result<Output> {
        self.command(PROGRAM)
            .args(["listen", "--check", "--session", session.id])
            .stdin(Stdio::null())
            .output()
    }

    /// Starts `listen` with this test as the Claude process of `session`. The process ends when the
    /// other end of its input closes.
    fn listen(&self, session: &Session, input: Stdio) -> io::Result<Listen> {
        self.write_record(process::id(), session)?;
        self.listen_without_record(session, input)
    }

    fn listen_without_record(&self, session: &Session, input: Stdio) -> io::Result<Listen> {
        let process = self
            .command(PROGRAM)
            .args(["listen", "--session", session.id])
            .stdin(input)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        Ok(Listen { process })
    }

    /// Starts a shell that starts `listen` after it reads one line.
    fn shell(&self, session: &Session) -> io::Result<Listen> {
        let process = self
            .command(SHELL)
            .args(["-c", SHELL_SCRIPT, PROGRAM])
            .args(["listen", "--session", session.id])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Listen { process })
    }

    /// `listen`, after the endpoint file exists.
    fn listening(&self, session: &Session, input: Stdio) -> io::Result<Listen> {
        let mut listen = self.listen(session, input)?;
        let endpoint = self.endpoint_folder(session).join(ENDPOINT_FILE);
        listen.wait_for(|| endpoint.exists())?;
        Ok(listen)
    }
}

/// The start of a process in the form of a session record.
#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> io::Result<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // The name of the process can have spaces. The start is field 22, and field 3 is the first one
    // after the name.
    text.rsplit(')')
        .next()
        .and_then(|fields| fields.split_ascii_whitespace().nth(19))
        .map(str::to_owned)
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// The start of a process in the form of a session record.
#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> io::Result<String> {
    let output = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Asks `is_done` again after a short time until it gives true.
fn wait_until(mut is_done: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    let start = Instant::now();
    while !is_done()? {
        if start.elapsed() > WAIT_LIMIT {
            return Err(io::ErrorKind::TimedOut.into());
        }
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

#[test]
fn the_check_accepts_a_live_listen_and_sends_no_wake() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let listen = runtime.listening(&FIRST_SESSION, Stdio::piped())?;
    let check = runtime.check(&FIRST_SESSION)?;
    assert!(check.status.success(), "{check:?}");
    assert_eq!(check.stdout, b"", "{check:?}");
    let stderr = String::from_utf8_lossy(&check.stderr);
    assert!(!stderr.contains("cargo-courier listen:"), "{stderr}");

    let output = listen.finish()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"", "{output:?}");
    Ok(())
}

#[test]
fn the_check_prints_its_reason_after_a_settings_fault() -> io::Result<()> {
    // The home folder has no settings file, and each absent file is a fault.
    let runtime = Runtime::new()?;
    let check = runtime.check(&FIRST_SESSION)?;
    command_output::assert_failure(
        &check,
        LISTEN,
        "the conversation of the Courier has no endpoint",
    );
    let stderr = String::from_utf8_lossy(&check.stderr);
    let lines: Vec<_> = stderr.lines().collect();
    let fault = lines
        .iter()
        .position(|line| line.starts_with("cargo-courier: send.conf: "));
    assert!(
        fault.is_some_and(|fault| fault + 1 < lines.len()),
        "{stderr}"
    );
    Ok(())
}

#[test]
fn the_check_refuses_a_live_process_that_is_not_the_courier() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let listen = runtime.listening(&FIRST_SESSION, Stdio::piped())?;
    let file = runtime.endpoint_folder(&FIRST_SESSION).join(ENDPOINT_FILE);
    let mut endpoint: Value = serde_json::from_slice(&fs::read(&file)?)?;
    // This process is live, but the endpoint has the start of an earlier process with its ID.
    assert_eq!(endpoint["pid"], process::id());
    endpoint["start"] = "1".into();
    fs::write(&file, endpoint.to_string())?;
    command_output::assert_failure(
        &runtime.check(&FIRST_SESSION)?,
        LISTEN,
        "the Courier process does not run",
    );
    assert!(listen.finish()?.status.success());
    Ok(())
}

#[test]
fn the_check_of_an_absent_endpoint_makes_no_folder() -> io::Result<()> {
    let runtime = Runtime::new()?;
    command_output::assert_failure(
        &runtime.check(&FIRST_SESSION)?,
        LISTEN,
        "the conversation of the Courier has no endpoint",
    );
    assert!(!runtime.run_root().exists());
    Ok(())
}

#[test]
fn the_check_refuses_a_listen_that_a_signal_ended() -> io::Result<()> {
    let runtime = Runtime::new()?;
    // The input stays open during the drop, so the files stay.
    let (_courier, input) = UnixStream::pair()?;
    drop(runtime.listening(&FIRST_SESSION, OwnedFd::from(input).into())?);
    command_output::assert_failure(
        &runtime.check(&FIRST_SESSION)?,
        LISTEN,
        "no `listen` process runs for the conversation of the Courier",
    );
    let folder = runtime.endpoint_folder(&FIRST_SESSION);
    assert!(folder.join(ENDPOINT_FILE).exists());
    Ok(())
}

#[test]
fn the_check_refuses_a_courier_process_that_ended() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let folder = runtime.endpoint_folder(&FIRST_SESSION);
    // The shell is the Courier process.
    let mut shell = runtime.shell(&FIRST_SESSION)?;
    runtime.write_record(shell.process.id(), &FIRST_SESSION)?;
    shell.write_line()?;
    shell.wait_for(|| folder.join(ENDPOINT_FILE).exists())?;
    assert!(runtime.check(&FIRST_SESSION)?.status.success());

    // `listen` continues, because its input stays open after the end of the shell.
    let input = shell.process.stdin.take();
    drop(shell);
    command_output::assert_failure(
        &runtime.check(&FIRST_SESSION)?,
        LISTEN,
        "the Courier process does not run",
    );
    assert!(folder.join(ENDPOINT_FILE).exists());

    drop(input);
    wait_until(|| Ok(!folder.exists()))
}

#[test]
fn a_shell_between_the_courier_and_listen_is_not_the_courier() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let folder = runtime.endpoint_folder(&FIRST_SESSION);
    runtime.write_record(process::id(), &FIRST_SESSION)?;
    let mut shell = runtime.shell(&FIRST_SESSION)?;
    shell.write_line()?;
    shell.wait_for(|| folder.join(ENDPOINT_FILE).exists())?;
    let endpoint: Value = serde_json::from_slice(&fs::read(folder.join(ENDPOINT_FILE))?)?;
    assert_eq!(endpoint["pid"], process::id());
    assert_eq!(endpoint["start"], process_start(process::id())?);
    assert!(runtime.check(&FIRST_SESSION)?.status.success());

    assert!(shell.finish()?.status.success());
    assert!(!folder.exists());
    Ok(())
}

#[test]
fn listen_refuses_a_parent_that_is_not_the_session() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let assert_refused = |reason: &str| -> io::Result<()> {
        let listen = runtime.listen_without_record(&FIRST_SESSION, Stdio::piped())?;
        command_output::assert_failure(&listen.finish()?, LISTEN, reason);
        assert!(!runtime.run_root().exists());
        Ok(())
    };
    assert_refused("no parent process of the command has a Claude session record")?;
    runtime.write_record(process::id(), &SECOND_SESSION)?;
    assert_refused(
        "the parent process of the command has the conversation `session:c-2`, not the one of \
         `--session`",
    )
}

#[test]
fn listen_owns_the_files_of_its_conversation() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let first = runtime.listening(&FIRST_SESSION, Stdio::piped())?;
    let other = runtime.listening(&SECOND_SESSION, Stdio::piped())?;
    let folder = runtime.endpoint_folder(&FIRST_SESSION);
    assert_eq!(folder.metadata()?.permissions().mode() & 0o777, 0o700);
    let endpoint: Value = serde_json::from_slice(&fs::read(folder.join(ENDPOINT_FILE))?)?;
    assert_eq!(endpoint["session"], format!("session:{}", FIRST_SESSION.id));
    assert_eq!(endpoint["pid"], process::id());
    assert_eq!(endpoint["wake_socket"], json!(folder.join(WAKE_SOCKET)));

    let second = runtime.listen(&FIRST_SESSION, Stdio::piped())?.finish()?;
    command_output::assert_failure(
        &second,
        LISTEN,
        "another process listens for this conversation",
    );
    assert!(folder.join(ENDPOINT_FILE).exists());

    assert!(first.finish()?.status.success());
    assert!(!folder.exists());
    let socket = runtime.endpoint_folder(&SECOND_SESSION).join(WAKE_SOCKET);
    assert!(socket.exists());
    assert!(other.finish()?.status.success());
    Ok(())
}

#[test]
fn listen_starts_again_for_the_same_conversation() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let ended = runtime.listening(&FIRST_SESSION, Stdio::piped())?;
    assert!(ended.finish()?.status.success());

    // The input stays open during the drop. Only the signal then ends the process, so its files
    // stay.
    let (_courier, input) = UnixStream::pair()?;
    let stopped = runtime.listening(&FIRST_SESSION, OwnedFd::from(input).into())?;
    drop(stopped);
    let folder = runtime.endpoint_folder(&FIRST_SESSION);
    assert!(folder.join(ENDPOINT_FILE).exists());

    let mut listen = runtime.listen(&FIRST_SESSION, Stdio::piped())?;
    let socket = folder.join(WAKE_SOCKET);
    listen.wait_for(|| UnixStream::connect(&socket).is_ok())?;
    assert!(listen.finish()?.status.success());
    assert!(!folder.exists());
    Ok(())
}

#[test]
fn listen_removes_the_folder_of_a_sender_that_ended() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let folder = runtime.run_root().join(REQUEST);
    fs::create_dir_all(&folder)?;
    drop(UnixListener::bind(folder.join("req"))?);
    let mut listen = runtime.listening(&FIRST_SESSION, Stdio::piped())?;
    listen.wait_for(|| !folder.exists())?;
    let output = listen.finish()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr
            .lines()
            .any(|line| line.starts_with("cargo-courier listen:")),
        "{stderr}"
    );

    // A folder that cannot be opened stays, and `listen` starts.
    fs::create_dir(&folder)?;
    fs::set_permissions(&folder, Permissions::from_mode(0o000))?;
    let output = runtime
        .listening(&FIRST_SESSION, Stdio::piped())?
        .finish()?;
    fs::set_permissions(&folder, Permissions::from_mode(0o700))?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        command_output::last_error_line(&output),
        "cargo-courier listen: the folder of a sender that ended stays: Permission denied (os \
         error 13)"
    );
    Ok(())
}

#[test]
fn listen_gives_no_line_for_another_program() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let listen = runtime.listening(&FIRST_SESSION, Stdio::piped())?;
    let request = runtime.run_root().join(REQUEST).join("req");
    let session = format!("session:{}", FIRST_SESSION.id);
    let wake = json!({ "v": 1, "session": session, "request_socket": request }).to_string();
    let socket = runtime.endpoint_folder(&FIRST_SESSION).join(WAKE_SOCKET);
    let mut stream = UnixStream::connect(socket)?;
    // `listen` can close the connection before the write.
    let _ = stream.write_all(wake.as_bytes());
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    assert_eq!(reply, b"");

    let output = listen.finish()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"", "{output:?}");
    assert_eq!(command_output::last_error_line(&output), PEER_REFUSAL);
    Ok(())
}

#[test]
fn listen_refuses_an_input_that_does_not_show_the_end_of_the_courier() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let output = runtime.listen(&FIRST_SESSION, Stdio::null())?.finish()?;
    command_output::assert_failure(
        &output,
        LISTEN,
        "the standard input is not a pipe or a socket, so it cannot show \
         the end of the Courier",
    );
    assert!(!runtime.run_root().exists());
    Ok(())
}

/// The bytes that stay unread when the Courier ends.
enum Unread {
    Nothing,
    FromCourier,
    /// The system reports the loss of these bytes as an error of the connection.
    ToCourier,
}

#[test]
fn listen_ends_with_the_other_end_of_a_socket() -> io::Result<()> {
    let runtime = Runtime::new()?;
    for unread in [Unread::Nothing, Unread::FromCourier, Unread::ToCourier] {
        let (mut courier, mut input) = UnixStream::pair()?;
        match unread {
            Unread::Nothing => {},
            Unread::FromCourier => courier.write_all(b"unread")?,
            Unread::ToCourier => input.write_all(b"unread")?,
        }
        let mut listen = runtime.listening(&FIRST_SESSION, OwnedFd::from(input).into())?;
        drop(courier);
        assert!(listen.wait()?.success());
        assert!(!runtime.endpoint_folder(&FIRST_SESSION).exists());
    }
    Ok(())
}

/// Runs the hook check with the folder `RUN_ROOT`, so no request is open.
fn hook_check(words: &[&str], input: &[u8]) -> io::Result<Output> {
    let words: Vec<_> = iter::once(&"hook-check").chain(words).copied().collect();
    courier_with(
        &words,
        input,
        &[(RUNTIME_VARIABLE, Path::new(RUNTIME_FOLDER))],
    )
}

/// The same with a program after `--otherwise` that only gives `OTHER_STATUS`.
fn hook_check_with_other_program(input: &[u8]) -> io::Result<Output> {
    let script = format!("exit {OTHER_STATUS}");
    hook_check(&[OTHERWISE, SHELL, "-c", &script], input)
}

/// The hook input of a call that sends `message` to `address`.
fn send_call(address: &str, message: impl Into<Value>) -> String {
    json!({
        "session_id": FIRST_SESSION.id,
        "tool_name": "SendMessage",
        "tool_input": { "to": address, "message": message.into() },
    })
    .to_string()
}

fn request_address() -> String { format!("uds:{RUN_ROOT}/{REQUEST}/out") }

/// The reason of the denial that the command prints.
fn denial(output: &Output) -> io::Result<String> {
    assert!(output.status.success(), "{output:?}");
    let decision: Value = serde_json::from_slice(&output.stdout)?;
    let decision = &decision["hookSpecificOutput"];
    assert_eq!(decision["hookEventName"], "PreToolUse");
    assert_eq!(decision["permissionDecision"], "deny");
    let reason = decision["permissionDecisionReason"].as_str();
    Ok(reason.unwrap_or_default().to_owned())
}

#[test]
fn hook_check_gives_another_call_to_the_other_program() -> io::Result<()> {
    let script = format!(
        r#"while IFS= read -r line; do printf '%s\n' "$line"; done
           printf '%s' "$1"
           exit {OTHER_STATUS}"#
    );
    for input in [
        "{ \"tool_name\": \"Bash\",\n  \"tool_input\": { \"command\": \"a\" } }\n".to_owned(),
        format!("{}\n", send_call("builder", "a")),
        format!("{}\n", send_call(&request_address(), 1)),
        "not JSON\n".to_owned(),
    ] {
        let words = [OTHERWISE, SHELL, "-c", &script, "sh", "--end"];
        let output = hook_check(&words, input.as_bytes())?;
        assert_eq!(output.status.code(), Some(OTHER_STATUS), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{input}--end")
        );

        let output = courier(&["hook-check"], input.as_bytes())?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
    }
    Ok(())
}

#[test]
fn hook_check_denies_an_input_that_it_cannot_prove() -> io::Result<()> {
    let request = send_call(&request_address(), "a");
    let mut too_large = request.clone().into_bytes();
    too_large.resize(HOOK_INPUT_BYTES + 1, b' ');
    let open = "[".repeat(HOOK_DEPTH);
    let close = "]".repeat(HOOK_DEPTH);
    let too_deep = format!(r#"{{"a":{open}{close},"b":1,"b":2}}"#);
    for (input, reason) in [
        (
            br#"{"tool_name":"Bash","tool_input":{"command":"a","command":"b"}}"#.to_vec(),
            "the hook input: ",
        ),
        (
            too_large,
            "the hook input: the JSON text has too many bytes",
        ),
        (
            too_deep.into_bytes(),
            "the hook input: the JSON text has too many levels",
        ),
        (request.into_bytes(), "the staff record: "),
        (
            send_call(&format!("uds:{RUN_ROOT}/a"), "a").into_bytes(),
            "the address ",
        ),
    ] {
        let text = denial(&hook_check_with_other_program(&input)?)?;
        assert!(text.starts_with(reason), "{text}");
    }
    Ok(())
}

#[test]
fn hook_check_stops_the_call_that_it_cannot_check() -> io::Result<()> {
    let request = send_call(&request_address(), "a");
    let without_home = courier_with(
        &["hook-check"],
        request.as_bytes(),
        &["HOME", "XDG_STATE_HOME", RUNTIME_VARIABLE].map(|name| (name, Path::new(""))),
    )?;
    let without_program = hook_check(&[OTHERWISE, "/r/absent"], b"{}")?;
    for (output, message) in [
        (without_home, "`HOME` is not set"),
        (without_program, "start the `--otherwise` program: "),
    ] {
        assert_eq!(output.status.code(), Some(STOP_STATUS), "{output:?}");
        assert_eq!(output.stdout, b"", "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let start = format!("cargo-courier hook-check: {message}");
        assert!(stderr.starts_with(&start), "{stderr}");
        assert!(stderr.ends_with(ADVICE), "{stderr}");
    }
    Ok(())
}

#[test]
fn hook_check_needs_no_home_folder_for_another_call() -> io::Result<()> {
    let output = courier_with(
        &["hook-check"],
        send_call("builder", "a").as_bytes(),
        &["HOME", "CONF_DIR", RUNTIME_VARIABLE].map(|name| (name, Path::new(""))),
    )?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stderr, b"", "{output:?}");
    Ok(())
}
