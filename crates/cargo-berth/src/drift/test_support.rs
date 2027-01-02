//! Shared history fixtures and drift reports for unit tests.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::error::Error as TestError;
use std::fs;
use std::path::Path;

use serde_json::Error;
use serde_json::Value;
use serde_json::json;

use super::DriftOutcome;
use super::DriftReport;
use super::git_output;
use super::git_output::IncursionPathCommit;
use super::writes;
use crate::edge::CrossTargetPredecessorEvidence;
use crate::edge::RepositoryReservationSnapshot;
use crate::edge::RepositorySnapshot;
use crate::edge::TargetObservation;
use crate::git;
use crate::git::LogKind;
use crate::git::LogReason;
use crate::git::PathLogHistory;
use crate::git::PathLogRange;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::git::RepositorySnapshot as GitRepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::IntegrationTarget;
use crate::output::OutputEnvelope;

const CHANGED_PATH: &str = "src/lib.rs";
const PHASE_START: &str = "1111111111111111111111111111111111111111";

pub(crate) fn drift_envelope(report: DriftReport) -> OutputEnvelope {
    OutputEnvelope::drift(DriftOutcome::Checked(Box::new(report)))
}

pub(crate) fn permitted_report(
    path_attribution: &Value,
    results: &Value,
) -> Result<DriftReport, Error> {
    report(path_attribution, results, &json!({"status": "permitted"}))
}

pub(super) fn report(
    path_attribution: &Value,
    results: &Value,
    scope_acquisition: &Value,
) -> Result<DriftReport, Error> {
    serde_json::from_value(json!({
        "comparison": "cheap_delta",
        "widening": path_attribution,
        "results": results,
        "scope_acquisition": scope_acquisition,
    }))
}

/// The attribution of a path that each of two reservations can own.
pub(crate) fn ambiguous_attribution(candidates: [ReservationId; 2]) -> Value {
    json!({
        "status": "ambiguous",
        "candidates": candidates,
        "paths": [CHANGED_PATH],
    })
}

/// The result of a reservation that could not widen, because `holder` has the path.
pub(crate) fn collision(reservation_id: ReservationId, holder: ReservationId) -> Value {
    changed(
        reservation_id,
        &[json!({
            "kind": "collision",
            "foreign_reservation_ids": [holder],
            "paths": [CHANGED_PATH],
        })],
    )
}

pub(crate) fn widening(reservation_id: ReservationId) -> Value {
    changed(
        reservation_id,
        &[json!({
            "kind": "widened",
            "added_scopes": [{"kind": "file", "path": CHANGED_PATH}],
        })],
    )
}

/// The result of a reservation with these `DriftEffect` values.
pub(crate) fn changed(reservation_id: ReservationId, effects: &[Value]) -> Value {
    json!({
        "status": "changed",
        "reservation_id": reservation_id,
        "effects": effects,
    })
}

pub(crate) fn unreadable_phase_start(reservation_id: ReservationId) -> Value {
    json!({
        "status": "phase_start_object_unknown",
        "reservation_id": reservation_id,
        "phase_start": PHASE_START,
    })
}

pub(super) fn integration_snapshot(
    root: &Path,
    base: &GitObjectId,
    reservations: Vec<RepositoryReservationSnapshot>,
) -> Result<RepositorySnapshot, Box<dyn TestError>> {
    fs::write(
        root.join(".git/refs/heads/integration"),
        format!("{base}\n"),
    )?;
    let integration = IntegrationTarget::from_branch_argument("integration")?;
    Ok(RepositorySnapshot::new(
        integration.clone(),
        BTreeMap::from([(integration, TargetObservation::Resolved(base.clone()))]),
        HashMap::new(),
        reservations,
        Vec::new(),
        CrossTargetPredecessorEvidence::default(),
    ))
}

pub(super) fn compare_merge_writes(
    repository: &GitRepositorySnapshot,
    ancestry: &PhaseStartTargetFirstParentHistories,
    base: &GitObjectId,
    start: &GitObjectId,
    main: &GitObjectId,
    head: &GitObjectId,
) -> Result<(), Box<dyn TestError>> {
    let starts = std::slice::from_ref(start);
    let history = git::unit_write_history(
        repository.repository_root(),
        head,
        std::slice::from_ref(main),
        starts,
    )?;
    assert_eq!(history.boundary.excluded(), std::slice::from_ref(base));
    let paths = ["x".parse()?, "y".parse()?];
    let select = |range: &PathLogRange| -> Result<_, Box<dyn TestError>> {
        let mut commits = read_log(repository, head, range)?;
        assert!(commits.iter().any(|commit| &commit.commit == main));
        writes::include_head_resolution(repository, ancestry, head, &paths, &mut commits);
        writes::selected_writes(
            repository,
            ancestry,
            starts,
            &history.ranges,
            &commits,
            head,
        )
    };
    let selected = select(&history.boundary)?;
    assert_eq!(selected, select(&PathLogRange::default())?);
    assert_eq!(selected.0[start], paths[..1]);
    assert_eq!(selected.1, paths[..1]);
    Ok(())
}

pub(super) fn read_log(
    repository: &GitRepositorySnapshot,
    head: &GitObjectId,
    range: &PathLogRange,
) -> Result<Vec<IncursionPathCommit>, Box<dyn TestError>> {
    let paths = ["x".parse()?, "y".parse()?];
    let output = git_output::completed_git_output(git::incursion_path_log(
        repository.repository_root(),
        head,
        range,
        &paths,
        PathLogHistory::Simplified,
        LogKind::UnitWrites,
        LogReason::Requested,
    ))?;
    Ok(git_output::parse_incursion_path_log(&output.output.stdout)
        .map_err(|error| error.output_at(&output.source))?)
}
