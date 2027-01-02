//! Reader scenarios that run the built binary in a PTY against actual shim publications.

#![allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]

use std::fs::File;
use std::io::Read;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::rc::Rc;
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Position;
use sysinfo::Pid;
use tui_pane::GlobalAction;
use tui_pane::NavAction;
use tui_pane::Navigation;
use tui_pane::SettingsLineTarget;
use tui_pane::SettingsNavigation;
use tui_pane::SettingsRowIdentity;
use tui_pane::SettingsRowPayload;
use tui_pane::TerminalApp;

use super::native_fixture;
use super::python_cache;
use crate::app::App;
use crate::census::CensusCadence;
use crate::census::CensusScope;
use crate::census::cpu_observation;
use crate::constants::POPUP_CHROME_HEIGHT;
use crate::constants::READER_TIMESTAMPS_ENV;
use crate::hook;
use crate::render;
use crate::settings;
use crate::terminal::GridMotion;

#[cfg(target_os = "macos")]
#[path = "reader_executable.rs"]
mod reader_executable;

/// Exercise the built binary using actual shim publications and a reconstructed PTY screen.
///
/// Run from its path rather than through `python3 -c`: the script is the
/// parent of every writer the reader draws, so its command line is a step
/// in each cell's chain, and a long tree would put the script's own
/// source -- every string its screen predicates look for included -- on
/// the screen under test.
const READER_SCENARIO_SCRIPT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/shim_registration/reader_scenario.py"
);

/// The child receives a parent path through this constructor, never application configuration.
#[test]
fn reader_child() -> std::io::Result<()> {
    if let Some(publication) = std::env::var_os("CARGO_TILE_TEST_NATIVE_FIXTURE_SETUP") {
        // `setup_reader.py` loads the product fixture that `native_fixture::executable` publishes.
        let prepared = native_fixture::executable()?;
        let publication = Path::new(&publication);
        let directory = publication.parent().ok_or_else(|| {
            std::io::Error::other("the fixture publication needs a parent directory")
        })?;
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        staged.write_all(env!("CARGO_BIN_EXE_cargo-tile").as_bytes())?;
        staged.write_all(b"\0")?;
        staged.write_all(prepared.as_os_str().as_bytes())?;
        staged.persist(publication)?;
        return Ok(());
    }
    if let Some(scenario) = std::env::var_os("CARGO_TILE_TEST_READER") {
        let root = std::env::current_dir()?;
        if scenario == "cpu-cache-server" {
            cpu_observation::start()?;
        }
        let parent = root.join("capture");
        let grid_motion = GridMotion::Immediate;
        assert_eq!(
            crate::terminal::run_with_capture_parent(
                parent,
                CensusCadence::for_test(),
                scenario_scope(),
                grid_motion,
                || {
                    let mut ready = [0];
                    File::open(root.join("reader-start"))
                        .and_then(|mut barrier| barrier.read_exact(&mut ready))
                        .expect("release the reader after fixture setup");
                    assert_eq!(ready, [b'R']);
                },
            ),
            std::process::ExitCode::SUCCESS
        );
    }
    Ok(())
}

/// The scenario script starts the reader and every writer it watches, so
/// the census counts only cargo processes running under that script.
fn scenario_scope() -> CensusScope {
    CensusScope::descendants_of(Pid::from_u32(std::os::unix::process::parent_id()))
}

/// How long the CPU scenario reads the table: readings climb for one
/// smoothing window, then the sustained set spans three report windows.
fn cpu_observation_window(cadence: CensusCadence) -> Duration {
    cadence.smoothing + cadence.report * 3
}

/// PTY read boundaries cannot expose a partly redrawn invocation twice.
#[test]
fn reader_snapshots_publish_only_completed_terminal_frames() {
    run_reader_script("--terminal-frame-self-check");
}

/// A compiler outside cargo's ancestry charges only its requesting target directory.
#[test]
fn reader_attributes_compiler_cache_server_cpu_to_the_requesting_invocation() {
    reader_regression("cpu-cache-server");
}

/// The reader needs a live registration even when the caller occupies the mirror descriptors.
#[test]
fn reader_writer_publishes_with_inherited_descriptors() {
    run_reader_script("--writer-descriptors-self-check");
}

/// Native changes inside a smoothing window use the held table reading.
#[test]
fn reader_cpu_oracle_applies_smoothing_and_publication_to_changing_load() {
    run_reader_script("--cpu-changing-load-self-check");
}

/// Buffered terminal reads preserve the scan and time of each published frame.
#[test]
fn reader_cpu_oracle_keeps_publication_times_when_frames_are_drained_late() {
    run_reader_script("--cpu-delayed-drain-self-check");
}

/// One compiler lifetime contributes once across all accounting groups.
#[test]
fn reader_cpu_oracle_rejects_a_compiler_counter_charged_twice() {
    run_reader_script("--cpu-duplicate-self-check");
}

/// An independent kernel counter rejects different units and another process.
#[test]
fn reader_cpu_oracle_checks_the_compiler_counter_against_the_kernel() {
    run_reader_script("--cpu-kernel-self-check");
}

/// Exact report deadlines remain exact at 0, 50, 100, and 150 milliseconds.
#[test]
fn reader_cpu_oracle_publishes_at_each_exact_report_deadline() {
    run_reader_script("--cpu-boundary-self-check");
}

/// Departures retain work without delaying later process contributions.
#[test]
fn reader_cpu_oracle_follows_an_orphan_departure_and_a_reaped_child() {
    run_reader_script("--cpu-retention-self-check");
}

/// Samples drawn close together cannot end CPU observation before its report windows pass.
#[test]
fn reader_cpu_observation_waits_for_samples_to_span_reporting_windows() {
    run_reader_script("--cpu-observation-self-check");
}

/// A discovered invocation cannot borrow blocked state from another row or an earlier frame.
#[test]
fn reader_waits_for_blocked_state_on_the_matching_invocation_row() {
    run_reader_script("--blocked-invocation-self-check");
}

/// Drive the production terminal loop through a PTY; Python owns every child and terminal fd.
/// The reader receives the shim's actual records, with no copied Rust implementation.
fn reader_regression(scenario: &str) { run_reader_script(scenario); }

#[derive(Clone, Copy)]
enum ScenarioDeadline {
    Default,
    After(Duration),
}

struct ReaderScenarioResult {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// The parser self-check uses the same script without starting a reader.
fn run_reader_script(scenario: &str) {
    let output = reader_script_result(scenario, ScenarioDeadline::Default);
    assert!(
        output.status.success(),
        "{scenario}: {}\n{}",
        reader_diagnostics(&output.stderr),
        reader_diagnostics(&output.stdout)
    );
}

fn reader_script_result(scenario: &str, deadline: ScenarioDeadline) -> ReaderScenarioResult {
    let executable = std::env::current_exe().expect("integration reader executable");
    // Only a reader starts Foundation. Parser checks use the original executable path.
    #[cfg(target_os = "macos")]
    let executable = if scenario.starts_with("--") {
        executable
    } else {
        reader_executable::stage(&executable).expect("stage the reader in the test cache")
    };
    // The script times its CPU observation against the reader's own windows.
    let cadence = CensusCadence::for_test();
    let mut command = Command::new("python3");
    python_cache::cache_python_modules(&mut command)
        .expect("select the Python cache in the build folder");
    // Ownership scenarios pass the shim file to the victim but never execute the shim.
    let shim = if scenario.starts_with("--ownership-") {
        String::new()
    } else {
        hook::shim_source_for(&hook::fixture_runner())
    };
    command
        .arg("-S")
        .arg(READER_SCENARIO_SCRIPT)
        .arg("--scenario-owner")
        .arg(executable)
        .arg(scenario)
        .arg(cpu_observation_window(cadence).as_secs_f64().to_string())
        .arg(cadence.smoothing.as_secs_f64().to_string())
        .env("CARGO_TILE_SCENARIO_SHIM", shim)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let ScenarioDeadline::After(duration) = deadline {
        command.arg(duration.as_secs_f64().to_string());
    }
    let mut child = command
        .spawn()
        .expect("run isolated production reader regression");
    // Keep the lifetime pipe open until the owner completes its cleanup.
    let lifetime = child
        .stdin
        .take()
        .expect("keep the scenario owner lifetime pipe");
    let output = child
        .wait_with_output()
        .expect("collect the reader scenario result");
    drop(lifetime);
    if std::env::var_os(READER_TIMESTAMPS_ENV).is_some() {
        print!("{}", String::from_utf8_lossy(&output.stderr));
    }
    ReaderScenarioResult {
        status: output.status,
        stdout: output.stdout,
        stderr: output.stderr,
    }
}

/// Keep failed assertions readable without hundreds of empty terminal cells.
fn reader_diagnostics(output: &[u8]) -> String {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| {
            !line
                .chars()
                .all(|character| character.is_whitespace() || "│┌┐└┘├┤─".contains(character))
        })
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// One key queued beside a resize must open settings after the reader resumes.
#[test]
fn reader_opens_settings_when_resize_and_key_are_pending_together() {
    reader_regression("settings-scroll-burst");
}

/// A reader that ignores its end request cannot keep the script alive by filling its terminal.
#[test]
fn reader_end_deadline_kills_a_reader_that_ignores_end_and_keeps_writing() {
    run_reader_script("--reader-end-self-check");
}

/// SIGKILL cannot leave a scenario's waiting writer or its children alive.
#[test]
fn reader_scenario_sigkill_ends_its_waiting_writer_group() {
    run_reader_script("--writer-kill-self-check");
}

/// A successful scenario leaves no process or temporary folder.
#[test]
fn reader_scenario_pass_removes_its_processes_and_folder() {
    run_reader_script("--ownership-pass-self-check");
}

/// A failed assertion leaves no process or temporary folder.
#[test]
fn reader_scenario_assertion_removes_its_processes_and_folder() {
    run_reader_script("--ownership-failure-self-check");
}

/// A deadline timeout leaves no process or temporary folder.
#[test]
fn reader_scenario_timeout_removes_its_processes_and_folder() {
    run_reader_script("--ownership-timeout-self-check");
}

/// A killed scenario leaves no process or temporary folder.
#[test]
fn reader_scenario_sigkill_removes_its_processes_and_folder() {
    run_reader_script("--ownership-sigkill-self-check");
}

/// The process-wide deadline identifies the scenario and pending predicate.
#[test]
fn reader_scenario_deadline_names_scenario_and_pending_wait() {
    let scenario = "--scenario-deadline-self-check";
    let output = reader_script_result(scenario, ScenarioDeadline::After(Duration::from_millis(50)));
    let stderr = reader_diagnostics(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "--scenario-deadline-self-check exceeded 0.05 seconds while waiting for deadline self-check predicate"
        ),
        "{stderr}"
    );
}

/// Concurrent waits cannot restore the name of a wait that has already finished.
#[test]
fn reader_scenario_deadline_names_a_wait_still_pending_in_another_thread() {
    let scenario = "--concurrent-deadline-self-check";
    let output = reader_script_result(scenario, ScenarioDeadline::After(Duration::from_millis(50)));
    let stderr = reader_diagnostics(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "--concurrent-deadline-self-check exceeded 0.05 seconds while waiting for concurrent pending predicate"
        ),
        "{stderr}"
    );
}

#[test]
fn settings_click_after_navigation_selects_the_row_still_drawn() {
    let mut app = App::new_for_test().expect("build isolated settings app");
    app.loaded_config.config.commands.excluded = vec!["wrapped-command ".repeat(24)];
    app.loaded_config.config.commands.hidden = vec!["port".to_owned()];
    let rows = settings::rows(&app).rows().to_vec();
    let selection = |label| {
        rows.iter()
            .find_map(|row| match row.identity {
                SettingsRowIdentity::Selectable(payload) if row.label == label => {
                    Some(payload.get())
                },
                _ => None,
            })
            .expect("find selectable settings row")
    };
    let excluded = selection("excluded");
    let hidden_commands = selection("hidden cargo commands");
    let keymap = Rc::clone(&app.keymap);
    keymap.dispatch_framework_global(GlobalAction::OpenSettings, &mut app);
    let mut terminal = Terminal::new(TestBackend::new(80, POPUP_CHROME_HEIGHT + 3))
        .expect("create settings terminal");
    terminal
        .draw(|frame| render::draw(frame, &mut app, &keymap))
        .expect("draw settings layout");
    app.framework.settings_pane.select_row(hidden_commands);
    terminal
        .draw(|frame| render::draw(frame, &mut app, &keymap))
        .expect("draw hidden commands selection");
    let pane = &app.framework.settings_pane;
    let area = pane.viewport().content_area();
    let offset = pane.viewport().scroll_offset();
    assert_eq!(area.height, 3);
    assert_eq!(pane.viewport().pos(), hidden_commands);
    assert_eq!(
        pane.line_target(offset + 1),
        SettingsLineTarget::Row(SettingsRowPayload::new(excluded))
    );
    let click = Position::new(area.x + 1, area.y + 1);
    let painted = terminal.backend().buffer().clone();
    let clicked_line = (area.x..area.right())
        .map(|x| painted[(x, click.y)].symbol())
        .collect::<String>();
    assert!(clicked_line.contains("wrapped-command"), "{clicked_line}");
    let focused = *app.framework.focused();

    // The terminal drains navigation and mouse input before repainting.
    SettingsNavigation::<App>::dispatcher()(NavAction::Down, focused, &mut app);
    assert!(app.framework.settings_pane.viewport().scroll_offset() > offset);
    assert_eq!(
        app.framework.settings_pane.viewport().pos(),
        hidden_commands + 1
    );
    app.click(click);

    assert_eq!(terminal.backend().buffer(), &painted);
    assert_eq!(app.framework.settings_pane.viewport().pos(), excluded);
}

/// The shim's quiet rewrite still produces one directly registered JSON invocation.
#[test]
fn reader_keeps_one_direct_row_for_quiet_json() { reader_regression("quiet-json-long"); }

/// A readable parent retains its family when its only child changes row source.
#[test]
fn reader_keeps_parent_family_across_its_only_childs_source_switch() {
    reader_regression("child-source-switch");
}

/// A foreign-owned uid directory cannot relabel a live cargo process and is explained in
/// settings.
#[test]
fn reader_ignores_foreign_owned_account_and_reports_its_owner_in_settings() {
    reader_regression("root-headings");
}

/// Excluded writers remain live for cleanup and nested capture membership.
#[test]
fn reader_excludes_a_live_command_without_sweeping_its_capture() { reader_regression("excluded"); }

/// Production parsing and kernel verification accept the actual writer's bytes.
#[test]
fn reader_accepts_live_writer_under_different_locale_and_timezone() { reader_regression("locale"); }
