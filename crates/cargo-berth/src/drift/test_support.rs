//! Drift reports, and the wire form of their parts, shared by the unit tests.

use serde_json::Error;
use serde_json::Value;
use serde_json::json;

use super::DriftOutcome;
use super::DriftReport;
use crate::ids::ReservationId;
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
