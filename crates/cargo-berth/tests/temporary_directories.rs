#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

//! Repository builders release their temporary storage on return and unwinding.
//! The file also holds the direct checks of the shared fixtures.

mod support;

use std::env;
use std::error::Error;
use std::fs;
use std::io;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt as _;
use std::panic;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use support::fixtures;

use crate::fixtures::CommandDeadlineExt as _;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::FIXTURE_CACHE_ROOT_ENV;
use crate::fixtures::FixtureCommand as Command;
use crate::fixtures::IntegrationRepository;
use crate::fixtures::RepositoryTemplate;
use crate::fixtures::TestProcessGroup;
use crate::fixtures::copy_git_repository_seed;
use crate::fixtures::fixture_cache_root;
use crate::fixtures::fixture_git_command;
use crate::fixtures::fixture_tempdir;

const CACHE_WAIT_LIMIT: Duration = Duration::from_millis(500);
const CACHE_CHECK_INTERVAL: Duration = Duration::from_millis(5);
/// `ps` starts the state of a process that ended but is not collected with this letter.
const ENDED_PROCESS_STATE: char = 'Z';
const EXPECTED_SCRATCH_PARENT: &str = "CARGO_BERTH_SCRATCH_EXPECTED_PARENT";
const FIXTURE_EXIT_ENVIRONMENT: &str = "CARGO_BERTH_TEMPORARY_FIXTURE_EXIT";
const FIXTURE_PANIC: &str = "exercise repository cleanup while unwinding";
const SCRATCH_PARENT_OVERRIDE: &str = "CARGO_BERTH_TEST_SCRATCH_PARENT";
const TEST_NAME: &str = "repository_builders_leave_no_temporary_directory_after_return_or_panic";

#[test]
fn template_setup_preserves_builder_failure_when_home_cleanup_fails()
-> Result<(), Box<dyn std::error::Error>> {
    let proof = fixture_tempdir("template-home-proof-");
    let builder = proof.path().join("builder");
    fs::write(&builder, "#!/bin/sh\n: > \"$HOME/leaked\"\nexit 7\n")?;
    fs::set_permissions(&builder, fs::Permissions::from_mode(0o700))?;
    let setup = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/setup-recorded-templates.sh");
    let output = Command::new("bash")
        .arg(setup)
        .env("CARGO_BERTH_TEMPLATE_BUILDER", &builder)
        .env(FIXTURE_CACHE_ROOT_ENV, proof.path().join("cache"))
        .bounded_output()?;
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    assert!(String::from_utf8(output.stderr)?.contains("Directory not empty"));
    Ok(())
}

#[test]
fn scratch_wrapper_names_leaks_and_preserves_clean_panics() -> Result<(), Box<dyn std::error::Error>>
{
    const CHILD_MODE: &str = "CARGO_BERTH_SCRATCH_PROOF";
    const NAME: &str = "scratch_wrapper_names_leaks_and_preserves_clean_panics";
    if let Ok(mode) = env::var(CHILD_MODE) {
        return run_scratch_proof_child(&mode);
    }

    let wrapper =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/check-test-scratch.sh");
    for mode in ["tmp", "fixture", "panic", "exit", "signal"] {
        let proof = fixture_tempdir("scratch-proof-");
        let binaries = proof.path().join("debug/deps");
        fs::create_dir_all(&binaries)?;
        let executable = binaries.join("proof-test");
        symlink(env::current_exe()?, &executable)?;
        let proof_root = fs::canonicalize(proof.path())?;
        let fixture_cache = proof_root.join("fixture-cache");
        let mut command = Command::new(&wrapper);
        let expected_parent = if mode == "tmp" {
            command.env_remove(SCRATCH_PARENT_OVERRIDE);
            fixture_cache.join("private")
        } else {
            let override_parent = proof_root.join("override");
            command.env(SCRATCH_PARENT_OVERRIDE, &override_parent);
            override_parent
        };
        command
            .arg(executable)
            .args(["--exact", NAME, "--nocapture"])
            .env(CHILD_MODE, mode)
            .env(FIXTURE_CACHE_ROOT_ENV, fixture_cache)
            .env("NEXTEST_TEST_NAME", format!("{NAME}::{mode}"))
            .env("HOME", &proof_root)
            .env("XDG_CONFIG_HOME", &proof_root)
            .env("GIT_CONFIG", proof_root.join("ambient-git-config"))
            .env(
                "GIT_CONFIG_GLOBAL",
                proof_root.join("ambient-global-config"),
            )
            .env(
                "GIT_CONFIG_SYSTEM",
                proof_root.join("ambient-system-config"),
            )
            .env("GIT_CONFIG_NOSYSTEM", "0")
            .env("GIT_CONFIG_PARAMETERS", "invalid ambient config")
            .env("GIT_CONFIG_COUNT", "invalid ambient count")
            .env(EXPECTED_SCRATCH_PARENT, &expected_parent);
        let output = command.bounded_output()?;
        let stderr = String::from_utf8(output.stderr)?;
        let remaining = fs::read_dir(&expected_parent)?.collect::<Result<Vec<_>, _>>()?;
        if matches!(mode, "tmp" | "fixture") {
            assert_eq!(output.status.code(), Some(1), "{stderr}");
            assert!(
                stderr.contains(&format!("test {NAME}::{mode} left scratch paths:")),
                "{stderr}"
            );
            assert_eq!(remaining.len(), 0);
            let leaked = stderr
                .lines()
                .find(|line| line.starts_with("  "))
                .map(|line| Path::new(line.trim()))
                .ok_or("the wrapper should report the leaked path")?;
            assert!(!leaked.exists());
            assert!(stderr.contains(&leaked.display().to_string()), "{stderr}");
            println!("{mode}: {stderr}");
        } else {
            if mode == "signal" {
                assert_eq!(output.status.signal(), Some(15), "{stderr}");
            } else {
                assert_eq!(
                    output.status.code(),
                    Some(if mode == "panic" { 101 } else { 7 }),
                    "{stderr}"
                );
            }
            assert!(remaining.is_empty(), "{mode}: {remaining:?}");
            assert!(!stderr.contains("left scratch paths"), "{stderr}");
            if mode == "panic" {
                assert!(
                    stderr.contains("deliberate panic after TempDir ownership"),
                    "{stderr}"
                );
            }
        }
    }
    Ok(())
}

/// Execute one scratch ownership scenario in the wrapper's child process.
fn run_scratch_proof_child(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    let expected_parent = env::var_os(EXPECTED_SCRATCH_PARENT)
        .ok_or("the proof needs its expected scratch parent")?;
    assert_eq!(
        env::temp_dir().parent(),
        Some(Path::new(&expected_parent)),
        "scratch parent for {mode}"
    );
    assert_eq!(
        env::var_os("HOME").as_deref(),
        Some(env::temp_dir().as_os_str())
    );
    assert_eq!(
        env::var_os("XDG_CONFIG_HOME").as_deref(),
        Some(env::temp_dir().as_os_str()),
    );
    for variable in [
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_NOSYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
    ] {
        assert!(env::var_os(variable).is_none(), "{variable} reached Git");
    }
    if mode == "panic" {
        let temporary = tempfile::tempdir()?;
        let fixture = fixture_tempdir("panic-fixture-");
        assert_eq!(temporary.path().parent(), fixture.path().parent());
        eprintln!("deliberate panic after TempDir ownership is established");
        panic::resume_unwind(Box::new("exercise scratch cleanup while unwinding"));
    }
    if mode == "exit" {
        std::process::exit(7);
    }
    if mode == "signal" {
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::TERM)?;
        return Err("signal proof process should terminate".into());
    }
    // Only this subprocess creates a deliberate leak. The wrapper reports and removes it.
    let root = match mode {
        "tmp" => env::temp_dir(),
        "fixture" => {
            let fixture = fixture_tempdir("proof-");
            fixture
                .path()
                .parent()
                .ok_or("fixture needs a parent")?
                .to_owned()
        },
        _ => return Err("unknown scratch proof mode".into()),
    };
    let discovery = fixture_git_command()
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&root)
        .bounded_output()?;
    assert!(!discovery.status.success());
    assert!(String::from_utf8(discovery.stderr)?.contains("not a git repository"));
    fs::create_dir(root.join("deliberately-left-folder"))?;
    Ok(())
}

#[test]
fn shared_shell_scripts_use_the_repository_fixture_cache_root() {
    // This assertion checks hard links on the cache filesystem.
    let cache = fixture_cache_root();
    let parent = cache.join("private");
    fs::create_dir_all(&parent).expect("cache fixture parent should exist");
    let temporary = tempfile::Builder::new()
        .prefix("shared-script-")
        .tempdir_in(parent)
        .expect("script fixture should share the cache filesystem");
    let script = temporary.path().join("script");
    DirectorySnapshot::write_shared_shell_script(&script, "#!/bin/sh\nprintf cache-root\n");
    let installed = fs::metadata(&script).expect("installed script should exist");
    let contents = fs::read(&script).expect("installed script should read");
    let cache = cache.join("executables");
    let cached = fs::read_dir(&cache)
        .expect("shared scripts should live beside the repository fixture caches")
        .map(|entry| entry.expect("cached executable entry should read").path())
        .any(|path| {
            if fs::read(&path).expect("cached executable should read") != contents {
                return false;
            }
            let metadata = fs::metadata(path).expect("cached executable should exist");
            assert_eq!(metadata.dev(), installed.dev());
            assert_eq!(
                metadata.ino(),
                installed.ino(),
                "same-device installation should hard link"
            );
            true
        });
    assert!(
        cached,
        "installed script should link to {}",
        cache.display()
    );
}

/// The child publishes a symlink only after it can use the cache.
fn reported_cache(report: &Path) -> io::Result<PathBuf> {
    let deadline = Instant::now() + CACHE_WAIT_LIMIT;
    while !report.is_symlink() && Instant::now() < deadline {
        thread::sleep(CACHE_CHECK_INTERVAL);
    }
    fs::read_link(report)
}

fn assert_cache_removed(parent: &Path) -> io::Result<()> {
    let deadline = Instant::now() + CACHE_WAIT_LIMIT;
    while let Some(entry) = fs::read_dir(parent)?.next() {
        let remaining = entry?.path();
        assert!(
            Instant::now() < deadline,
            "cleanup left {}",
            remaining.display()
        );
        thread::sleep(CACHE_CHECK_INTERVAL);
    }
    Ok(())
}

#[test]
fn direct_fixture_cache_ends_with_the_test_process() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "direct_fixture_cache_ends_with_the_test_process";
    const REPORT: &str = "CARGO_BERTH_DIRECT_CACHE_REPORT";
    if let Some(report) = env::var_os(REPORT) {
        let copy = RepositoryTemplate {
            executable: env!("CARGO_BIN_EXE_cargo-berth"),
            name:       "direct-cache",
            build:      |root| {
                let temporary = env::temp_dir()
                    .canonicalize()
                    .expect("TMPDIR should resolve");
                let template = root
                    .canonicalize()
                    .expect("the template path should resolve");
                assert!(
                    template.starts_with(&temporary),
                    "template outside TMPDIR: {template:?}"
                );
                fs::write(root.join("history"), "first commit").expect("template should write");
            },
        }
        .instantiate();
        let cache = fixture_cache_root();
        assert_eq!(
            fs::read_to_string(copy.path().join("history"))?,
            "first commit"
        );
        assert!(copy.path().starts_with(cache.join("private")));
        assert_eq!(fs::metadata(&cache)?.mode() & 0o777, 0o700);
        let locked = cache.join("read-only");
        fs::create_dir(&locked)?;
        fs::write(locked.join("state"), "active")?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;
        symlink(cache, report)?;
        // The parent closes this pipe for a normal return or kills the group.
        io::stdin().read_to_end(&mut Vec::new())?;
        return Ok(());
    }

    for exit in ["return", "SIGKILL"] {
        let proof = tempfile::tempdir()?;
        let parent = proof.path().canonicalize()?.join("temporary");
        fs::create_dir(&parent)?;
        let report = proof.path().join("cache");
        let process = TestProcessGroup::spawn(
            Command::new(env::current_exe()?)
                .args(["--exact", NAME, "--nocapture"])
                .env_remove(FIXTURE_CACHE_ROOT_ENV)
                .env_remove("CARGO_BERTH_TEST_SCRATCH_ROOT")
                .env("TMPDIR", &parent)
                .env(REPORT, &report)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let cache = reported_cache(&report)?;
        assert_eq!(cache.parent(), Some(parent.as_path()), "{exit}");
        assert!(!cache.starts_with(env!("CARGO_TARGET_TMPDIR")));
        if exit == "return" {
            let output = process.wait_with_output()?;
            assert!(output.status.success(), "{output:?}");
        } else {
            drop(process);
        }
        assert_cache_removed(&parent)?;
    }
    Ok(())
}

#[test]
fn disk_fixture_cache_ends_with_its_shell_owner() -> Result<(), Box<dyn Error>> {
    const SELECT: &str = r#"
        set -eu
        . "$1"
        FIXTURE_OWNER_CHECK_SECONDS=0.01
        CARGO_BERTH_FIXTURE_ROOT=$2/supplied
        fixture_select_storage "$3"
        test "$CARGO_BERTH_FIXTURE_ROOT" = "$2/supplied"
        unset CARGO_BERTH_FIXTURE_ROOT
        fixture_select_storage "$3"
        printf active > "$CARGO_BERTH_FIXTURE_ROOT/state"
        mkdir "$CARGO_BERTH_FIXTURE_ROOT/read-only"
        printf active > "$CARGO_BERTH_FIXTURE_ROOT/read-only/state"
        chmod 0555 "$CARGO_BERTH_FIXTURE_ROOT/read-only"
        ln -s "$CARGO_BERTH_FIXTURE_ROOT" "$2/selected"
    "#;
    const OWNER: &str = r#"
        set -eu
        if [ "$3" = setup ]; then
            bash "$2/select.sh" "$1" "$2" "$3"
            # Give the monitor three checks after the setup script ends.
            sleep 0.03
        else
            . "$2/select.sh"
        fi
        mv "$2/selected" "$2/report"
        read -r continuation
    "#;
    let storage =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/fixtures/fixture-storage.sh");
    for mode in ["setup", "test"] {
        let proof = tempfile::tempdir()?;
        let root = proof.path().canonicalize()?;
        let parent = root.join("temporary");
        fs::create_dir(&parent)?;
        fs::write(root.join("select.sh"), SELECT)?;
        let old = root.join("target/tmp/cargo-berth-templates");
        let supplied = root.join("supplied");
        for directory in [&old, &supplied] {
            fs::create_dir_all(directory)?;
            fs::write(directory.join("state"), "keep")?;
        }
        let process = TestProcessGroup::spawn(
            Command::new("/bin/sh")
                .args(["-c", OWNER, "owner"])
                .arg(&storage)
                .arg(&root)
                .arg(mode)
                .env("TMPDIR", &parent)
                .stdin(Stdio::piped()),
        )?;
        let cache = reported_cache(&root.join("report"))?;
        assert_eq!(cache.parent(), Some(parent.as_path()), "{mode}");
        assert_eq!(fs::metadata(&cache)?.mode() & 0o777, 0o700);
        assert_eq!(fs::read_to_string(cache.join("state"))?, "active");
        drop(process);
        assert_cache_removed(&parent)?;
        for directory in [&old, &supplied] {
            assert_eq!(fs::read_to_string(directory.join("state"))?, "keep");
        }
    }
    Ok(())
}

#[test]
fn repository_builders_leave_no_temporary_directory_after_return_or_panic() {
    if let Ok(exit) = env::var(FIXTURE_EXIT_ENVIRONMENT) {
        assert!(
            matches!(exit.as_str(), "return" | "panic"),
            "unknown fixture exit: {exit}"
        );
        let result = panic::catch_unwind(|| {
            let repository = fixture_tempdir("repository-builder-");
            IntegrationRepository::build_main_template(
                repository.path(),
                env!("CARGO_BIN_EXE_cargo-berth"),
            );
            if exit == "panic" {
                panic::resume_unwind(Box::new(FIXTURE_PANIC));
            }
        });
        if exit == "return" {
            assert!(result.is_ok(), "repository builder must complete");
        } else {
            assert_eq!(
                result
                    .expect_err("fixture must unwind")
                    .downcast_ref::<&str>(),
                Some(&FIXTURE_PANIC),
                "fixture must reach its deliberate panic after building the repository"
            );
        }
        return;
    }

    for exit in ["return", "panic"] {
        let temporary = tempfile::tempdir().expect("private temporary root should exist");
        let output = Command::new(env::current_exe().expect("test binary should resolve"))
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env(FIXTURE_EXIT_ENVIRONMENT, exit)
            .env(FIXTURE_CACHE_ROOT_ENV, fixture_cache_root())
            .env("TMPDIR", temporary.path())
            .env("TMP", temporary.path())
            .env("TEMP", temporary.path())
            .bounded_output()
            .expect("isolated fixture should run");
        assert!(output.status.success(), "{exit}: {output:?}");
        let remaining = fs::read_dir(temporary.path())
            .expect("private temporary root should read")
            .map(|entry| entry.expect("temporary entry should read").file_name())
            .collect::<Vec<_>>();
        assert!(
            remaining.is_empty(),
            "repository builder left temporary storage after {exit}: {remaining:?}"
        );
    }
}

#[test]
fn dropping_a_paused_test_process_ends_its_entire_process_group() {
    let directory = tempfile::tempdir().expect("pause directory should exist");
    let fifo = directory.path().join("continue");
    let ready = directory.path().join("ready");
    let created = Command::new("mkfifo")
        .arg(&fifo)
        .bounded_status()
        .expect("mkfifo should run");
    assert!(created.success());
    let mut process = TestProcessGroup::spawn(
        Command::new("/bin/sh")
            .args([
                "-c",
                r#"
/bin/sh -c 'sleep 600 & printf ready > "$1"; read continuation < "$2"; wait' shim "$1" "$2" &
wait
"#,
                "parent",
            ])
            .arg(&ready)
            .arg(&fifo)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .expect("paused process group should start");
    let group = process.child_mut().id();
    let deadline = Instant::now() + Duration::from_millis(250);
    while !ready.exists() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(ready.exists(), "shim should reach the FIFO pause");
    let members_before = living_process_group_members(group);
    assert!(
        members_before.len() >= 3,
        "parent, shim and descendant should exist: {members_before:?}"
    );
    let (finished, cleanup) = std::sync::mpsc::channel();
    thread::spawn(move || {
        drop(process);
        finished
            .send(())
            .expect("test should still be observing cleanup");
    });
    let cleaned = cleanup.recv_timeout(Duration::from_millis(250));
    // This deadline is independent of the guard: even a broken Drop cannot hang the test.
    if cleaned.is_err() {
        let _ = Command::new("/bin/sh")
            .args([
                "-c",
                "kill -KILL \"$1\"",
                "cleanup-deadline",
                &format!("-{group}"),
            ])
            .bounded_status();
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut remaining = living_process_group_members(group);
    while !remaining.is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        remaining = living_process_group_members(group);
    }
    // A broken guard must fail without leaving the negative-proof fixture running.
    if !remaining.is_empty() {
        let _ = Command::new("/bin/sh")
            .args([
                "-c",
                "kill -KILL \"$1\"",
                "cleanup-failed-test",
                &format!("-{group}"),
            ])
            .bounded_status();
    }
    assert!(
        cleaned.is_ok(),
        "guard cleanup exceeded its deadline: {cleaned:?}"
    );
    assert_eq!(
        remaining,
        Vec::<String>::new(),
        "all group members must end after drop"
    );
}

#[test]
fn living_members_exclude_ended_processes_and_other_groups() {
    let process_table =
        "  101    42 S\n  102    42 R+\n  103    42 Z\n  104    42 Z+\n  105    43 S\n";
    assert_eq!(
        living_members_in(process_table, 42),
        ["  101    42 S", "  102    42 R+"]
    );
}

/// List the processes of `group` that did not end.
fn living_process_group_members(group: u32) -> Vec<String> {
    let output = Command::new("ps")
        .args(["-e", "-o", "pid=,pgid=,stat="])
        .bounded_output()
        .expect("process table should read");
    assert!(output.status.success());
    let process_table = String::from_utf8(output.stdout).expect("process table should be UTF-8");
    living_members_in(&process_table, group)
}

/// Select the living members of `group` from `ps` lines of pid, pgid and stat.
///
/// A process in state `Z` ended, but its parent did not collect it yet. After
/// `TestProcessGroup` ends the group, the parent of a descendant can be the init process,
/// and `TestProcessGroup` cannot control when init collects it. `TestProcessGroup` collects
/// its direct child itself, but it stops the wait at a deadline. This filter removes each
/// process in state `Z`, so it does not show if that child was collected.
fn living_members_in(process_table: &str, group: u32) -> Vec<String> {
    process_table
        .lines()
        .filter(|line| {
            let mut fields = line.split_whitespace().skip(1);
            let line_group = fields.next().and_then(|value| value.parse::<u32>().ok());
            let ended = fields
                .next()
                .is_some_and(|stat| stat.starts_with(ENDED_PROCESS_STATE));
            line_group == Some(group) && !ended
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn copied_git_seeds_keep_staged_changes_and_refs_private() -> Result<(), Box<dyn std::error::Error>>
{
    fn git(root: &Path, arguments: &[&str]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let output = fixture_git_command()
            .args(arguments)
            .current_dir(root)
            .bounded_output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(output.stdout)
    }
    fn build(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        git(root, &["init", "--quiet", "--initial-branch=main"])?;
        git(root, &["config", "user.name", "Seed Test"])?;
        git(root, &["config", "user.email", "seed@example.invalid"])?;
        fs::write(root.join("tracked.txt"), "initial\n")?;
        git(root, &["add", "tracked.txt"])?;
        git(root, &["commit", "--quiet", "-m", "initial"])?;
        Ok(())
    }
    let first = copy_git_repository_seed("private-index-and-refs", build);
    fs::write(first.path().join("tracked.txt"), "changed\n")?;
    git(first.path(), &["add", "tracked.txt"])?;
    git(first.path(), &["branch", "only-first"])?;
    let second = copy_git_repository_seed("private-index-and-refs", build);
    assert_eq!(
        fs::read_to_string(second.path().join("tracked.txt"))?,
        "initial\n"
    );
    assert_eq!(
        git(first.path(), &["diff", "--cached", "--name-only"])?,
        b"tracked.txt\n"
    );
    assert_eq!(
        git(second.path(), &["diff", "--cached", "--name-only"])?,
        [] as [u8; 0]
    );
    assert_eq!(
        git(second.path(), &["branch", "--list", "only-first"])?,
        [] as [u8; 0]
    );
    git(
        second.path(),
        &["commit", "--allow-empty", "--quiet", "-m", "only second"],
    )?;
    assert_ne!(
        git(first.path(), &["rev-parse", "HEAD"])?,
        git(second.path(), &["rev-parse", "HEAD"])?
    );
    Ok(())
}

#[test]
fn collecting_test_process_output_drains_both_pipes_and_ends_descendants() {
    let directory = tempfile::tempdir().expect("output fixture should exist");
    let payload = vec![b'x'; 1024 * 1024];
    let payload_path = directory.path().join("payload");
    fs::write(&payload_path, &payload).expect("pipe payload should write");
    let mut process = TestProcessGroup::spawn(
        Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 600 & cat \"$1\"; cat \"$1\" >&2",
                "output-parent",
            ])
            .arg(&payload_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .expect("output process group should start");
    let group = process.child_mut().id();
    let (finished, output) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = finished.send(process.wait_with_output());
    });
    let collected = output.recv_timeout(Duration::from_millis(500));
    // This deadline also bounds a guard that waits for inherited pipe writers.
    if collected.is_err() {
        let _ = Command::new("/bin/sh")
            .args([
                "-c",
                "kill -KILL \"$1\"",
                "output-deadline",
                &format!("-{group}"),
            ])
            .bounded_status();
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut remaining = living_process_group_members(group);
    while !remaining.is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
        remaining = living_process_group_members(group);
    }
    let captured = collected
        .expect("normal output collection must not wait for a surviving descendant")
        .expect("both output pipes should read");
    assert!(captured.status.success());
    assert_eq!(captured.stdout, payload);
    assert_eq!(captured.stderr, payload);
    assert_eq!(
        remaining,
        Vec::<String>::new(),
        "all output writers must end"
    );
}

mod berth_command {
    use std::error::Error;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use crate::fixtures::berth_command;
    use crate::fixtures::with_spawn_lock;

    #[test]
    fn fixture_commands_cannot_spawn_during_another_commands_pipe_setup()
    -> Result<(), Box<dyn Error>> {
        let (attempted, attempting) = mpsc::channel();
        let (finished, completed) = mpsc::channel();
        let worker = with_spawn_lock(|| {
            let worker = thread::spawn(move || {
                attempted
                    .send(())
                    .expect("spawn attempt should be observed");
                let output = berth_command("/bin/sh")
                    .args(["-c", "printf completed"])
                    .output();
                finished
                    .send(output)
                    .expect("command result should be observed");
            });
            attempting.recv_timeout(Duration::from_millis(250))?;
            // Always release the lock before joining, including on the unfixed path.
            let premature = completed.recv_timeout(Duration::from_millis(100));
            Ok::<_, Box<dyn Error>>((worker, premature))
        })??;
        worker.0.join().map_err(|_| "command worker panicked")?;
        assert!(
            worker.1.is_err(),
            "a fixture child executed while another command's pipe setup held the spawn lock"
        );
        let output = completed.recv_timeout(Duration::from_millis(250))??;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"completed");
        Ok(())
    }
}

mod directory_snapshot {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    use crate::fixtures::CommandDeadlineExt as _;
    use crate::fixtures::DirectorySnapshot;
    use crate::fixtures::FixtureCommand as Command;
    use crate::fixtures::fixture_cache_root;

    #[test]
    fn shared_script_replacement_keeps_its_other_copy_and_mutable_files_private() {
        // The inode assertion requires both installed scripts on the cache filesystem.
        let parent = fixture_cache_root().join("private");
        fs::create_dir_all(&parent).expect("cache fixture parent should exist");
        let root = tempfile::Builder::new()
            .prefix("shared-script-")
            .tempdir_in(parent)
            .expect("script fixture should share the cache filesystem");
        let first = root.path().join("first");
        let second = root.path().join("second");
        let script = "#!/bin/sh\nprintf '%s' original\n";
        DirectorySnapshot::write_shared_shell_script(&first, script);
        DirectorySnapshot::write_shared_shell_script(&second, script);
        assert_eq!(
            fs::metadata(&first).expect("first inode").ino(),
            fs::metadata(&second).expect("second inode").ino()
        );
        DirectorySnapshot::write_shared_shell_script(
            &first,
            "#!/bin/sh\nprintf '%s' replacement\n",
        );
        assert_eq!(
            Command::new(&first)
                .bounded_output()
                .expect("replacement should run")
                .stdout,
            b"replacement"
        );
        assert_eq!(
            Command::new(&second)
                .bounded_output()
                .expect("original should run")
                .stdout,
            b"original"
        );
        let source = tempfile::tempdir().expect("snapshot source should exist");
        fs::write(source.path().join("mutable"), "before").expect("mutable should write");
        let snapshot = DirectorySnapshot::capture(source.path());
        let copy = tempfile::tempdir().expect("snapshot copy should exist");
        snapshot.restore(copy.path());
        fs::write(copy.path().join("mutable"), "after").expect("copy should change");
        assert_eq!(
            fs::read_to_string(source.path().join("mutable")).expect("source should read"),
            "before"
        );
    }
}

mod git_driver {
    use std::fs;

    use tempfile::tempdir;

    use crate::fixtures::CommandDeadlineExt as _;
    use crate::fixtures::FixtureCommand as Command;
    use crate::fixtures::GitDriver;
    use crate::fixtures::OptionalLocks;
    use crate::fixtures::fixture_git_command;

    #[test]
    fn fixture_reference_reads_need_no_git_for_loose_packed_and_linked_heads() {
        const PROBE: &str = "CARGO_BERTH_FIXTURE_REF_PROBE";
        if let Some(root) = std::env::var_os(PROBE) {
            let driver = GitDriver {
                executable:          "unused-berth",
                optional_locks:      OptionalLocks::Taken,
                cleared_environment: &[],
            };
            let root = std::path::Path::new(&root);
            let main = std::env::var("CARGO_BERTH_FIXTURE_MAIN").expect("expected main");
            let integration =
                std::env::var("CARGO_BERTH_FIXTURE_INTEGRATION").expect("expected integration");
            assert_eq!(driver.stdout(root, ["rev-parse", "HEAD"]), main);
            assert_eq!(driver.stdout(root, ["rev-parse", "main"]), main);
            assert_eq!(
                driver.stdout(root, ["rev-parse", "integration"]),
                integration
            );
            assert_eq!(
                driver.stdout(&root.join("linked"), ["rev-parse", "HEAD"]),
                integration
            );
            assert_eq!(
                driver.stdout(&root.join("linked"), ["rev-parse", "main"]),
                main
            );
            return;
        }
        let repository = tempdir().expect("fixture should exist");
        let root = repository.path();
        let run = |arguments: &[&str]| {
            let output = fixture_git_command()
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(arguments)
                .current_dir(root)
                .bounded_output()
                .expect("fixture Git should run");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .expect("Git output should be UTF-8")
                .trim()
                .to_owned()
        };
        run(&["init", "--quiet", "--initial-branch=main"]);
        run(&["commit", "--quiet", "--allow-empty", "-m", "base"]);
        let integration = run(&["rev-parse", "HEAD"]);
        run(&["branch", "integration"]);
        run(&["commit", "--quiet", "--allow-empty", "-m", "main"]);
        let main = run(&["rev-parse", "HEAD"]);
        run(&[
            "worktree",
            "add",
            "--quiet",
            "--detach",
            "linked",
            "integration",
        ]);
        let empty_path = tempdir().expect("empty PATH should exist");
        let probe = || {
            let output = Command::new(std::env::current_exe().expect("test binary should resolve"))
                .args(["--exact", "git_driver::fixture_reference_reads_need_no_git_for_loose_packed_and_linked_heads", "--nocapture"])
                .env(PROBE, root)
                .env("CARGO_BERTH_FIXTURE_MAIN", &main)
                .env("CARGO_BERTH_FIXTURE_INTEGRATION", &integration)
                .env("PATH", empty_path.path())
                .bounded_output()
                .expect("reference probe should run");
            assert!(
                super::one_test_passed(&output),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        probe();
        run(&["pack-refs", "--all", "--prune"]);
        probe();
        let driver = GitDriver {
            executable:          "unused-berth",
            optional_locks:      OptionalLocks::Refused,
            cleared_environment: &[],
        };
        assert_eq!(driver.stdout(root, ["rev-parse", "HEAD^{commit}"]), main);
    }

    #[test]
    fn commit_starts_no_background_maintenance() {
        let repository = tempdir().expect("temporary repository should exist");
        let trace = repository.path().join("git-trace2.log");

        let initialized = fixture_git_command()
            .args(["init", "--quiet"])
            .current_dir(repository.path())
            .bounded_status()
            .expect("git init should run");
        assert!(initialized.success(), "git init should succeed");

        let committed = fixture_git_command()
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "test commit",
            ])
            .env("GIT_TRACE2", &trace)
            .current_dir(repository.path())
            .bounded_status()
            .expect("git commit should run");
        assert!(committed.success(), "git commit should succeed");

        let trace = fs::read_to_string(trace).expect("git trace should read");
        assert!(
            !trace
                .lines()
                .any(|line| line.contains("child_start") && line.contains("maintenance")),
            "git commit started background maintenance:\n{trace}"
        );
    }
}

mod repository_template {
    use std::env;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use tempfile::tempdir;

    use crate::fixtures::CommandDeadlineExt as _;
    use crate::fixtures::FIXTURE_CACHE_ROOT_ENV;
    use crate::fixtures::FixtureCommand as Command;
    use crate::fixtures::LedgerFixture;
    use crate::fixtures::LedgerTemplate;
    use crate::fixtures::RepositoryTemplate;
    use crate::fixtures::TemplateBuildTiming;
    use crate::fixtures::fixture_cache_root;
    use crate::fixtures::fixture_git_command;
    use crate::fixtures::fixture_git_command_with_program;
    use crate::fixtures::fixture_tempdir;

    const RESTORE_PROBE_GIT: &str = "CARGO_BERTH_RESTORE_PROBE_GIT";
    const UNCHANGED_TEMPLATE_FILES: [(&str, &str); 2] = [
        ("formatted.json", "{\n  \"unchanged\": true\n}\n"),
        ("malformed.json", "{ malformed fixture JSON\n"),
    ];

    #[test]
    fn template_restore_needs_no_git_and_preserves_clean_and_dirty_indexes() {
        let templates = [
            index_template("clean-index", build_clean_index),
            index_template("dirty-index", build_dirty_index),
        ];
        if let Some(git) = env::var_os(RESTORE_PROBE_GIT) {
            for (template, expected) in templates
                .into_iter()
                .zip(["", "M  staged.txt\n M working.txt\n"])
            {
                let repository = fixture_tempdir("restore-");
                template.repository.restore_into(repository.path());
                let output = fixture_git_command_with_program(&git)
                    .current_dir(repository.path())
                    .args(["status", "--porcelain", "--untracked-files=all"])
                    .bounded_output()
                    .expect("Git should inspect the restored index");
                assert!(output.status.success(), "{output:?}");
                assert_eq!(
                    String::from_utf8(output.stdout).expect("status should be UTF-8"),
                    expected
                );
            }
            return;
        }
        for template in templates {
            template.built_root();
        }
        let git = env::split_paths(&env::var_os("PATH").expect("PATH should exist"))
            .map(|directory| directory.join("git"))
            .find(|path| path.is_file())
            .expect("Git should be on PATH")
            .canonicalize()
            .expect("Git should canonicalize");
        let empty_path = tempdir().expect("empty PATH directory should exist");
        let output = Command::new(env::current_exe().expect("test binary should resolve"))
            .args(["--exact", "repository_template::template_restore_needs_no_git_and_preserves_clean_and_dirty_indexes", "--nocapture"])
            .env(FIXTURE_CACHE_ROOT_ENV, fixture_cache_root())
            .env("PATH", empty_path.path())
            .env(RESTORE_PROBE_GIT, git)
            .bounded_output()
            .expect("restore probe should start");
        assert!(super::one_test_passed(&output), "{output:?}");
    }

    fn index_template(name: &'static str, build: fn(&Path)) -> LedgerTemplate {
        LedgerTemplate {
            repository:   RepositoryTemplate {
                executable: "/bin/sh",
                name,
                build,
            },
            ledger:       LedgerFixture::Empty,
            build_timing: TemplateBuildTiming::InTest,
        }
    }

    fn build_clean_index(root: &Path) {
        run_index_git(root, &["init", "--initial-branch=main"]);
        for name in ["staged.txt", "working.txt", "unchanged.txt"] {
            fs::write(root.join(name), "original\n").expect("tracked file should write");
        }
        run_index_git(root, &["add", "."]);
        run_index_git(
            root,
            &[
                "-c",
                "user.name=Template Test",
                "-c",
                "user.email=template@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-m",
                "initial",
            ],
        );
    }

    fn build_dirty_index(root: &Path) {
        build_clean_index(root);
        fs::write(root.join("staged.txt"), "staged change\n").expect("staged file should write");
        run_index_git(root, &["add", "staged.txt"]);
        fs::write(root.join("working.txt"), "working change\n").expect("working file should write");
    }

    fn run_index_git(root: &Path, arguments: &[&str]) {
        let output = fixture_git_command()
            .current_dir(root)
            .args(arguments)
            .bounded_output()
            .expect("fixture Git should start");
        assert!(output.status.success(), "{arguments:?}: {output:?}");
    }

    #[test]
    fn before_run_template_restores_its_linked_worktree_through_a_linked_directory() {
        let template = index_template("linked-worktree", |root| {
            build_clean_index(root);
            run_index_git(root, &["worktree", "add", "--quiet", "linked"]);
        });
        let template = LedgerTemplate {
            build_timing: TemplateBuildTiming::BeforeRun,
            ..template
        };
        let real = fixture_tempdir("before-run-real-");
        let links = tempdir().expect("link parent should exist");
        let linked = links.path().join("before-run");
        symlink(real.path(), &linked).expect("directory link should write");
        template.prepare_before_run(&linked);
        let repository = fixture_tempdir("restore-");
        template.restore_prebuilt_into(&linked, repository.path());
        let output = fixture_git_command()
            .current_dir(repository.path())
            .args(["worktree", "list", "--porcelain"])
            .bounded_output()
            .expect("Git should list the restored worktrees");
        assert!(output.status.success(), "{output:?}");
        let listed = String::from_utf8(output.stdout).expect("worktree list should be UTF-8");
        let copy = fs::canonicalize(repository.path()).expect("copy should canonicalize");
        assert!(
            listed.contains(&format!("worktree {}\n", copy.join("linked").display())),
            "the copy's linked worktree must name the copy: {listed}"
        );
    }

    #[test]
    fn before_run_template_builds_itself_when_setup_did_not_supply_it() {
        let template = LedgerTemplate {
            repository:   RepositoryTemplate {
                executable: "/bin/sh",
                name:       "missing-before-run-build",
                build:      |root| {
                    fs::write(root.join("history"), "the required setup")
                        .expect("setup should write");
                    fs::create_dir_all(root.join(".git/fixture-worktrees"))
                        .expect("embedded worktree parent should exist");
                    for (name, content) in UNCHANGED_TEMPLATE_FILES {
                        fs::write(root.join(name), content).expect("template file should write");
                    }
                },
            },
            ledger:       LedgerFixture::Empty,
            build_timing: TemplateBuildTiming::BeforeRun,
        };
        let test_binary =
            fs::canonicalize(env::current_exe().expect("test binary path should resolve"))
                .expect("test binary should canonicalize");
        let builds = fixture_cache_root()
            .join(
                test_binary
                    .file_name()
                    .expect("test binary should have a name"),
            )
            .join(template.repository.name);
        if builds.exists() {
            fs::remove_dir_all(&builds).expect("previous fallback build should remove");
        }
        let root = template.built_root();
        assert!(
            root.starts_with(fs::canonicalize(builds).expect("fallback directory should exist"))
        );
        assert_eq!(
            fs::read_to_string(root.join("history")).expect("setup should exist"),
            "the required setup"
        );
        let worktrees = tempdir().expect("external worktree parent should exist");
        let repository = template.instantiate_with_external_worktrees(worktrees.path());
        for (name, content) in UNCHANGED_TEMPLATE_FILES {
            assert_eq!(
                fs::read(repository.path().join(name)).expect("template file should read"),
                content.as_bytes(),
                "relocation must preserve the exact bytes of {name}"
            );
        }
    }
}

// An exact filter that matches no test also returns success.
fn one_test_passed(output: &std::process::Output) -> bool {
    output.status.success()
        && String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.starts_with("test result: ok. 1 passed;"))
}
