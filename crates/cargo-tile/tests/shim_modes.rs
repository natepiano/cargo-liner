//! Exercise capture permissions through an isolated installed toolchain.

#[cfg(test)]
#[path = "../src/shim_registration/native_fixture.rs"]
mod native_fixture;

#[path = "../src/shim_registration/parallel_cases.rs"]
mod parallel_cases;

/// Keep filesystem and environment changes confined to each child invocation.
#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::env;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Child;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Output;
    use std::process::Stdio;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    use tempfile::TempDir;

    use super::native_fixture;
    use super::parallel_cases;

    /// The test run supplies a short directory for Unix sockets.
    const TEST_SOCKET_DIR: &str = "TEST_SOCKET_DIR";
    /// Both PTY failures must preserve options, spaces and the empty argument.
    const PTY_FALLBACK_ARGUMENTS: &[&str] =
        &["build", "--quiet", "--message-format=json", "--", "a b", ""];
    /// `CAPTURE_FALLBACK_ENV` names the cause observed by the stand-in cargo.
    const CAPTURE_FALLBACK_ENV: &str = "CARGOTILE_CAPTURE_FALLBACK";
    /// `CAPTURE_FALLBACK_PUBLICATION_PREFIX` identifies a publication failure.
    const CAPTURE_FALLBACK_PUBLICATION_PREFIX: &str = "publication: ";
    /// `CAPTURE_FALLBACK_STARTUP_PREFIX` identifies a capture startup failure.
    const CAPTURE_FALLBACK_STARTUP_PREFIX: &str = "capture startup: ";
    /// `CAPTURE_FALLBACK_TERMINAL_PREFIX` identifies a terminal setup failure.
    const CAPTURE_FALLBACK_TERMINAL_PREFIX: &str = "terminal: ";
    /// This text follows the count in the spare descriptor failure.
    const CAPTURE_FALLBACK_FREE_DESCRIPTOR_LABEL: &str = " free descriptors";
    /// `CAPTURE_SHIM_ARGUMENT` selects the native entry in the fixture runner.
    const CAPTURE_SHIM_ARGUMENT: &str = "--capture-shim";

    /// The stand-in for the real cargo, run after `DESCRIPTOR_PROBE`. It records what it
    /// was given, then `SHIM_TEST_SCENARIO` selects what it does; unset, it writes one
    /// line to each stream.
    const CARGO_STAND_IN: &str = r#"umask > "$SHIM_TEST_OBSERVATIONS/umask"
printf '%s\000' "$@" > "$SHIM_TEST_OBSERVATIONS/arguments"
printf '%s\000' "$(pwd -P)" "${HOME-}" > "$SHIM_TEST_OBSERVATIONS/directory-fields"
printf '%s\000' "${CARGOTILE_NESTED-unset}" \
    "${CARGO_TERM_PROGRESS_WHEN-unset}" "${CARGO_TERM_PROGRESS_WIDTH-unset}" \
    > "$SHIM_TEST_OBSERVATIONS/environment"
printf '%s' "${@CAPTURE_FALLBACK_ENV@-}" > "$SHIM_TEST_OBSERVATIONS/capture-fallback"
if [ -t 0 ] && [ -t 1 ] && [ -t 2 ]; then
    printf '%s' pty > "$SHIM_TEST_OBSERVATIONS/streams"
else
    printf '%s' pipes > "$SHIM_TEST_OBSERVATIONS/streams"
fi
record_descriptors descriptors
true > "$SHIM_TEST_OBSERVATIONS/cargo-output"
if [ -d "$SHIM_TEST_DEFAULT_ROOT" ]; then
    cp -pR "$SHIM_TEST_DEFAULT_ROOT" "$SHIM_TEST_OBSERVATIONS/root"
else
    true > "$SHIM_TEST_OBSERVATIONS/root-absent"
fi
if [ -f "$SHIM_TEST_OBSERVATIONS/retain-log" ]; then
    for log in "$SHIM_TEST_DEFAULT_ROOT"/run-*.log; do
        [ -f "$log" ] || continue
        # Keep the link beside the capture parent on the same file system as the log.
        ln "$log" "${SHIM_TEST_DEFAULT_ROOT%/*/*}/written-log"
    done
fi
if [ -n "${SHIM_TEST_WRITE_DESCRIPTOR-}" ]; then
    printf 'through the descriptor\n' >&"$SHIM_TEST_WRITE_DESCRIPTOR"
fi
case ${SHIM_TEST_SCENARIO-} in
    observe-birth)
        shim_pid=$(cat "$SHIM_TEST_OBSERVATIONS/shim-pid")
        if [ -r "/proc/$shim_pid/stat" ]; then
            cat "/proc/$shim_pid/stat" > "$SHIM_TEST_OBSERVATIONS/shim-stat"
        else
            start=$(LC_ALL=C TZ=UTC0 ps -o lstart= -p "$shim_pid")
            LC_ALL=C TZ=UTC0 date -j -f '%a %b %e %H:%M:%S %Y' "$start" +%s > "$SHIM_TEST_OBSERVATIONS/birth"
        fi
        ;;
    bytes)
        printf 'a\000b\n\n\n'
        printf 'first line\nlast line, unterminated' >&2
        exit "$SHIM_TEST_EXIT_STATUS"
        ;;
    kill)
        printf 'killed next\n' >&2
        kill -KILL $$
        ;;
    exit-signal)
        printf 'cargo signal\n' >&2
        kill -"$SHIM_TEST_SIGNAL" $$
        ;;
    signal-shim)
        kill -"$SHIM_TEST_SIGNAL" "$(cat "$SHIM_TEST_OBSERVATIONS/shim-pid")"
        true > "$SHIM_TEST_OBSERVATIONS/cargo-held"
        while [ ! -f "$SHIM_TEST_OBSERVATIONS/release-cargo" ]; do
            sleep 0.01
        done
        printf 'after the signal\n' >&2
        true > "$SHIM_TEST_OBSERVATIONS/cargo-finished"
        exit "$SHIM_TEST_EXIT_STATUS"
        ;;
    interrupt-group)
        trap 'trap "" INT; true > "$SHIM_TEST_OBSERVATIONS/cargo-stopping"; sleep 0.2; printf "shutting down\n" >&2; true > "$SHIM_TEST_OBSERVATIONS/cargo-finished"; trap - INT; kill -INT $$' INT
        kill -INT 0
        sleep 5
        exit 99
        ;;
    leave-child)
        sleep 60 2>/dev/null &
        printf '%s' "$!" > "$SHIM_TEST_OBSERVATIONS/child-pid"
        exit "$SHIM_TEST_EXIT_STATUS"
        ;;
esac
# A closed stdout fails this write, and the error is not cargo's output. The
# subshell ends with the unwritten line: macOS /bin/sh, bash 3.2, keeps it
# buffered and sends it with the next write, which goes to stderr.
(printf '%s\n' cargo-stdout) 2>/dev/null || true
printf '%s\n' cargo-stderr >&2 || true
exit "$SHIM_TEST_EXIT_STATUS"
"#;
    /// Record descriptors 3 through 9 so the test can compare cargo with its caller.
    const DESCRIPTOR_PROBE: &str = r#"record_descriptors() {
    descriptors=
    for descriptor in 3 4 5 6 7 8 9; do
        if { true >&"$descriptor"; } 2>/dev/null; then descriptors="$descriptors$descriptor "; fi
    done
    printf '%s' "$descriptors" > "$SHIM_TEST_OBSERVATIONS/$1"
}
"#;
    /// How often a detached run is checked for having exited.
    const EXIT_POLL: Duration = Duration::from_millis(10);
    /// Room for a loaded machine to start the shim and cargo, and well short of the
    /// 60 seconds the `leave-child` scenario's process lives for.
    const SHIM_DEADLINE: Duration = Duration::from_secs(20);
    /// What cargo records when the shim ran it without capture.
    const UNCAPTURED_ENVIRONMENT: &[u8] = b"unset\0unset\0unset\0";
    /// Close inherited descriptors before a test sets up its own descriptors.
    const CLOSE_CAPTURE_DESCRIPTORS: &str = "exec 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&-";
    /// Fill the descriptor range that the native shim checks for spare descriptors.
    const OCCUPY_CAPTURE_DESCRIPTORS: &str =
        "exec 3</dev/null 4</dev/null 5</dev/null 6</dev/null 7</dev/null 8</dev/null 9</dev/null";

    /// Leave one descriptor to make publication fail on macOS.
    const MACOS_PUBLICATION_FAILURE_DESCRIPTOR_LIMIT: u32 = 4;
    /// Leave three descriptors to make pipe setup fail on Linux.
    const LINUX_PIPE_SETUP_FAILURE_DESCRIPTOR_LIMIT: u32 = 6;

    /// Select the stream conditions that make the shim choose its capture path.
    #[derive(Clone, Copy, Debug)]
    enum CapturePath {
        /// The system `script` command supplies all three terminal streams.
        Pty,
        /// Piped output and null input select the native stderr pump.
        NoTerminal,
    }

    /// Isolate an absent home from the test runner's own environment.
    #[derive(Clone, Copy)]
    enum HomeSelection {
        /// Give the child a home directory inside the fixture.
        Present,
        /// Preserve a caller value that cannot shorten an absolute working directory.
        Relative(&'static str),
        /// Remove `HOME` only from the child process.
        Unset,
    }

    /// A run waited on through the shim's exit alone: its streams went to files, so
    /// nothing else holding them could extend the wait.
    struct DetachedRun {
        /// `None` when the shim outlived `SHIM_DEADLINE` and was killed.
        status: Option<ExitStatus>,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    }

    /// Installation checks use the CLI; capture checks can use its compiled entry.
    #[derive(Clone, Copy)]
    enum CaptureFixtureInstallation {
        InstallCommand,
        CompiledEntry,
    }

    /// Keep the capture tree independent of the toolchain's potentially long path.
    fn capture_tempdir() -> TempDir {
        let base = env::var_os(TEST_SOCKET_DIR).unwrap_or_else(|| "/tmp".into());
        assert!(!base.is_empty(), "{TEST_SOCKET_DIR} is empty");
        tempfile::tempdir_in(base).expect("create capture directory")
    }

    /// Own the installed shim, cargo stand-in, and observations until assertions end.
    struct InstalledToolchain {
        /// The toolchain, home and observations stay here.
        directory:         TempDir,
        /// A short path keeps the PTY socket within the Unix limit.
        capture_directory: TempDir,
        /// Executables in this fixture toolchain.
        bin:               PathBuf,
        /// The selected capture directory is independent of the real `/tmp` root.
        root:              PathBuf,
        /// Every numeric account directory lives under this sticky parent.
        parent:            PathBuf,
        /// Cargo saves artifact permissions before the shim's exit trap removes them.
        observations:      PathBuf,
        /// The launcher sets the caller's umask without modifying the test process.
        launcher:          PathBuf,
    }

    impl InstalledToolchain {
        /// Create an isolated entry beside a recording cargo executable.
        fn new() -> Self { Self::with_installation(CaptureFixtureInstallation::CompiledEntry) }

        /// Capture mode checks need the entry and runner, without another install process.
        fn for_live_capture() -> Self {
            Self::with_installation(CaptureFixtureInstallation::CompiledEntry)
        }

        fn with_installation(installation: CaptureFixtureInstallation) -> Self {
            Self::with_capture_parent(installation, "capture")
        }

        fn with_capture_parent(installation: CaptureFixtureInstallation, name: &str) -> Self {
            let directory = tempfile::tempdir().expect("create isolated toolchain");
            let capture_directory = capture_tempdir();
            let parent = capture_directory.path().join(name);
            let uid = fs::metadata(directory.path()).expect("fixture owner").uid();
            let root = parent.join(uid.to_string());
            let observations = directory.path().join("observations");
            let bin = directory.path().join("rustup/toolchains/fixture/bin");
            let launcher = directory.path().join("invoke-shim");
            fs::create_dir_all(&bin).expect("create toolchain bin directory");
            fs::create_dir(&observations).expect("create cargo observations directory");
            fs::create_dir(directory.path().join("home")).expect("create isolated HOME");
            write_executable(
                &bin.join("cargo"),
                &["#!/bin/sh\nset -eu\n", DESCRIPTOR_PROBE, CARGO_STAND_IN].concat(),
            );
            match installation {
                CaptureFixtureInstallation::InstallCommand => {
                    let prepared = native_fixture::executable();
                    assert!(prepared.is_ok(), "{prepared:?}");
                    let installed =
                        Command::new(prepared.expect("prepare the real installer executable"))
                            .arg("install")
                            .env_clear()
                            .env(
                                "PATH",
                                env::var_os("PATH").expect("locate system utilities"),
                            )
                            .env("HOME", directory.path().join("home"))
                            .env("RUSTUP_HOME", directory.path().join("rustup"))
                            .env("XDG_CONFIG_HOME", directory.path().join("config"))
                            .stdin(Stdio::null())
                            .output()
                            .expect("install the fixture capture shim");
                    assert!(installed.status.success(), "{installed:?}");
                    assert!(installed.stderr.is_empty(), "{installed:?}");
                },
                CaptureFixtureInstallation::CompiledEntry => {
                    fs::rename(bin.join("cargo"), bin.join("cargo-tile-real"))
                        .expect("retain the original fixture cargo");
                    let source = include_str!("../src/cargo-capture-shim.sh")
                        .replace(
                            "@CARGO_TILE_EXECUTABLE@",
                            &shell_word(env!("CARGO_BIN_EXE_cargo-tile")),
                        )
                        .replace("@CAPTURE_SHIM_ARGUMENT@", CAPTURE_SHIM_ARGUMENT)
                        .replace(
                            "@CAPTURE_SHIM_PASSTHROUGH_ARGUMENT@",
                            "--capture-shim-passthrough",
                        );
                    write_executable(&bin.join("cargo"), &source);
                },
            }
            let source = fs::read_to_string(bin.join("cargo")).expect("read installed shim");
            let assignment = "capture_parent=/tmp/cargo-tile";
            assert_eq!(source.lines().filter(|line| *line == assignment).count(), 1);
            let source = source.replace(
                assignment,
                &format!(
                    "capture_parent={}",
                    shell_word(parent.to_str().expect("UTF-8 parent"))
                ),
            );
            write_executable(&bin.join("cargo"), &source);
            // The launcher execs the shim, so the pid it records is the shim's.
            // `SHIM_TEST_CALLER_REDIRECTIONS` opens or closes descriptors the way
            // a caller of cargo would before handing them down.
            write_executable(
                &launcher,
                &[
                    "#!/bin/sh\n",
                    DESCRIPTOR_PROBE,
                    r#"umask "$SHIM_TEST_CALLER_UMASK"
printf '%s' "$$" > "$SHIM_TEST_OBSERVATIONS/shim-pid"
"#,
                    CLOSE_CAPTURE_DESCRIPTORS,
                    r#"
if [ -n "${SHIM_TEST_CALLER_REDIRECTIONS-}" ]; then
    eval "exec $SHIM_TEST_CALLER_REDIRECTIONS"
fi
record_descriptors caller-descriptors
exec sh "$SHIM_TEST_SHIM" "$@"
"#,
                ]
                .concat(),
            );
            fs::create_dir_all(directory.path().join("toolchain"))
                .expect("create utility alias parent");
            symlink(&bin, directory.path().join("toolchain/bin")).expect("alias fixture utilities");
            Self {
                directory,
                capture_directory,
                bin,
                root,
                parent,
                observations,
                launcher,
            }
        }

        /// Run cargo synchronously so no subprocess outlives its temporary files.
        fn run(
            &self,
            capture_path: CapturePath,
            home_selection: HomeSelection,
            caller_umask: u32,
            arguments: &[&str],
        ) -> Output {
            self.prepare(capture_path, home_selection, caller_umask, arguments)
                .output()
                .expect("run installed shim to completion")
        }

        /// The ordinary no-terminal invocation, for a scenario to add its settings to.
        fn no_terminal(&self, arguments: &[&str]) -> Command {
            self.prepare(
                CapturePath::NoTerminal,
                HomeSelection::Present,
                0o066,
                arguments,
            )
        }

        /// Configure one invocation, leaving how it is waited on to the caller.
        fn prepare(
            &self,
            capture_path: CapturePath,
            home_selection: HomeSelection,
            caller_umask: u32,
            arguments: &[&str],
        ) -> Command {
            let mut command = self.command(capture_path, arguments);
            let search_path = env::var_os("PATH").expect("fixture inherits system utilities");
            let search_path = env::join_paths(
                std::iter::once(self.directory.path().join("toolchain/bin"))
                    .chain(env::split_paths(&search_path)),
            )
            .expect("prepend fixture utilities to PATH");
            command
                .current_dir(self.directory.path().join("home"))
                .env("SHIM_TEST_DEFAULT_ROOT", &self.root)
                .env("SHIM_TEST_OBSERVATIONS", &self.observations)
                .env(
                    "SHIM_TEST_SHIM",
                    self.directory.path().join("toolchain/bin/cargo"),
                )
                .env("SHIM_TEST_CALLER_UMASK", format!("{caller_umask:04o}"))
                .env("SHIM_TEST_EXIT_STATUS", "37")
                .env("PATH", search_path)
                .env("POSIXLY_CORRECT", "1")
                .env("SHELL", "/bin/sh")
                .env_remove(CAPTURE_FALLBACK_ENV)
                .env_remove("CARGOTILE_NESTED")
                .env_remove("CARGO_TERM_PROGRESS_WHEN")
                .env_remove("CARGO_TERM_PROGRESS_WIDTH")
                .stdin(Stdio::null());
            match home_selection {
                HomeSelection::Present => command.env("HOME", self.directory.path().join("home")),
                HomeSelection::Relative(home) => command.env("HOME", home),
                HomeSelection::Unset => command.env_remove("HOME"),
            };
            command
        }

        /// Wait on the shim alone, killing it once it outlives `SHIM_DEADLINE`.
        fn run_detached(&self, command: Command) -> DetachedRun {
            self.run_detached_after_start(command, |_| {})
        }

        /// Start the shim, let the caller inspect the live child, then wait for its exit.
        fn run_detached_after_start(
            &self,
            mut command: Command,
            after_start: impl FnOnce(&mut Child),
        ) -> DetachedRun {
            let stdout_path = self.directory.path().join("stdout");
            let stderr_path = self.shim_stderr_path();
            command
                .stdout(fs::File::create(&stdout_path).expect("create stdout file"))
                .stderr(fs::File::create(&stderr_path).expect("create stderr file"));
            let mut child = command.spawn().expect("start installed shim");
            after_start(&mut child);
            let started = Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().expect("poll installed shim") {
                    break Some(status);
                }
                if started.elapsed() > SHIM_DEADLINE {
                    child.kill().expect("stop the overdue shim");
                    child.wait().expect("reap the overdue shim");
                    break None;
                }
                thread::sleep(EXIT_POLL);
            };
            DetachedRun {
                status,
                stdout: fs::read(stdout_path).expect("read stdout file"),
                stderr: fs::read(stderr_path).expect("read stderr file"),
            }
        }

        /// Wait until cargo records that it reached a test handshake. A shim that exits
        /// first ends the wait at once, and each failure names what the test saw.
        fn wait_for_observation(&self, shim: &mut Child, name: &str) {
            let path = self.observations.join(name);
            let started = Instant::now();
            while !path.exists() {
                if let Some(status) = shim.try_wait().expect("poll installed shim") {
                    assert!(
                        path.exists(),
                        "{}",
                        self.observation_failure(
                            name,
                            &format!("the shim exited first ({status})")
                        )
                    );
                    return;
                }
                assert!(
                    started.elapsed() <= SHIM_DEADLINE,
                    "{}",
                    self.observation_failure(name, "the shim still runs")
                );
                thread::sleep(EXIT_POLL);
            }
        }

        /// Name the shim's state, how cargo ran, the observations present and the shim's stderr.
        fn observation_failure(&self, name: &str, shim_state: &str) -> String {
            let cargo = match fs::read(self.observations.join("environment")) {
                Err(_) => "cargo did not start",
                Ok(environment) if environment == UNCAPTURED_ENVIRONMENT => {
                    "cargo ran uncaptured: the shim took a fallback path"
                },
                Ok(_) => "cargo ran captured",
            };
            let mut observations: Vec<String> = entries(&self.observations)
                .iter()
                .filter_map(|path| path.file_name())
                .map(|file| file.to_string_lossy().into_owned())
                .collect();
            observations.sort();
            let stderr = fs::read(self.shim_stderr_path()).unwrap_or_default();
            format!(
                "cargo did not record {name}: {shim_state}; {cargo}; observations: {}; shim stderr: {:?}",
                observations.join(", "),
                String::from_utf8_lossy(&stderr)
            )
        }

        /// The file a detached run sends the shim's stderr to.
        fn shim_stderr_path(&self) -> PathBuf { self.directory.path().join("stderr") }

        /// Retain the live log's inode so assertions can read every byte after the pump drains.
        fn retain_capture_log(&self) {
            fs::write(self.observations.join("retain-log"), b"")
                .expect("request the live log link");
        }

        fn retained_log_path(&self) -> PathBuf { self.capture_directory.path().join("written-log") }

        /// Read one observation from cargo or the launcher.
        /// A missing file is reported at the caller's line.
        #[track_caller]
        fn observed(&self, name: &str) -> Vec<u8> {
            fs::read(self.observations.join(name)).expect("read observation file")
        }

        /// Use the host's real terminal recorder, accepting both supported interfaces.
        fn command(&self, capture_path: CapturePath, arguments: &[&str]) -> Command {
            match capture_path {
                CapturePath::NoTerminal => {
                    let mut command = Command::new("sh");
                    command.arg(&self.launcher).args(arguments);
                    command
                },
                CapturePath::Pty => {
                    let version = Command::new("script")
                        .arg("--version")
                        .output()
                        .expect("system script is required for terminal capture tests");
                    let mut command = Command::new("script");
                    if String::from_utf8_lossy(&version.stdout).contains("util-linux") {
                        let launcher = self.launcher.to_str().expect("UTF-8 fixture path");
                        let invocation = ["sh", launcher]
                            .into_iter()
                            .chain(arguments.iter().copied())
                            .map(shell_word)
                            .collect::<Vec<_>>()
                            .join(" ");
                        command.args(["-q", "-e", "-c", &invocation, "/dev/null"]);
                    } else {
                        command
                            .args(["-q", "/dev/null", "sh"])
                            .arg(&self.launcher)
                            .args(arguments);
                    }
                    command
                },
            }
        }

        /// Assert observations from cargo itself, including a file cargo creates.
        fn assert_cargo(&self, output: &Output, caller_umask: u32, arguments: &[&str]) {
            assert_eq!(
                output.status.code(),
                Some(37),
                "cargo status changed: {output:?}"
            );
            let observed = fs::read_to_string(self.observations.join("umask"))
                .expect("cargo records its inherited umask");
            assert_eq!(
                u32::from_str_radix(observed.trim(), 8).expect("numeric shell umask"),
                caller_umask,
                "capture permissions must not reach cargo"
            );
            assert_mode(
                &self.observations.join("cargo-output"),
                0o666 & !caller_umask,
            );
            let expected: Vec<u8> = arguments
                .iter()
                .flat_map(|argument| argument.bytes().chain(std::iter::once(0)))
                .collect();
            assert_eq!(
                fs::read(self.observations.join("arguments")).expect("cargo records argv"),
                expected,
                "cargo must receive every original argument verbatim"
            );
        }

        /// Inspect copies whose metadata was preserved while the registration was live.
        fn assert_capture_modes(&self, capture_path: CapturePath, output: &Output) {
            assert!(
                !self.observations.join("root-absent").exists(),
                "the shim ran cargo with no capture root; shim status: {}; shim stderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            let snapshot = self.observations.join("root");
            assert_mode(&self.parent, 0o1777);
            assert_mode(&self.root, 0o755);
            assert_mode(&snapshot, 0o755);
            assert_mode(&snapshot.join("state"), 0o755);
            assert_mode(&snapshot.join("state/pids"), 0o755);
            let registrations = entries(&snapshot.join("state/pids"));
            assert_eq!(registrations.len(), 1, "exactly one published registration");
            assert_mode(&registrations[0], 0o644);
            let registration = fs::read(&registrations[0]).expect("read extended registration");
            let terminated = registration
                .strip_suffix(&[0])
                .expect("NUL-terminated record");
            let fields: Vec<_> = terminated.split(|byte| *byte == 0).collect();
            assert_eq!(fields[0], b"cargo-tile-v3");
            let directory = fs::read(self.observations.join("directory-fields"))
                .expect("cargo records its original directory and home");
            let directory = directory
                .strip_suffix(&[0])
                .expect("terminated directory fields");
            let directory: Vec<_> = directory.split(|byte| *byte == 0).collect();
            assert_eq!(fields[5], directory[0]);
            let home = Path::new(std::str::from_utf8(directory[1]).expect("UTF-8 fixture home"));
            let expected_home = if home.is_absolute() {
                directory[1]
            } else {
                b""
            };
            assert_eq!(fields[6], expected_home);
            assert!(
                Path::new(std::str::from_utf8(fields[5]).expect("UTF-8 fixture cwd")).is_absolute()
            );
            let logs: Vec<_> = entries(&snapshot)
                .into_iter()
                .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
                .collect();
            assert_eq!(logs.len(), 1, "cargo observes its pre-created log");
            assert_mode(&logs[0], 0o644);
            assert_eq!(
                entries(&snapshot.join("state")),
                [snapshot.join("state/pids")],
                "neither capture path adds anything to state beside the registrations"
            );
            let streams = fs::read_to_string(self.observations.join("streams"))
                .expect("cargo records terminal streams");
            let expected_streams = match capture_path {
                CapturePath::Pty => "pty",
                CapturePath::NoTerminal => "pipes",
            };
            assert_eq!(
                streams, expected_streams,
                "cargo runs in the {capture_path:?} capture path"
            );
            self.assert_cleaned_up();
        }

        /// The exit trap leaves the account directory as setup first made it.
        fn assert_cleaned_up(&self) {
            assert!(
                entries(&self.root.join("state/pids")).is_empty(),
                "registration cleanup"
            );
            assert_eq!(
                entries(&self.root.join("state")).len(),
                1,
                "only pids remains in state"
            );
            assert_eq!(entries(&self.root).len(), 1, "log cleanup");
        }
    }

    impl Drop for InstalledToolchain {
        /// Some scenarios leave read-only directories such as the `observations/root` copy.
        /// Restore owner access to both trees so each `TempDir` can remove every entry,
        /// even after an assertion fails.
        fn drop(&mut self) {
            grant_owner_access(self.directory.path());
            grant_owner_access(self.capture_directory.path());
        }
    }

    /// Give the owner full access to `path` and every directory below it, without
    /// following symlinks. Errors are ignored because this only prepares removal.
    fn grant_owner_access(path: &Path) {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return;
        };
        if !metadata.is_dir() {
            return;
        }
        let _ = fs::set_permissions(
            path,
            fs::Permissions::from_mode((metadata.mode() & 0o7777) | 0o700),
        );
        let Ok(children) = fs::read_dir(path) else {
            return;
        };
        for child in children.flatten() {
            grant_owner_access(&child.path());
        }
    }

    /// Set fixture permissions explicitly, without changing the parent process's umask.
    fn write_executable(path: &Path, contents: &str) {
        let contents = contents.replace("@CAPTURE_FALLBACK_ENV@", CAPTURE_FALLBACK_ENV);
        fs::write(path, contents).expect("write fixture executable");
        set_mode(path, 0o755);
    }

    /// The first executable of this name on the test's own `PATH`.
    fn program_on_path(name: &str) -> PathBuf {
        let search_path = env::var_os("PATH").expect("tests inherit a PATH");
        env::split_paths(&search_path)
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
            .expect("the program should be on the test PATH")
    }

    /// Single-quote argv words for util-linux `script` without interpreting their contents.
    fn shell_word(word: &str) -> String { format!("'{}'", word.replace('\'', "'\\''")) }

    /// Read directory entries only where the scenario requires a real capture directory.
    fn entries(directory: &Path) -> Vec<PathBuf> {
        fs::read_dir(directory)
            .expect("read capture directory")
            .map(|entry| entry.expect("read capture entry").path())
            .collect()
    }

    /// Compare Unix mode bits without file-type bits from `st_mode`.
    fn assert_mode(path: &Path, expected: u32) {
        let actual = fs::metadata(path)
            .expect("read observed artifact mode")
            .permissions()
            .mode();
        assert_eq!(actual & 0o7777, expected, "mode of {}", path.display());
    }

    /// Arrange an existing directory's exact permissions independently of the runner.
    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set fixture mode");
    }

    /// Exercise each caller umask with an ordinary invocation whose arguments stay unchanged.
    fn assert_umask(capture_path: CapturePath, caller_umask: u32) {
        let toolchain = InstalledToolchain::new();
        let arguments = ["run", "--", "a b", "single'quote", "tab\tand\nnewline", ""];
        let output = toolchain.run(
            capture_path,
            HomeSelection::Present,
            caller_umask,
            &arguments,
        );
        toolchain.assert_cargo(&output, caller_umask, &arguments);
        toolchain.assert_capture_modes(capture_path, &output);
        assert_mode(&toolchain.root, 0o755);
    }

    /// Delete orphan logs synchronously before publication, then inspect the writer's mode.
    /// This models a sweep at ln, not an earlier pid snapshot used after publication.
    fn assert_log_mode_after_sweep(capture_path: CapturePath) {
        let toolchain = InstalledToolchain::for_live_capture();
        // Retain the log inode before cargo writes stderr.
        toolchain.retain_capture_log();
        let output = toolchain.run(capture_path, HomeSelection::Present, 0o066, &["build"]);
        toolchain.assert_cargo(&output, 0o066, &["build"]);
        if matches!(capture_path, CapturePath::NoTerminal) {
            let log = toolchain.retained_log_path();
            assert_eq!(
                fs::read(&log).expect("the pump captures cargo stderr"),
                b"cargo-stderr\n"
            );
            assert_mode(&log, 0o644);
            assert_eq!(output.stdout, b"cargo-stdout\n");
            assert_eq!(output.stderr, b"cargo-stderr\n");
        }
        toolchain.assert_capture_modes(capture_path, &output);
    }

    /// F001: script must retain world-readable output after a sweep before publication.
    #[test]
    fn pty_log_stays_world_readable_after_publication_boundary_sweep() {
        assert_log_mode_after_sweep(CapturePath::Pty);
    }

    /// F001: the pump retains world-readable output after publication.
    #[test]
    fn no_terminal_log_stays_world_readable_after_publication_boundary_sweep() {
        assert_log_mode_after_sweep(CapturePath::NoTerminal);
    }

    /// A desktop caller keeps its mask when cargo runs in a terminal.
    #[test]
    fn pty_keeps_caller_umask_0022() { assert_umask(CapturePath::Pty, 0o022); }

    /// The runner mask must not prevent world-readable terminal capture.
    #[test]
    fn pty_keeps_caller_umask_0066() { assert_umask(CapturePath::Pty, 0o066); }

    /// An owner-only caller still gets world-readable terminal capture artifacts.
    #[test]
    fn pty_keeps_caller_umask_0077() { assert_umask(CapturePath::Pty, 0o077); }

    /// Stderr capture preserves the caller mask while narrowing capture artifacts.
    #[test]
    fn no_terminal_keeps_caller_umask_0022() { assert_umask(CapturePath::NoTerminal, 0o022); }

    /// Stderr capture exposes runner artifacts to every account without changing cargo.
    #[test]
    fn no_terminal_keeps_caller_umask_0066() { assert_umask(CapturePath::NoTerminal, 0o066); }

    /// An owner-only caller keeps that policy for its own files under stderr capture.
    #[test]
    fn no_terminal_keeps_caller_umask_0077() { assert_umask(CapturePath::NoTerminal, 0o077); }

    /// Upgrading a runner hierarchy must repair directories as well as files.
    #[test]
    fn existing_0711_hierarchy_gains_read_access_without_changing_cargo_umask() {
        for capture_path in [CapturePath::Pty, CapturePath::NoTerminal] {
            let toolchain = InstalledToolchain::new();
            fs::create_dir_all(toolchain.root.join("state/pids")).expect("create old hierarchy");
            for path in [
                &toolchain.root,
                &toolchain.root.join("state"),
                &toolchain.root.join("state/pids"),
            ] {
                set_mode(path, 0o711);
            }
            let output = toolchain.run(capture_path, HomeSelection::Present, 0o066, &["build"]);
            toolchain.assert_cargo(&output, 0o066, &["build"]);
            toolchain.assert_capture_modes(capture_path, &output);
            assert_mode(&toolchain.root, 0o755);
        }
    }

    /// The first captured run creates a sticky parent and world-readable account data.
    #[test]
    fn shared_parent_is_created_without_configuration() {
        for capture_path in [CapturePath::Pty, CapturePath::NoTerminal] {
            let toolchain = InstalledToolchain::new();
            let output = toolchain.run(capture_path, HomeSelection::Present, 0o066, &["build"]);
            toolchain.assert_cargo(&output, 0o066, &["build"]);
            toolchain.assert_capture_modes(capture_path, &output);
        }
    }

    /// Repair the owned parent and hierarchy without chmod of unrelated descendants.
    #[test]
    fn owner_repairs_parent_and_account_modes_without_touching_other_data() {
        parallel_cases::run([0o700, 0o755, 0o777], |parent_mode| {
            let toolchain = InstalledToolchain::new();
            let unrelated = toolchain.root.join("state/unrelated/nested");
            fs::create_dir_all(&unrelated).expect("create old hierarchy");
            set_mode(&toolchain.parent, parent_mode);
            set_mode(&toolchain.root, 0o700);
            set_mode(&unrelated, 0o711);
            let sentinel = unrelated.join("sentinel");
            fs::write(&sentinel, "keep these permissions").expect("create unrelated file");
            set_mode(&sentinel, 0o600);
            let output = toolchain.run(
                CapturePath::NoTerminal,
                HomeSelection::Present,
                0o066,
                &["build"],
            );
            toolchain.assert_cargo(&output, 0o066, &["build"]);
            assert_mode(&toolchain.parent, 0o1777);
            for directory in [
                &toolchain.root,
                &toolchain.root.join("state"),
                &toolchain.root.join("state/pids"),
            ] {
                assert_mode(directory, 0o755);
            }
            assert_mode(&unrelated, 0o711);
            assert_mode(&sentinel, 0o600);
        });
    }

    /// Account, state, and registration symlinks must never redirect a write.
    fn assert_symlinked_capture_directory(relative: &str, capture_path: CapturePath) {
        let toolchain = InstalledToolchain::new();
        let target = toolchain.directory.path().join("unrelated");
        fs::create_dir(&target).expect("create symlink target");
        fs::write(target.join("keep"), b"untouched").expect("seed target");
        let link = if relative.is_empty() {
            toolchain.root.clone()
        } else {
            toolchain.root.join(relative)
        };
        fs::create_dir_all(link.parent().expect("symlink parent")).expect("create parent");
        symlink(&target, &link).expect("replace capture directory with symlink");
        let arguments = ["check", "--quiet", "--message-format=json", "--", "a b", ""];
        let output = toolchain.run(capture_path, HomeSelection::Present, 0o066, &arguments);
        toolchain.assert_cargo(&output, 0o066, &arguments);
        assert_eq!(
            entries(&target).len(),
            1,
            "no capture reaches symlink target"
        );
        assert_eq!(
            fs::read(target.join("keep")).expect("read sentinel"),
            b"untouched"
        );
        assert_eq!(
            fs::read(toolchain.observations.join("environment")).expect("cargo environment"),
            UNCAPTURED_ENVIRONMENT
        );
    }

    #[test]
    fn symlinked_account_directory_pty_preserves_cargo_and_target_contents() {
        assert_symlinked_capture_directory("", CapturePath::Pty);
    }

    #[test]
    fn symlinked_account_directory_without_terminal_preserves_cargo_and_target_contents() {
        assert_symlinked_capture_directory("", CapturePath::NoTerminal);
    }

    #[test]
    fn symlinked_state_directory_pty_preserves_cargo_and_target_contents() {
        assert_symlinked_capture_directory("state", CapturePath::Pty);
    }

    #[test]
    fn symlinked_state_directory_without_terminal_preserves_cargo_and_target_contents() {
        assert_symlinked_capture_directory("state", CapturePath::NoTerminal);
    }

    #[test]
    fn symlinked_registration_directory_pty_preserves_cargo_and_target_contents() {
        assert_symlinked_capture_directory("state/pids", CapturePath::Pty);
    }

    #[test]
    fn symlinked_registration_directory_without_terminal_preserves_cargo_and_target_contents() {
        assert_symlinked_capture_directory("state/pids", CapturePath::NoTerminal);
    }

    /// A non-directory parent cannot abort cargo or change its argument handling.
    #[test]
    fn unusable_shared_parent_runs_original_cargo_and_returns_its_status() {
        for capture_path in [CapturePath::Pty, CapturePath::NoTerminal] {
            let toolchain = InstalledToolchain::new();
            fs::write(&toolchain.parent, b"keep parent file").expect("block parent creation");
            let arguments = ["check", "--quiet", "--message-format=json", "--", "a b", ""];
            let output = toolchain.run(capture_path, HomeSelection::Present, 0o066, &arguments);
            toolchain.assert_cargo(&output, 0o066, &arguments);
            assert_eq!(
                fs::read(&toolchain.parent).expect("parent file survives"),
                b"keep parent file"
            );
            assert_eq!(
                fs::read(toolchain.observations.join("environment")).expect("cargo environment"),
                UNCAPTURED_ENVIRONMENT
            );
        }
    }

    /// Failure to create the log is isolated inside setup even after directory repair.
    #[test]
    fn denied_log_creation_does_not_exit_the_posix_shell_before_cargo() {
        let toolchain = InstalledToolchain::new();
        // Establish the boot receipt, then deny a later log open without replacing a helper.
        let initial = toolchain.run(
            CapturePath::NoTerminal,
            HomeSelection::Present,
            0o077,
            &["build"],
        );
        toolchain.assert_cargo(&initial, 0o077, &["build"]);
        fs::remove_dir_all(toolchain.observations.join("root")).expect("remove first snapshot");
        set_mode(&toolchain.root, 0o500);
        let arguments = ["check", "--quiet", "--message-format=json"];
        let output = toolchain.run(
            CapturePath::NoTerminal,
            HomeSelection::Present,
            0o077,
            &arguments,
        );
        set_mode(&toolchain.root, 0o755);
        toolchain.assert_cargo(&output, 0o077, &arguments);
        assert_eq!(
            fs::read(toolchain.observations.join("environment")).expect("cargo environment"),
            UNCAPTURED_ENVIRONMENT
        );
        assert_eq!(
            entries(&toolchain.root.join("state/pids")),
            [] as [PathBuf; 0]
        );
    }

    /// With only one of descriptors 3 through 9 closed the shim has no pair to borrow,
    /// so cargo runs uncaptured with the caller's still open, ahead of argument rewriting
    /// and the capture exports.
    #[test]
    fn fewer_than_two_free_descriptors_run_cargo_uncaptured() {
        let arguments = [
            "check",
            "--quiet",
            "-q",
            "--message-format=json",
            "--",
            "a b",
            "-q",
        ];
        for free in ["3", "9"] {
            let held: Vec<&str> = ["3", "4", "5", "6", "7", "8", "9"]
                .into_iter()
                .filter(|descriptor| *descriptor != free)
                .collect();
            let descriptor = held[held.len() - 1];
            let toolchain = InstalledToolchain::new();
            let mut command = toolchain.no_terminal(&arguments);
            command
                .env(
                    "SHIM_TEST_CALLER_REDIRECTIONS",
                    held.iter()
                        .map(|held| {
                            format!("{held}>>\"$SHIM_TEST_OBSERVATIONS/descriptor-{held}\"")
                        })
                        .collect::<Vec<_>>()
                        .join(" "),
                )
                .env("SHIM_TEST_WRITE_DESCRIPTOR", descriptor);
            let output = command.output().expect("run installed shim to completion");
            toolchain.assert_cargo(&output, 0o066, &arguments);
            assert_eq!(output.stdout, b"cargo-stdout\n");
            assert_eq!(output.stderr, b"cargo-stderr\n");
            assert_eq!(
                toolchain.observed("environment"),
                UNCAPTURED_ENVIRONMENT,
                "descriptor {descriptor} is settled before the capture exports"
            );
            assert!(
                !toolchain.root.exists(),
                "descriptor {descriptor} is settled before setup publishes anything"
            );
            assert_eq!(
                toolchain.observed("descriptors"),
                toolchain.observed("caller-descriptors")
            );
            assert_eq!(
                toolchain.observed(&format!("descriptor-{descriptor}")),
                b"through the descriptor\n",
                "cargo writes through the caller's descriptor {descriptor}"
            );
        }
    }

    /// Captured cargo inherits only the caller's descriptors, including 8 and 9.
    #[test]
    fn caller_descriptors_reach_captured_cargo() {
        parallel_cases::run(["4", "8", "9"], |descriptor| {
            let toolchain = InstalledToolchain::new();
            toolchain.retain_capture_log();
            let mut command = toolchain.no_terminal(&["build"]);
            command
                .env(
                    "SHIM_TEST_CALLER_REDIRECTIONS",
                    format!("{descriptor}>>\"$SHIM_TEST_OBSERVATIONS/descriptor-{descriptor}\""),
                )
                .env("SHIM_TEST_WRITE_DESCRIPTOR", descriptor);
            let output = command.output().expect("run installed shim to completion");
            toolchain.assert_cargo(&output, 0o066, &["build"]);
            toolchain.assert_capture_modes(CapturePath::NoTerminal, &output);
            let shim_pid = String::from_utf8(toolchain.observed("shim-pid")).expect("ASCII pid");
            assert_eq!(
                toolchain.observed("environment"),
                format!("{shim_pid}\0always\x00100\0").as_bytes()
            );
            let caller = toolchain.observed("caller-descriptors");
            assert!(
                String::from_utf8_lossy(&caller)
                    .split_whitespace()
                    .any(|open| open == descriptor)
            );
            assert_eq!(toolchain.observed("descriptors"), caller);
            assert_eq!(
                toolchain.observed(&format!("descriptor-{descriptor}")),
                b"through the descriptor\n"
            );
        });
    }

    /// Cargo's stdout reaches the caller byte for byte around the pipe, and the log
    /// holds exactly what reached stderr, an unterminated last line included.
    #[test]
    fn no_terminal_streams_keep_their_bytes_and_the_log_matches_stderr() {
        let toolchain = InstalledToolchain::new();
        toolchain.retain_capture_log();
        let mut command = toolchain.no_terminal(&["build"]);
        command.env("SHIM_TEST_SCENARIO", "bytes");
        let output = command.output().expect("run installed shim to completion");
        toolchain.assert_cargo(&output, 0o066, &["build"]);
        assert_eq!(output.stdout, b"a\0b\n\n\n");
        assert_eq!(output.stderr, b"first line\nlast line, unterminated");
        assert_eq!(
            fs::read(toolchain.retained_log_path()).expect("read retained log"),
            output.stderr
        );
        let caller = toolchain.observed("caller-descriptors");
        assert_eq!(
            toolchain.observed("descriptors"),
            caller,
            "cargo holds neither descriptor the shim routes the pipe around on"
        );
        toolchain.assert_capture_modes(CapturePath::NoTerminal, &output);
    }

    /// A numeric cargo exit status comes back as the shim's own status.
    fn assert_no_terminal_cargo_exit_status(status: i32) {
        let toolchain = InstalledToolchain::new();
        let mut command = toolchain.no_terminal(&["build"]);
        command.env("SHIM_TEST_EXIT_STATUS", status.to_string());
        let output = command.output().expect("run installed shim to completion");
        assert_eq!(output.status.code(), Some(status), "{output:?}");
        assert_eq!(output.stdout, b"cargo-stdout\n");
        assert_eq!(output.stderr, b"cargo-stderr\n");
        toolchain.assert_capture_modes(CapturePath::NoTerminal, &output);
        toolchain.assert_cleaned_up();
    }

    #[test]
    fn no_terminal_returns_cargo_exit_status_zero() { assert_no_terminal_cargo_exit_status(0); }

    #[test]
    fn no_terminal_returns_cargo_exit_status_one() { assert_no_terminal_cargo_exit_status(1); }

    #[test]
    fn no_terminal_returns_cargo_exit_status_255() { assert_no_terminal_cargo_exit_status(255); }

    #[test]
    fn no_terminal_returns_cargo_sigkill_status() {
        let toolchain = InstalledToolchain::new();
        let mut command = toolchain.no_terminal(&["build"]);
        command.env("SHIM_TEST_SCENARIO", "kill");
        let output = command.output().expect("run installed shim to completion");
        // A shell reports death by signal 9 as 128 + 9.
        assert_eq!(output.status.code(), Some(137), "{output:?}");
        // The shell writes its own report of the killed cargo straight to stderr while
        // tee is still mirroring cargo's, so either line can come first.
        assert!(
            output
                .stderr
                .split_inclusive(|&byte| byte == b'\n')
                .any(|line| line == b"killed next\n"),
            "{output:?}"
        );
        toolchain.assert_cleaned_up();
    }

    /// A signal sent to the shim alone waits for cargo and preserves later stderr.
    fn assert_signal_to_the_shim_alone_waits_for_cargo(signal: &str, status: i32) {
        let toolchain = InstalledToolchain::new();
        let mut command = toolchain.no_terminal(&["build"]);
        command
            .env("SHIM_TEST_SCENARIO", "signal-shim")
            .env("SHIM_TEST_SIGNAL", signal);
        let run = toolchain.run_detached_after_start(command, |shim| {
            toolchain.wait_for_observation(shim, "cargo-held");
            let returned_while_cargo_was_held = shim
                .try_wait()
                .expect("inspect shim while cargo is held")
                .is_some();
            fs::write(toolchain.observations.join("release-cargo"), b"")
                .expect("release held cargo");
            assert!(
                !returned_while_cargo_was_held,
                "the shim returned on {signal} while cargo was held"
            );
        });
        assert_eq!(
            run.status.as_ref().and_then(ExitStatus::code),
            Some(status),
            "{signal}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            toolchain.observations.join("cargo-finished").exists(),
            "the shim returned on {signal} before cargo finished"
        );
        assert_eq!(run.stdout, b"");
        assert_eq!(run.stderr, b"after the signal\n", "{signal}");
        toolchain.assert_cleaned_up();
    }

    #[test]
    fn sighup_to_the_shim_alone_waits_for_cargo() {
        assert_signal_to_the_shim_alone_waits_for_cargo("HUP", 129);
    }

    #[test]
    fn sigint_to_the_shim_alone_waits_for_cargo() {
        assert_signal_to_the_shim_alone_waits_for_cargo("INT", 130);
    }

    #[test]
    fn sigterm_to_the_shim_alone_waits_for_cargo() {
        assert_signal_to_the_shim_alone_waits_for_cargo("TERM", 143);
    }

    /// An interrupt to the caller's whole process group reaches cargo, tee and the shim
    /// together: tee keeps mirroring while cargo stops, and the shim exits after cargo.
    #[test]
    fn interrupt_to_the_process_group_lets_cargo_finish_first() {
        let toolchain = InstalledToolchain::new();
        let mut command = toolchain.no_terminal(&["build"]);
        command
            .env("SHIM_TEST_SCENARIO", "interrupt-group")
            .process_group(0);
        let run = toolchain.run_detached_after_start(command, |shim| {
            toolchain.wait_for_observation(shim, "cargo-stopping");
            let group = rustix::process::Pid::from_raw(shim.id().cast_signed())
                .expect("the launched shim has a positive process group");
            rustix::process::kill_process_group(group, rustix::process::Signal::INT)
                .expect("interrupt the shim while cargo completes its shutdown");
        });
        assert_eq!(
            run.status.as_ref().and_then(ExitStatus::code),
            Some(130),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            toolchain.observations.join("cargo-finished").exists(),
            "the shim returned before cargo finished stopping"
        );
        assert_eq!(run.stderr, b"shutting down\n");
        toolchain.assert_cleaned_up();
    }

    /// A process cargo leaves running holds the caller's stdout and nothing of the
    /// shim's, so the shim returns when cargo does rather than when that process ends.
    #[test]
    fn process_left_behind_by_cargo_does_not_hold_the_shim() {
        let toolchain = InstalledToolchain::new();
        let mut command = toolchain.no_terminal(&["build"]);
        command.env("SHIM_TEST_SCENARIO", "leave-child");
        let run = toolchain.run_detached(command);
        let child = String::from_utf8(toolchain.observed("child-pid")).expect("ASCII pid");
        let stopped = Command::new("kill")
            .arg(&child)
            .status()
            .expect("stop the process cargo left behind");
        assert!(stopped.success(), "cargo left process {child} running");
        assert_eq!(
            run.status.as_ref().and_then(ExitStatus::code),
            Some(37),
            "the shim waited on the process cargo left behind"
        );
        toolchain.assert_cleaned_up();
    }

    /// A closed stdout or stderr cannot be written through, and cargo still runs with
    /// the streams the caller left it; a closed stdout sends it uncaptured.
    #[test]
    fn closed_stdout_or_stderr_runs_cargo_uncaptured() {
        for (redirection, stdout, stderr) in [
            ("1>&-", b"".as_slice(), b"cargo-stderr\n".as_slice()),
            ("2>&-", b"cargo-stdout\n", b""),
        ] {
            let toolchain = InstalledToolchain::new();
            let mut command = toolchain.no_terminal(&["build"]);
            command.env("SHIM_TEST_CALLER_REDIRECTIONS", redirection);
            let output = command.output().expect("run installed shim to completion");
            toolchain.assert_cargo(&output, 0o066, &["build"]);
            assert_eq!(output.stdout, stdout, "{redirection}");
            assert_eq!(output.stderr, stderr, "{redirection}");
            // bash opens the shim script itself on the closed descriptor 2, so only a
            // closed stdout is sure to reach the shim's probe closed.
            if redirection == "1>&-" {
                assert_eq!(toolchain.observed("environment"), UNCAPTURED_ENVIRONMENT);
                assert_eq!(
                    toolchain.observed("capture-fallback"),
                    b"terminal: stdout or stderr is closed"
                );
                assert!(!toolchain.root.exists());
            }
        }
    }

    /// A relative home cannot become an absolute registration prefix or argc.
    fn assert_relative_home_is_omitted(capture_path: CapturePath, home: &'static str) {
        let toolchain = InstalledToolchain::new();
        let output = toolchain.run(
            capture_path,
            HomeSelection::Relative(home),
            0o066,
            &["build"],
        );
        toolchain.assert_cargo(&output, 0o066, &["build"]);
        toolchain.assert_capture_modes(capture_path, &output);
        let inherited = fs::read(toolchain.observations.join("directory-fields"))
            .expect("cargo records its unchanged HOME");
        assert_eq!(
            inherited.split(|byte| *byte == 0).nth(1),
            Some(home.as_bytes())
        );
        let registrations = entries(&toolchain.observations.join("root/state/pids"));
        let registration = fs::read(&registrations[0]).expect("extended registration");
        let fields: Vec<_> = registration
            .strip_suffix(&[0])
            .expect("terminated record")
            .split(|byte| *byte == 0)
            .collect();
        assert_eq!(&fields[6..], [b"".as_slice(), b"1", b"build"]);
    }

    #[test]
    fn pty_omits_relative_home_path_from_registration_but_preserves_it_for_cargo() {
        assert_relative_home_is_omitted(CapturePath::Pty, "relative/home");
    }

    #[test]
    fn no_terminal_omits_relative_home_path_from_registration_but_preserves_it_for_cargo() {
        assert_relative_home_is_omitted(CapturePath::NoTerminal, "relative/home");
    }

    #[test]
    fn pty_omits_numeric_relative_home_from_registration_but_preserves_it_for_cargo() {
        assert_relative_home_is_omitted(CapturePath::Pty, "1");
    }

    #[test]
    fn no_terminal_omits_numeric_relative_home_from_registration_but_preserves_it_for_cargo() {
        assert_relative_home_is_omitted(CapturePath::NoTerminal, "1");
    }

    /// Accounts without a home environment still reach cargo and publish capture.
    #[test]
    fn unset_home_does_not_abort_either_capture_path() {
        parallel_cases::run(
            [CapturePath::Pty, CapturePath::NoTerminal],
            |capture_path| {
                let toolchain = InstalledToolchain::new();
                let output = toolchain.run(capture_path, HomeSelection::Unset, 0o077, &["build"]);
                toolchain.assert_cargo(&output, 0o077, &["build"]);
                toolchain.assert_capture_modes(capture_path, &output);
            },
        );
    }
    #[derive(Clone, Copy, Debug)]
    enum MirrorStartup {
        MissingShell,
        MissingTee,
        FailedShell,
        InheritedFallback,
        DescriptorLimit,
        OccupiedDescriptors,
        PublicationFailure,
    }

    #[test]
    fn a_native_mirror_keeps_cargo_streams_without_shell_utilities() {
        parallel_cases::run(
            [
                MirrorStartup::MissingShell,
                MirrorStartup::MissingTee,
                MirrorStartup::FailedShell,
                MirrorStartup::InheritedFallback,
            ],
            |startup| assert_mirror_startup(startup, &["build", "--", "a b", ""]),
        );
    }

    #[test]
    fn a_native_mirror_setup_failure_runs_original_cargo_without_artifacts() {
        parallel_cases::run(
            [
                MirrorStartup::DescriptorLimit,
                MirrorStartup::OccupiedDescriptors,
                MirrorStartup::PublicationFailure,
            ],
            |startup| {
                for arguments in [
                    vec!["build", "--", "a b", ""],
                    vec!["build", "--quiet", "--message-format=json", "--", "a b", ""],
                ] {
                    assert_mirror_startup(startup, &arguments);
                }
            },
        );
    }

    /// `mirror_startup_command` supplies real stream and filesystem failures to the native entry.
    fn mirror_startup_command(fixture: &InstalledToolchain, startup: MirrorStartup) -> Command {
        let mut command = Command::new("/bin/sh");
        let setup = match startup {
            MirrorStartup::DescriptorLimit => {
                let limit = if cfg!(target_os = "macos") {
                    MACOS_PUBLICATION_FAILURE_DESCRIPTOR_LIMIT
                } else {
                    LINUX_PIPE_SETUP_FAILURE_DESCRIPTOR_LIMIT
                };
                format!("export SHIM_TEST_DESCRIPTOR_LIMIT=$(ulimit -Sn); ulimit -Sn {limit}")
            },
            MirrorStartup::OccupiedDescriptors => OCCUPY_CAPTURE_DESCRIPTORS.to_owned(),
            _ => String::new(),
        };
        let shim = fixture.bin.join("cargo");
        match startup {
            MirrorStartup::DescriptorLimit
            | MirrorStartup::OccupiedDescriptors
            | MirrorStartup::PublicationFailure => {
                command
                    .args([
                        "-c",
                        &format!("{CLOSE_CAPTURE_DESCRIPTORS}\n{setup}\nexec \"$@\""),
                        "mirror-startup",
                    ])
                    .arg(env!("CARGO_BIN_EXE_cargo-tile"))
                    .arg(CAPTURE_SHIM_ARGUMENT)
                    .arg(&shim)
                    .arg(&fixture.parent);
            },
            MirrorStartup::MissingShell
            | MirrorStartup::MissingTee
            | MirrorStartup::FailedShell
            | MirrorStartup::InheritedFallback => {
                // The shell applies CLOSE_CAPTURE_DESCRIPTORS before it sources the shim.
                command
                    .args(["-c", &format!("{CLOSE_CAPTURE_DESCRIPTORS}\n. \"$0\"")])
                    .arg(&shim);
            },
        }
        if matches!(
            startup,
            MirrorStartup::OccupiedDescriptors | MirrorStartup::PublicationFailure
        ) {
            fs::create_dir_all(fixture.root.join("state/pids"))
                .expect("prepare empty capture directories");
        }
        if matches!(startup, MirrorStartup::PublicationFailure) {
            let uid = fs::metadata(fixture.directory.path())
                .expect("fixture owner")
                .uid();
            fs::create_dir(fixture.parent.join(format!(".setup-v4-{uid}")))
                .expect("block the setup receipt");
        }
        command
    }

    fn assert_mirror_startup(startup: MirrorStartup, arguments: &[&str]) {
        let fixture = InstalledToolchain::for_live_capture();
        // `DescriptorLimit` uses bash because dash needs at least 11 descriptors to open a script.
        let interpreter = if matches!(startup, MirrorStartup::DescriptorLimit) {
            program_on_path("bash")
        } else {
            PathBuf::from("/bin/sh")
        };
        write_executable(
            &fixture.bin.join("cargo-tile-real"),
            &format!(
                "#!{}\n{}",
                interpreter.display(),
                r#"if [ -n "${SHIM_TEST_DESCRIPTOR_LIMIT-}" ]; then
    ulimit -Sn "$SHIM_TEST_DESCRIPTOR_LIMIT"
fi
printf 'call\n' >> "$SHIM_TEST_OBSERVATIONS/calls"
printf '%s\000' "$@" > "$SHIM_TEST_OBSERVATIONS/arguments"
printf '%s\000' "${CARGOTILE_NESTED-unset}" "${CARGO_TERM_PROGRESS_WHEN-unset}" "${CARGO_TERM_PROGRESS_WIDTH-unset}" > "$SHIM_TEST_OBSERVATIONS/environment"
printf '%s' "${@CAPTURE_FALLBACK_ENV@-}" > "$SHIM_TEST_OBSERVATIONS/capture-fallback"
printf 'original stdout\n'
printf 'original stderr\n' >&2
exit 43
"#
            ),
        );
        if matches!(startup, MirrorStartup::FailedShell) {
            write_executable(&fixture.bin.join("sh"), "#!/bin/sh\nexit 19\n");
        }
        if matches!(startup, MirrorStartup::MissingTee) {
            symlink("/bin/sh", fixture.bin.join("sh")).expect("provide sh without tee");
        }
        let mut command = mirror_startup_command(&fixture, startup);
        command.env_remove(CAPTURE_FALLBACK_ENV);
        if matches!(startup, MirrorStartup::InheritedFallback) {
            command.env(CAPTURE_FALLBACK_ENV, "terminal: old");
        }
        let child = command
            .args(arguments)
            .env("PATH", &fixture.bin)
            .env("HOME", fixture.directory.path().join("home"))
            .env("SHIM_TEST_OBSERVATIONS", &fixture.observations)
            .env_remove("CARGOTILE_NESTED")
            .env_remove("CARGO_TERM_PROGRESS_WHEN")
            .env_remove("CARGO_TERM_PROGRESS_WIDTH")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start cargo with the selected pump startup condition");
        let native_pid = child.id();
        let output = child
            .wait_with_output()
            .expect("run cargo with the selected pump startup condition");
        assert_eq!(output.status.code(), Some(43), "{output:?}");
        let expected: Vec<u8> = arguments
            .iter()
            .flat_map(|argument| argument.bytes().chain(std::iter::once(0)))
            .collect();
        assert_eq!(fixture.observed("arguments"), expected);
        assert_eq!(
            fixture.observed("calls"),
            b"call\n",
            "cargo runs exactly once"
        );
        assert_mirror_capture(&fixture, startup, native_pid, &output);
        assert_eq!(output.stdout, b"original stdout\n");
        assert_eq!(output.stderr, b"original stderr\n");
        fixture.assert_cleaned_up();
    }

    /// `assert_mirror_capture` checks the transport and the cause recorded by cargo.
    fn assert_mirror_capture(
        fixture: &InstalledToolchain,
        startup: MirrorStartup,
        native_pid: u32,
        output: &Output,
    ) {
        let fallback = fixture.observed("capture-fallback");
        let fallback = String::from_utf8_lossy(&fallback);
        let expected_cause = match startup {
            MirrorStartup::OccupiedDescriptors => CAPTURE_FALLBACK_TERMINAL_PREFIX,
            MirrorStartup::DescriptorLimit => {
                // `DescriptorLimit` exhausts descriptors during publication on macOS and during
                // pipe setup on Linux.
                if cfg!(target_os = "macos") {
                    CAPTURE_FALLBACK_PUBLICATION_PREFIX
                } else {
                    CAPTURE_FALLBACK_STARTUP_PREFIX
                }
            },
            MirrorStartup::PublicationFailure => CAPTURE_FALLBACK_PUBLICATION_PREFIX,
            MirrorStartup::MissingShell
            | MirrorStartup::MissingTee
            | MirrorStartup::FailedShell
            | MirrorStartup::InheritedFallback => "",
        };
        if expected_cause.is_empty() {
            assert_eq!(
                fallback,
                "",
                "the {startup:?} row must capture without a cause; shim status: {}; shim stderr: {}; capture fallback: {fallback}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                fixture.observed("environment"),
                format!("{native_pid}\0always\x00100\0").as_bytes(),
                "the {startup:?} utility row must run native capture; shim status: {}; shim stderr: {}; capture fallback: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr),
                fallback
            );
        } else {
            assert_eq!(fixture.observed("environment"), UNCAPTURED_ENVIRONMENT);
            assert!(
                fallback.starts_with(expected_cause),
                "{startup:?}: {fallback}; {output:?}"
            );
            assert!(
                fallback.len() > expected_cause.len(),
                "the cause includes the error: {fallback}"
            );
            if matches!(startup, MirrorStartup::OccupiedDescriptors) {
                let free_descriptors = fallback[expected_cause.len()..]
                    .split_once(CAPTURE_FALLBACK_FREE_DESCRIPTOR_LABEL)
                    .and_then(|(count, _)| count.parse::<usize>().ok());
                assert_eq!(
                    free_descriptors,
                    Some(0),
                    "expected zero free descriptors: {fallback}"
                );
            }
        }
    }

    /// Give the fallback fixture separate terminals for stdout and stderr.
    fn pty_stream_relay(prepared: &Command) -> Command {
        let mut terminal = Command::new("python3");
        terminal
            .arg("-c")
            .arg(
                r#"
import os, pty, subprocess, sys, termios

def relay(master, slave, output):
    # The fixture writes text. Use NUL to mark the end without closing the slave.
    os.write(slave, b"\0")
    while data := os.read(master, 65536):
        if data.endswith(b"\0"):
            output.write(data[:-1])
            break
        output.write(data)
    os.close(slave)
    os.close(master)

out_master, out_slave = pty.openpty()
err_master, err_slave = pty.openpty()
for slave in (out_slave, err_slave):
    settings = termios.tcgetattr(slave)
    settings[1] &= ~termios.OPOST
    settings[3] &= ~termios.ECHO
    termios.tcsetattr(slave, termios.TCSANOW, settings)
# The two short lines fit in the PTYs. Let the child exit before reading them.
# Keep both slaves open because macOS discards unread output on the last close.
child = subprocess.run(sys.argv[1:], stdin=out_slave, stdout=out_slave, stderr=err_slave)
relay(out_master, out_slave, sys.stdout.buffer)
relay(err_master, err_slave, sys.stderr.buffer)
sys.exit(child.returncode)
"#,
            )
            .arg("/bin/sh")
            .args(prepared.get_args());
        for (key, value) in prepared.get_envs() {
            if let Some(value) = value {
                terminal.env(key, value);
            } else {
                terminal.env_remove(key);
            }
        }
        if let Some(directory) = prepared.get_current_dir() {
            terminal.current_dir(directory);
        }
        terminal
    }

    /// The log and registration fit, but the socket path exceeds both Unix limits.
    #[test]
    fn a_long_pty_socket_path_runs_plain_cargo_and_removes_the_publication() {
        let fixture = InstalledToolchain::with_capture_parent(
            CaptureFixtureInstallation::CompiledEntry,
            &"x".repeat(108),
        );
        let arguments = PTY_FALLBACK_ARGUMENTS;
        let output = fixture.run(CapturePath::Pty, HomeSelection::Present, 0o066, arguments);
        fixture.assert_cargo(&output, 0o066, arguments);
        assert_eq!(fixture.observed("environment"), UNCAPTURED_ENVIRONMENT);
        assert!(
            fixture
                .observed("capture-fallback")
                .starts_with(CAPTURE_FALLBACK_STARTUP_PREFIX.as_bytes()),
            "{output:?}"
        );
        fixture.assert_cleaned_up();
    }

    #[test]
    fn a_pty_helper_that_exits_before_cargo_runs_falls_back_without_artifacts() {
        for startup_directory in [
            "startup",
            "startup-in-a-long-temporary-directory-like-the-handler-gate-session-directory",
        ] {
            let fixture = InstalledToolchain::for_live_capture();
            write_executable(
                &fixture.bin.join("script"),
                r#"#!/bin/sh
printf helper > "$SHIM_TEST_OBSERVATIONS/helper"
printf '%s' "$CARGO_TILE_PTY_START_SOCKET" > "$SHIM_TEST_OBSERVATIONS/startup-socket"
exit 19
"#,
            );
            write_executable(
                &fixture.bin.join("cargo-tile-real"),
                r#"#!/bin/sh
printf '%s\000' "$@" > "$SHIM_TEST_OBSERVATIONS/arguments"
printf '%s\000' "${CARGOTILE_NESTED-unset}" "${CARGO_TERM_PROGRESS_WHEN-unset}" "${CARGO_TERM_PROGRESS_WIDTH-unset}" > "$SHIM_TEST_OBSERVATIONS/environment"
printf '%s' "${@CAPTURE_FALLBACK_ENV@-}" > "$SHIM_TEST_OBSERVATIONS/capture-fallback"
printf 'original stdout\n'
printf 'original stderr\n' >&2
exit 43
"#,
            );
            let arguments = PTY_FALLBACK_ARGUMENTS;
            let temporary = fixture.directory.path().join(startup_directory);
            fs::create_dir(&temporary).expect("create private socket directory");
            let prepared = fixture.prepare(
                CapturePath::NoTerminal,
                HomeSelection::Present,
                0o066,
                arguments,
            );
            let output = pty_stream_relay(&prepared)
                .env("TMPDIR", &temporary)
                .stdin(Stdio::null())
                .output()
                .expect("run with failed inner PTY helper");
            assert_eq!(fixture.observed("helper"), b"helper");
            assert_eq!(output.status.code(), Some(43), "{output:?}");
            assert_eq!(output.stdout, b"original stdout\n");
            assert_eq!(output.stderr, b"original stderr\n");
            let expected: Vec<u8> = arguments
                .iter()
                .flat_map(|argument| argument.bytes().chain(std::iter::once(0)))
                .collect();
            assert_eq!(fixture.observed("arguments"), expected);
            assert_eq!(fixture.observed("environment"), UNCAPTURED_ENVIRONMENT);
            fixture.assert_cleaned_up();
            assert_eq!(entries(&temporary).len(), 0, "startup socket is removed");
            let socket_path = PathBuf::from(
                String::from_utf8(fixture.observed("startup-socket")).expect("UTF-8 socket path"),
            );
            for path in [
                socket_path.as_path(),
                socket_path.parent().expect("private socket directory"),
            ] {
                assert_eq!(
                    fs::symlink_metadata(path)
                        .expect_err("startup artifact is removed")
                        .kind(),
                    std::io::ErrorKind::NotFound,
                    "{}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn empty_progress_settings_use_the_capture_defaults() {
        let fixture = InstalledToolchain::new();
        let output = fixture
            .no_terminal(&["build"])
            .env("CARGO_TERM_PROGRESS_WHEN", "")
            .env("CARGO_TERM_PROGRESS_WIDTH", "")
            .output()
            .expect("run with empty progress settings");
        fixture.assert_cargo(&output, 0o066, &["build"]);
        let environment =
            fs::read(fixture.observations.join("environment")).expect("cargo environment");
        let fields: Vec<_> = environment.split(|byte| *byte == 0).collect();
        assert_eq!(fields[1], b"always");
        assert_eq!(fields[2], b"100");
    }

    #[test]
    fn installed_native_capture_birth_matches_an_independent_pid_read() {
        let fixture = InstalledToolchain::new();
        let output = fixture
            .no_terminal(&["build"])
            .env("SHIM_TEST_SCENARIO", "observe-birth")
            .output()
            .expect("run installed capture identity check");
        fixture.assert_cargo(&output, 0o066, &["build"]);
        let paths = entries(&fixture.observations.join("root/state/pids"));
        assert_eq!(paths.len(), 1);
        let record = fs::read(&paths[0]).expect("published registration");
        let fields: Vec<_> = record.split(|byte| *byte == 0).collect();
        let pid = String::from_utf8(fixture.observed("shim-pid")).expect("decimal runner pid");
        assert!(
            paths[0]
                .file_name()
                .expect("registration name")
                .as_encoded_bytes()
                .starts_with(format!("{pid}.").as_bytes())
        );
        #[cfg(target_os = "linux")]
        let birth = {
            let stat = String::from_utf8(fixture.observed("shim-stat")).expect("live proc stat");
            let (process, fields) = stat.rsplit_once(") ").expect("proc comm terminator");
            assert!(process.starts_with(&format!("{pid} (")));
            fields
                .split_whitespace()
                .nth(19)
                .expect("proc birth field")
                .to_owned()
        };
        #[cfg(target_os = "macos")]
        let birth = String::from_utf8(fixture.observed("birth"))
            .expect("independent birth observation")
            .trim_end_matches('\n')
            .to_owned();
        assert_ne!(birth, "");
        assert_eq!(fields[3], birth.as_bytes());
    }

    #[test]
    fn native_setup_reuses_one_boot_receipt() {
        let fixture =
            InstalledToolchain::with_installation(CaptureFixtureInstallation::InstallCommand);
        let first = fixture.run(
            CapturePath::NoTerminal,
            HomeSelection::Present,
            0o077,
            &["build"],
        );
        fixture.assert_cargo(&first, 0o077, &["build"]);
        let uid = fs::metadata(fixture.directory.path())
            .expect("fixture owner")
            .uid();
        let receipt = fixture.parent.join(format!(".setup-v4-{uid}"));
        let past = std::time::UNIX_EPOCH + Duration::from_secs(1);
        fs::File::options()
            .write(true)
            .open(&receipt)
            .expect("first call writes setup receipt")
            .set_times(fs::FileTimes::new().set_modified(past))
            .expect("set receipt time");
        let written = fs::metadata(&receipt)
            .expect("setup receipt")
            .modified()
            .expect("receipt time");
        let second = fixture.run(
            CapturePath::NoTerminal,
            HomeSelection::Present,
            0o077,
            &["build"],
        );
        fixture.assert_cargo(&second, 0o077, &["build"]);
        assert_eq!(
            fs::metadata(&receipt)
                .expect("retained receipt")
                .modified()
                .expect("retained receipt time"),
            written
        );
    }

    #[test]
    fn native_capture_needs_no_setup_helper_process() {
        let toolchain = InstalledToolchain::new();
        for name in [
            "id", "dirname", "readlink", "ps", "awk", "uname", "sysctl", "date", "uuidgen", "find",
            "chmod", "mkdir", "ln", "rm",
        ] {
            write_executable(&toolchain.bin.join(name), "#!/bin/sh\nexit 99\n");
        }
        let output = toolchain.run(
            CapturePath::NoTerminal,
            HomeSelection::Present,
            0o077,
            &["build", "a b", ""],
        );
        toolchain.assert_cargo(&output, 0o077, &["build", "a b", ""]);
        toolchain.assert_capture_modes(CapturePath::NoTerminal, &output);
    }

    #[test]
    fn native_capture_returns_a_fast_cargo_signal() {
        let toolchain = InstalledToolchain::new();
        let mut command = toolchain.no_terminal(&["build"]);
        command
            .env("SHIM_TEST_SCENARIO", "exit-signal")
            .env("SHIM_TEST_SIGNAL", "TERM");
        let output = command.output().expect("run terminated cargo");
        assert_eq!(output.status.code(), Some(143));
        assert_eq!(output.stderr, b"cargo signal\n");
        toolchain.assert_cleaned_up();
    }

    #[test]
    fn unavailable_uuid_utilities_keep_cargo_permissions_and_native_capture() {
        let toolchain = InstalledToolchain::new();
        let cat = Command::new("sh")
            .args(["-c", "command -v cat"])
            .output()
            .expect("locate native cat for unrelated fixture reads");
        assert!(cat.status.success());
        let cat = String::from_utf8(cat.stdout).expect("UTF-8 utility path");
        write_executable(
            &toolchain.bin.join("cat"),
            &format!(
                r#"#!/bin/sh
case "$1" in /proc/sys/kernel/random/uuid) exit 1 ;; esac
exec {} "$@"
"#,
                shell_word(cat.trim_end())
            ),
        );
        write_executable(&toolchain.bin.join("uuidgen"), "#!/bin/sh\nexit 1\n");
        let arguments = ["check", "--quiet", "--release", "--", "a b", ""];
        let output = toolchain.run(
            CapturePath::NoTerminal,
            HomeSelection::Present,
            0o066,
            &arguments,
        );
        toolchain.assert_cargo(&output, 0o066, &arguments);
        assert_eq!(output.stdout, b"cargo-stdout\n");
        assert_eq!(output.stderr, b"cargo-stderr\n");
        toolchain.assert_capture_modes(CapturePath::NoTerminal, &output);
    }
}
