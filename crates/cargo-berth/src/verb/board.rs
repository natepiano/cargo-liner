//! Board command over one reconciled locked replay shared by both renderers.

use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;

use crate::board;
use crate::board::BoardError;
use crate::board::BoardModel;
use crate::board::BoardReportRendering;
use crate::board::tui;
use crate::board::tui::BoardModelSource;
use crate::board::tui::BoardRefreshFailure;
use crate::board::tui::BoardTerminalViewRunFailure;
use crate::board::tui::TerminalAttachment;
use crate::cli::CliOutputFormat;
use crate::config::Enrollment;
use crate::gate_timing::GateStep;
use crate::git::RetentionMaintenance;
use crate::ids::ReservationId;
use crate::kept_work;
use crate::ledger::JournalPosition;
use crate::ledger::Ledger;
use crate::output;
use crate::output::CommandVerb;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::output::ReservationLifecycleQueryRejection;
use crate::reconcile;
use crate::reconcile::ReconciledSettlement;
use crate::reconcile::ReconciliationReport;
use crate::reconcile::RecoveredBypassReporting;
use crate::reconcile::StaleUnlandedReservation;
use crate::reservation::ReservationReplayError;
use crate::session;

/// Repository invocation retained for live terminal-board refreshes.
struct ReconciledBoardSource {
    invocation_directory: PathBuf,
    ledger:               Ledger,
    maintenance:          TerminalMaintenance,
    automatic_releases:   Vec<ReconciledSettlement>,
    /// The reservations that the last pass kept.
    stale_unlanded:       Vec<StaleUnlandedReservation>,
}

/// Refreshes remember a deferral silently; restoration consumes its single notice.
struct TerminalMaintenance {
    pending: RetentionMaintenance,
}

impl TerminalMaintenance {
    fn remember(&mut self, maintenance: &RetentionMaintenance) {
        if let RetentionMaintenance::Deferred(_) = maintenance {
            self.pending = maintenance.clone();
        }
    }

    fn report_after_restore(&mut self) {
        std::mem::replace(&mut self.pending, RetentionMaintenance::Completed).report();
    }
}

impl BoardModelSource for ReconciledBoardSource {
    fn current_position(&mut self) -> Result<JournalPosition, BoardRefreshFailure> {
        self.ledger
            .current_journal_position()
            .map_err(BoardRefreshFailure::LedgerRead)
    }

    fn rebuild(&mut self) -> Result<BoardModel, BoardRefreshFailure> {
        let report = match reconcile::reconcile_for_board_refresh(&self.invocation_directory)
            .map_err(|error| BoardRefreshFailure::Reconcile(Box::new(error)))?
        {
            Enrollment::Enrolled(report) => report,
            Enrollment::Unconfigured {
                expected_configuration_path,
            } => {
                return Err(BoardRefreshFailure::RepositoryNotConfigured(
                    expected_configuration_path,
                ));
            },
        };
        self.maintenance.remember(&report.retention_maintenance);
        self.automatic_releases
            .extend(report.settlements.iter().cloned());
        self.stale_unlanded.clone_from(&report.stale_unlanded);
        let _step = GateStep::Decision.enter();
        BoardModel::build(&self.invocation_directory, &report).map_err(BoardRefreshFailure::Model)
    }
}

/// Which read-only board result the caller selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BoardOutputSelection {
    /// Assemble the complete board and use its selected renderer.
    CompleteBoard,
    /// Read one reservation's lifecycle and extents independently of board placement.
    ReservationLifecycleFor(ReservationId),
}

/// How the resolved board output mode completed.
pub(crate) enum BoardDisplayOutcome {
    /// The headless JSON response is ready for the ordinary emitter.
    HeadlessResponse(OutputEnvelope),
    /// The terminal view did not open, so the headless board response is ready.
    TerminalDidNotOpen(OutputEnvelope),
    /// The terminal view exited and restored the caller's terminal.
    TerminalRestored,
    /// The terminal view failed after it opened and displayed the board.
    TerminalFailedAfterOpening(OutputEnvelope),
    /// Repository or ledger facts could not be read.
    FactsUnavailable(OutputEnvelope),
}

/// Reconcile current repository facts and dispatch the resolved output mode.
pub(crate) fn execute(
    output_selection: BoardOutputSelection,
    output_format: CliOutputFormat,
) -> BoardDisplayOutcome {
    let invocation_directory = match session::command_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return BoardDisplayOutcome::FactsUnavailable(OutputEnvelope::ledger_unreadable(
                CommandVerb::Board,
                &error,
            ));
        },
    };
    let report = match reconcile::reconcile_for_board(
        &invocation_directory,
        RecoveredBypassReporting::Report,
    ) {
        Ok(Enrollment::Enrolled(report)) => report,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return BoardDisplayOutcome::FactsUnavailable(OutputEnvelope::unconfigured(
                CommandVerb::Board,
                &expected_configuration_path,
            ));
        },
        Err(error) => {
            return BoardDisplayOutcome::FactsUnavailable(error.into_output(CommandVerb::Board));
        },
    };
    let ended = report.ended().collect::<Vec<_>>();
    let kept_work = kept_work::review(
        &invocation_directory,
        &ended,
        report.journal_snapshot.reservations(),
    );
    let outcome = match output_selection {
        BoardOutputSelection::CompleteBoard => {
            execute_complete_board(&invocation_directory, &report, output_format)
        },
        BoardOutputSelection::ReservationLifecycleFor(reservation_id) => {
            execute_reservation_lifecycle(&invocation_directory, &report, reservation_id)
        },
    };
    let with_report = |output: OutputEnvelope| {
        let output = output
            .with_retention_maintenance(&report.retention_maintenance)
            .with_automatic_releases(&report.settlements)
            .with_kept_work(kept_work.clone());
        // A hook reads no remote and asks for no action, so it does not name the branches.
        match EngineAnswerOccasion::current() {
            EngineAnswerOccasion::DirectInvocation => {
                output.with_target_upstreams(&report.target_upstreams)
            },
            EngineAnswerOccasion::CompletedBashCall | EngineAnswerOccasion::OpeningSession => {
                output
            },
        }
    };
    let with_complete_report = |output: OutputEnvelope| {
        with_report(output).with_stale_unlanded_work(&report.stale_unlanded)
    };
    match outcome {
        BoardDisplayOutcome::HeadlessResponse(output) => {
            BoardDisplayOutcome::HeadlessResponse(with_complete_report(output))
        },
        BoardDisplayOutcome::TerminalDidNotOpen(output) => {
            BoardDisplayOutcome::TerminalDidNotOpen(with_complete_report(output))
        },
        // The terminal view already added the reservations of its last refresh.
        BoardDisplayOutcome::TerminalFailedAfterOpening(output) => {
            BoardDisplayOutcome::TerminalFailedAfterOpening(with_report(output))
        },
        BoardDisplayOutcome::TerminalRestored => {
            for message in &kept_work {
                let _ = writeln!(std::io::stderr().lock(), "{message}");
            }
            BoardDisplayOutcome::TerminalRestored
        },
        BoardDisplayOutcome::FactsUnavailable(output) => {
            BoardDisplayOutcome::FactsUnavailable(with_complete_report(output))
        },
    }
}

fn execute_complete_board(
    invocation_directory: &Path,
    report: &ReconciliationReport,
    output_format: CliOutputFormat,
) -> BoardDisplayOutcome {
    let decision = GateStep::Decision.enter();
    let board = match BoardModel::build(invocation_directory, report) {
        Ok(board) => board,
        Err(error) => {
            return BoardDisplayOutcome::FactsUnavailable(OutputEnvelope::ledger_unreadable(
                CommandVerb::Board,
                &error,
            ));
        },
    };
    drop(decision);
    let occasion = EngineAnswerOccasion::current();
    let alert_routing = report.alert_routing(occasion);
    let rendering = BoardReportRendering::for_occasion(occasion);

    match output_format {
        CliOutputFormat::Json => BoardDisplayOutcome::HeadlessResponse(OutputEnvelope::board(
            board,
            &alert_routing,
            rendering,
        )),
        CliOutputFormat::Text => match tui::terminal_attachment() {
            TerminalAttachment::Detached => BoardDisplayOutcome::TerminalDidNotOpen(
                OutputEnvelope::board(board, &alert_routing, rendering),
            ),
            TerminalAttachment::Attached => {
                let ledger = match Ledger::open(invocation_directory) {
                    Ok(ledger) => ledger,
                    Err(error) => {
                        return BoardDisplayOutcome::FactsUnavailable(
                            OutputEnvelope::ledger_error(CommandVerb::Board, &error),
                        );
                    },
                };
                let mut source = ReconciledBoardSource {
                    invocation_directory: invocation_directory.to_path_buf(),
                    ledger,
                    automatic_releases: Vec::new(),
                    stale_unlanded: report.stale_unlanded.clone(),
                    maintenance: TerminalMaintenance {
                        pending: report.retention_maintenance.clone(),
                    },
                };
                match tui::run(&mut source, &board) {
                    Ok(()) => {
                        source.maintenance.report_after_restore();
                        for notice in output::automatic_release_notices(&report.settlements)
                            .into_iter()
                            .chain(output::automatic_release_notices(
                                &source.automatic_releases,
                            ))
                            .chain(output::stale_unlanded_notices(&source.stale_unlanded))
                            .chain(report.target_upstreams.notices())
                        {
                            eprintln!("{notice}");
                        }
                        BoardDisplayOutcome::TerminalRestored
                    },
                    Err(BoardTerminalViewRunFailure::BeforeOpening(failure)) => {
                        BoardDisplayOutcome::TerminalDidNotOpen(
                            OutputEnvelope::board_with_terminal_view_opening_failure(
                                board,
                                &alert_routing,
                                rendering,
                                invocation_directory,
                                &failure.to_string(),
                            ),
                        )
                    },
                    Err(BoardTerminalViewRunFailure::AfterOpening(failure)) => {
                        BoardDisplayOutcome::TerminalFailedAfterOpening(
                            OutputEnvelope::terminal_view_failed_after_board_opened(
                                invocation_directory,
                                &failure.to_string(),
                            )
                            .with_retention_maintenance(&source.maintenance.pending)
                            .with_automatic_releases(&source.automatic_releases)
                            .with_stale_unlanded_work(&source.stale_unlanded),
                        )
                    },
                }
            },
        },
    }
}

fn execute_reservation_lifecycle(
    invocation_directory: &Path,
    report: &ReconciliationReport,
    reservation_id: ReservationId,
) -> BoardDisplayOutcome {
    match board::reservation_lifecycle_snapshot(report, reservation_id) {
        Ok(reservation_report) => BoardDisplayOutcome::HeadlessResponse(
            OutputEnvelope::reservation_lifecycle(reservation_report),
        ),
        Err(BoardError::Reservation(ReservationReplayError::UnknownReservation(
            reservation_id,
        ))) => BoardDisplayOutcome::HeadlessResponse(
            OutputEnvelope::reservation_lifecycle_query_rejected(
                ReservationLifecycleQueryRejection::UnknownReservation { reservation_id },
            ),
        ),
        Err(error) => BoardDisplayOutcome::FactsUnavailable(OutputEnvelope::ledger_unreadable(
            CommandVerb::Board,
            &error.at(invocation_directory),
        )),
    }
}

#[cfg(test)]
mod tests {
    use cargo_berth_test_support::CommandDeadlineExt as _;

    use super::TerminalMaintenance;
    use crate::git::GitError;
    use crate::git::RetentionMaintenance;
    use crate::ids::ReservationId;

    #[test]
    fn terminal_refresh_deferrals_are_silent_until_one_notice_after_restore()
    -> Result<(), Box<dyn std::error::Error>> {
        const CHILD: &str = "CARGO_BERTH_TEST_TERMINAL_MAINTENANCE";
        const TEST: &str = "verb::board::tests::terminal_refresh_deferrals_are_silent_until_one_notice_after_restore";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe()?)
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD, "1")
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert!(
                diagnostic.starts_with("terminal restored\n"),
                "no notice while drawing: {diagnostic}"
            );
            assert_eq!(
                diagnostic
                    .matches("Retention-ref maintenance deferred:")
                    .count(),
                1,
                "{diagnostic}"
            );
            return Ok(());
        }
        let repository = tempfile::tempdir()?;
        for args in [
            vec!["init", "--quiet"],
            vec![
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "initial",
            ],
        ] {
            let output = cargo_berth_test_support::fixture_git_command()
                .current_dir(repository.path())
                .args(args)
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
        }
        let tip = cargo_berth_test_support::fixture_git_command()
            .current_dir(repository.path())
            .args(["rev-parse", "HEAD"])
            .bounded_output()?;
        let tip = String::from_utf8(tip.stdout)?.trim().parse()?;
        let id = ReservationId::new();
        let lock = repository.path().join(format!(
            ".git/{}.lock",
            crate::git::reservation_retention_ref_name(id)
        ));
        std::fs::create_dir_all(lock.parent().ok_or("lock directory")?)?;
        std::fs::write(&lock, b"")?;
        let output = cargo_berth_test_support::fixture_git_command()
            .current_dir(repository.path())
            .args(["config", "core.filesRefLockTimeout", "1"])
            .bounded_output()?;
        assert!(output.status.success(), "{output:?}");
        let Err(GitError::LockRefused(lock)) =
            crate::git::write_reservation_retention_ref(repository.path(), id, &tip)
        else {
            return Err("expected refusal".into());
        };
        let deferred = RetentionMaintenance::defer_retention(lock);
        let mut terminal = TerminalMaintenance {
            pending: RetentionMaintenance::Completed,
        };
        terminal.remember(&deferred);
        terminal.remember(&deferred);
        terminal.remember(&RetentionMaintenance::Completed);
        eprintln!("terminal restored");
        terminal.report_after_restore();
        terminal.report_after_restore();
        Ok(())
    }
}
