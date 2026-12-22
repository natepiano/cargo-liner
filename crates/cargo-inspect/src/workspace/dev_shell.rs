use std::collections::BTreeMap;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::mpsc;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::mpsc::Sender;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;

use crate::constants::DIRENV;

const EXIT_CHECK_INTERVAL: Duration = Duration::from_millis(1);

type Environment = BTreeMap<String, String>;

#[derive(Debug, thiserror::Error)]
#[error("nix_env: {folder}: {reason}")]
pub(crate) struct ShellError {
    folder: PathBuf,
    reason: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trust {
    Trusted,
    Untrusted,
}

#[derive(Debug, thiserror::Error)]
enum DirenvError {
    #[error("{0}")]
    Timeout(String),
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Pipe(#[from] Error),
}

enum PipeOutput {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

struct Direnv<'a> {
    folder: &'a Path,
    base:   &'a Environment,
    limit:  Duration,
}

impl Direnv<'_> {
    fn export(&self, envrc: &Path, resolved: &Path, trust: Trust) -> Result<Vec<u8>, DirenvError> {
        if trust == Trust::Trusted && !self.allowed(resolved)? {
            self.run(&["allow", &envrc.to_string_lossy()])
                .map_err(|failure| failure.diagnostic(envrc, trust))?;
        }
        self.run(&["export", "json"])
            .map_err(|failure| failure.diagnostic(envrc, trust))
    }

    fn allowed(&self, resolved: &Path) -> Result<bool, DirenvError> {
        let bytes = match self.run(&["status", "--json"]) {
            Ok(bytes) => bytes,
            Err(timeout @ DirenvError::Timeout(_)) => return Err(timeout),
            Err(_) => return Ok(false),
        };
        let Ok(status) = serde_json::from_slice::<Value>(&bytes) else {
            return Ok(false);
        };
        let found = &status["state"]["foundRC"];
        Ok(found["allowed"].as_i64() == Some(0)
            && found["path"].as_str().is_some_and(|file| {
                Path::new(file)
                    .canonicalize()
                    .is_ok_and(|path| path == resolved)
            }))
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, DirenvError> {
        let started = Instant::now();
        if !self.base.contains_key("PATH") {
            return Err(DirenvError::Failed(format!(
                "[Errno 2] No such file or directory: '{DIRENV}'"
            )));
        }
        let mut child = Command::new(DIRENV)
            .args(args)
            .current_dir(self.folder)
            .env_clear()
            .envs(self.base)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                DirenvError::Failed(match error.kind() {
                    ErrorKind::NotFound => {
                        format!("[Errno 2] No such file or directory: '{DIRENV}'")
                    },
                    ErrorKind::PermissionDenied => {
                        format!("[Errno 13] Permission denied: '{DIRENV}'")
                    },
                    _ => error.to_string(),
                })
            })?;
        let mut stderr = Vec::new();
        let result = self.collect(&mut child, started, &mut stderr);
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let (status, stdout) = result?;
        if status.success() {
            return Ok(stdout);
        }
        let detail = String::from_utf8_lossy(&stderr);
        let reason = if detail.trim().is_empty() {
            format!("direnv exit {}", status.code().unwrap_or(1))
        } else {
            detail.trim().to_owned()
        };
        Err(DirenvError::Failed(reason))
    }

    fn collect(
        &self,
        child: &mut Child,
        started: Instant,
        stderr: &mut Vec<u8>,
    ) -> Result<(ExitStatus, Vec<u8>), DirenvError> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("missing direnv stdout"))?;
        let errors = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("missing direnv stderr"))?;
        let (send, receive) = mpsc::channel();
        let output = send.clone();
        std::thread::spawn(move || read_pipe(stdout, PipeOutput::Stdout, &output));
        std::thread::spawn(move || read_pipe(errors, PipeOutput::Stderr, &send));
        let mut bytes = Vec::new();
        loop {
            let remaining = self.limit.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(self.timeout(stderr));
            }
            match receive.recv_timeout(remaining) {
                Ok(Ok(PipeOutput::Stdout(chunk))) => bytes.extend(chunk),
                Ok(Ok(PipeOutput::Stderr(chunk))) => stderr.extend(chunk),
                Ok(Err(error)) => return Err(error.into()),
                Err(RecvTimeoutError::Timeout) => return Err(self.timeout(stderr)),
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok((status, bytes));
            }
            if started.elapsed() >= self.limit {
                return Err(self.timeout(stderr));
            }
            std::thread::sleep(EXIT_CHECK_INTERVAL);
        }
    }

    fn timeout(&self, stderr: &[u8]) -> DirenvError {
        let text = String::from_utf8_lossy(stderr);
        let reason = text.trim().lines().next_back().map_or_else(
            || format!("direnv timed out after {} s", self.limit.as_secs_f64()),
            |line| line.trim().to_owned(),
        );
        DirenvError::Timeout(reason)
    }
}

impl DirenvError {
    fn diagnostic(self, envrc: &Path, trust: Trust) -> Self {
        let Self::Failed(detail) = self else {
            return self;
        };
        let mut reason = detail
            .lines()
            .next_back()
            .unwrap_or_default()
            .trim()
            .to_owned();
        let lower = detail.to_lowercase();
        if trust == Trust::Untrusted
            && ["blocked", "not allowed", "denied"]
                .iter()
                .any(|word| lower.contains(word))
        {
            reason.push_str("; run direnv allow ");
            reason.push_str(&shell_word(envrc));
        }
        Self::Failed(reason)
    }
}

// Send each chunk before EOF. A descendant can keep the pipe open after the deadline.
fn read_pipe(
    mut pipe: impl Read,
    chunk: fn(Vec<u8>) -> PipeOutput,
    send: &Sender<io::Result<PipeOutput>>,
) {
    let mut buffer = [0; 8192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return,
            Ok(count) => {
                if send.send(Ok(chunk(buffer[..count].to_vec()))).is_err() {
                    return;
                }
            },
            Err(error) if error.kind() == ErrorKind::Interrupted => {},
            Err(error) => {
                let _ = send.send(Err(error));
                return;
            },
        }
    }
}

fn set(env: &Environment, key: &str) -> bool { env.get(key).is_some_and(|value| !value.is_empty()) }

pub(crate) fn environment(
    folder: &Path,
    base: &Environment,
    trusted: &[PathBuf],
    prefix: &str,
    limit: Duration,
) -> Result<Environment, ShellError> {
    let directory = folder.canonicalize().unwrap_or_else(|_| folder.to_owned());
    let error = |reason: String| ShellError {
        folder: directory.clone(),
        reason,
    };
    if !directory.is_dir() {
        return Err(error("directory does not exist".into()));
    }
    let flake = directory.join("flake.nix").is_file();
    if set(base, "IN_NIX_SHELL") && (!flake || inherited(&directory, base, limit)) {
        return Ok(base.clone());
    }
    let mut env = base.clone();
    let envrc = if flake {
        let path = directory.join(".envrc");
        if !path.is_file() {
            return Err(error("the flake requires a worktree .envrc".into()));
        }
        for key in ["IN_NIX_SHELL", "NIX_DIRENV_DID_FALLBACK", "DIRENV_WATCHES"] {
            env.remove(key);
        }
        path
    } else {
        let Some(path) = directory
            .ancestors()
            .map(|path| path.join(".envrc"))
            .find(|path| path.is_file())
        else {
            env.remove("NIX_ENV_ENVRC");
            return Ok(env);
        };
        path
    };
    let resolved = envrc.canonicalize().map_err(|e| error(e.to_string()))?;
    let home = base
        .get("HOME")
        .and_then(|path| Path::new(path).canonicalize().ok());
    let trusted_root = |path: &Path| {
        let relative = home
            .as_deref()
            .and_then(|home| path.strip_prefix(home).ok());
        trusted.iter().any(|root| {
            if root.is_absolute() {
                path.starts_with(root)
            } else {
                relative.is_some_and(|path| path.starts_with(root))
            }
        }) || (!prefix.is_empty()
            && relative
                .and_then(|path| path.iter().next())
                .is_some_and(|part| part.as_encoded_bytes().starts_with(prefix.as_bytes())))
    };
    let trust = if trusted_root(&resolved)
        || resolved
            .parent()
            .is_some_and(|folder| registered(folder, &trusted_root).unwrap_or(false))
    {
        Trust::Trusted
    } else {
        Trust::Untrusted
    };
    let direnv = Direnv {
        folder: &directory,
        base: &env,
        limit,
    };
    let exported = direnv
        .export(&envrc, &resolved, trust)
        .map_err(|failure| error(failure.to_string()))?;
    apply_export(&mut env, &exported).map_err(error)?;
    if flake && set(&env, "NIX_DIRENV_DID_FALLBACK") {
        return Err(error("direnv loaded an older nix shell".into()));
    }
    env.insert(
        "NIX_ENV_ENVRC".into(),
        resolved.to_string_lossy().into_owned(),
    );
    Ok(env)
}

fn pointer(folder: &Path, name: &str) -> io::Result<PathBuf> {
    let text = std::fs::read_to_string(folder.join(name))?;
    let line = text.trim();
    if line.is_empty() || line.lines().count() != 1 {
        return Err(ErrorKind::InvalidData.into());
    }
    folder.join(line).canonicalize()
}

fn registered(folder: &Path, trusted: &impl Fn(&Path) -> bool) -> io::Result<bool> {
    let file = folder.join(".git");
    if !file.symlink_metadata()?.is_file() {
        return Ok(false);
    }
    let text = std::fs::read_to_string(&file)?;
    let Some(path) = text.trim().strip_prefix("gitdir: ") else {
        return Ok(false);
    };
    if path.is_empty() || path.lines().count() != 1 {
        return Ok(false);
    }
    let entry = folder.join(path).canonicalize()?;
    let Some(parent) = entry.parent() else {
        return Ok(false);
    };
    let common = pointer(&entry, "commondir")?;
    Ok(parent.ends_with("worktrees")
        && parent.parent() == Some(common.as_path())
        && trusted(&common)
        && pointer(&entry, "gitdir")? == file)
}

fn apply_export(env: &mut Environment, bytes: &[u8]) -> Result<(), String> {
    if !bytes.iter().all(u8::is_ascii_whitespace) {
        let diff = serde_json::from_slice::<Value>(bytes).map_err(|error| error.to_string())?;
        let changes = diff
            .as_object()
            .ok_or("direnv export is not a JSON object")?;
        for (key, value) in changes {
            if key.is_empty() || key.contains(['=', '\0']) {
                return Err("direnv export has an invalid variable name".into());
            }
            match value {
                Value::Null => {
                    env.remove(key);
                },
                Value::String(value) if !value.contains('\0') => {
                    env.insert(key.clone(), value.clone());
                },
                _ => return Err(format!("direnv export has an invalid value for {key}")),
            }
        }
    }
    if !set(env, "IN_NIX_SHELL") {
        return Err(".envrc loaded but no nix shell (IN_NIX_SHELL unset)".into());
    }
    Ok(())
}

fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    }
}

fn watch_matches(path: &Path, seconds: i64, exists: bool) -> bool {
    match path
        .symlink_metadata()
        .and_then(|link| path.metadata().map(|file| link.mtime().max(file.mtime())))
    {
        Ok(time) => exists && time == seconds,
        Err(error) => !exists && error.kind() == ErrorKind::NotFound,
    }
}

fn inherited(root: &Path, env: &Environment, limit: Duration) -> bool {
    let envrc = root.join(".envrc");
    if set(env, "NIX_DIRENV_DID_FALLBACK")
        || !envrc.is_file()
        || env.get("DIRENV_FILE").map(Path::new) != Some(&envrc)
    {
        return false;
    }
    let Some(encoded) = env.get("DIRENV_WATCHES").filter(|value| !value.is_empty()) else {
        return false;
    };
    let direnv = Direnv {
        folder: root,
        base: env,
        limit,
    };
    let Ok(bytes) = direnv.run(&["show_dump", encoded]) else {
        return false;
    };
    let Ok(watches) = serde_json::from_slice::<Vec<Value>>(&bytes) else {
        return false;
    };
    let mut required = vec![envrc, root.join("flake.nix"), root.join("flake.lock")];
    for watch in watches {
        let (Some(path), Some(seconds), Some(exists)) = (
            watch["path"].as_str(),
            watch["modtime"].as_i64(),
            watch["exists"].as_bool(),
        ) else {
            return false;
        };
        let path = Path::new(path);
        if !path.is_absolute() || !watch_matches(path, seconds, exists) {
            return false;
        }
        required.retain(|file| file != path);
    }
    required.is_empty()
}
