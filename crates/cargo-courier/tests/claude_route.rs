//! The commands of the Claude Courier.

mod support;

use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
use std::iter;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::Child;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use std::thread;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use support::courier;
use support::courier_with;
use tempfile::Builder;
use tempfile::TempDir;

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

    fn generation(&self, generation: &str) -> PathBuf {
        self.folder
            .path()
            .join("cargo-courier/courier/claude")
            .join(generation)
    }

    /// Starts `listen`. The process ends when the other end of its input closes.
    fn listen(&self, generation: &str) -> io::Result<Child> {
        Command::new(env!("CARGO_BIN_EXE_cargo-courier"))
            .args(["listen", "--session", "c-1", "--generation", generation])
            .env_clear()
            .env("HOME", self.folder.path())
            .env("XDG_RUNTIME_DIR", self.folder.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }

    /// The same, after the endpoint file exists.
    fn listening(&self, generation: &str) -> io::Result<Child> {
        let mut listen = self.listen(generation)?;
        while !self.generation(generation).join("endpoint.json").exists() {
            if let Some(status) = listen.try_wait()? {
                return Err(io::Error::other(status.to_string()));
            }
            thread::sleep(Duration::from_millis(1));
        }
        Ok(listen)
    }
}

#[test]
fn listen_owns_the_files_of_its_generation() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let four = runtime.listening("4")?;
    let five = runtime.listening("5")?;
    let folder = runtime.generation("4");
    assert_eq!(folder.metadata()?.permissions().mode() & 0o777, 0o700);
    let endpoint: Value = serde_json::from_slice(&fs::read(folder.join("endpoint.json"))?)?;
    assert_eq!(endpoint["generation"], 4);
    assert_eq!(endpoint["session"], "session:c-1");
    assert_eq!(endpoint["pid"], process::id());
    assert_eq!(endpoint["wake_socket"], json!(folder.join("wake.sock")));

    let second = runtime.listen("4")?.wait_with_output()?;
    assert_eq!(second.status.code(), Some(3), "{second:?}");
    let stderr = String::from_utf8_lossy(&second.stderr).into_owned();
    assert_eq!(
        stderr.lines().last(),
        Some("cargo-courier listen: another process listens for this generation")
    );
    assert!(folder.join("endpoint.json").exists());

    assert!(four.wait_with_output()?.status.success());
    assert!(!folder.exists());
    assert!(runtime.generation("5").join("wake.sock").exists());
    assert!(five.wait_with_output()?.status.success());
    Ok(())
}

#[test]
fn listen_gives_no_line_for_another_program() -> io::Result<()> {
    let runtime = Runtime::new()?;
    let listen = runtime.listening("4")?;
    let request = runtime
        .folder
        .path()
        .join("cargo-courier/send/00000000-0000-7000-8000-000000000000/request.sock");
    let wake = json!({ "v": 1, "generation": 4, "request_socket": request }).to_string();
    let mut stream = UnixStream::connect(runtime.generation("4").join("wake.sock"))?;
    // `listen` can close the connection before the write.
    let _ = stream.write_all(wake.as_bytes());
    let mut reply = Vec::new();
    let _ = stream.read_to_end(&mut reply);
    assert_eq!(reply, b"");

    let output = listen.wait_with_output()?;
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"", "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        stderr.lines().last(),
        Some("cargo-courier listen: the peer runs a different program")
    );
    Ok(())
}

/// The run root is `/r/cargo-courier`. It does not exist, so no request is open.
fn hook_check(words: &[&str], input: &[u8]) -> io::Result<Output> {
    let words: Vec<_> = iter::once(&"hook-check").chain(words).copied().collect();
    courier_with(&words, input, &[("XDG_RUNTIME_DIR", Path::new("/r"))])
}

fn courier_request(message: &str) -> String {
    json!({
        "session_id": "c-1",
        "tool_name": "SendMessage",
        "tool_input": {
            "to": "uds:/r/cargo-courier/send/00000000-0000-7000-8000-000000000000/deliver.sock",
            "message": message,
        },
    })
    .to_string()
}

#[test]
fn hook_check_gives_another_call_to_the_other_program() -> io::Result<()> {
    let script =
        r#"while IFS= read -r line; do printf '%s\n' "$line"; done; printf '%s' "$1"; exit 7"#;
    for input in [
        "{ \"tool_name\": \"Bash\",\n  \"tool_input\": { \"command\": \"a\" } }\n",
        "{\"tool_name\":\"SendMessage\",\"tool_input\":{\"to\":\"builder\",\"message\":\"a\"}}\n",
        "not JSON\n",
    ] {
        let words = ["--otherwise", "/bin/sh", "-c", script, "sh", "--end"];
        let output = hook_check(&words, input.as_bytes())?;
        assert_eq!(output.status.code(), Some(7), "{output:?}");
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
    let repeated = r#"{"tool_name":"Bash","tool_input":{"command":"a","command":"b"}}"#;
    for (input, reason) in [
        (repeated.to_owned(), "the hook input: "),
        (courier_request(&"a".repeat(700_000)), "the hook input: "),
        (courier_request("a"), ""),
        (
            courier_request("a").replace("deliver.sock", "a"),
            "the address ",
        ),
        (courier_request("a").replace("\"a\"", "1"), "the message "),
    ] {
        let words = ["--otherwise", "/bin/sh", "-c", "exit 7"];
        let output = hook_check(&words, input.as_bytes())?;
        assert!(output.status.success(), "{output:?}");
        let decision: Value = serde_json::from_slice(&output.stdout)?;
        let decision = &decision["hookSpecificOutput"];
        assert_eq!(decision["hookEventName"], "PreToolUse");
        assert_eq!(decision["permissionDecision"], "deny");
        let text = decision["permissionDecisionReason"]
            .as_str()
            .unwrap_or_default();
        assert!(!text.is_empty() && text.starts_with(reason), "{text}");
    }
    Ok(())
}
