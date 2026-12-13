//! Compare the stored ticket and reservation with the Python ledger.

#[path = "../../tests/support/parity_checkout.rs"]
mod parity_checkout;

use std::error::Error;
use std::fs;

use cargo_berth_test_support::fixture_tempdir;
use rusqlite::Connection;
use rusqlite::OpenFlags;

use super::PathAttributes;
use super::ReservationBase;
use super::ReservationRole;
use super::ReservationRole::CheckpointEdit;
use super::ReservationRole::ExistingDestination;
use super::ReservationRole::NewDestination;
use super::ReservationRole::RecordedNeed;
use super::ReservationRole::ReferenceUpdate;
use super::ReservationRole::Source;
use super::ReservationRole::WidenedPath;
use super::ReservedMove;
use super::ReservedPath;
use super::TicketReservation;
use crate::ledger_read::tickets::StoredTicket;
use crate::ledger_read::tickets::TicketState;
use crate::ledger_read::tickets::UnitTickets;

const PYTHON_LEDGER: &str = include_str!("../../tests/ledger_read/oracle.py");

#[test]
fn reads_each_python_ticket_state_and_round_trips_the_full_reservation()
-> Result<(), Box<dyn Error>> {
    let python = parity_checkout::parity_checkout()?;
    let fixture = fixture_tempdir("cargo-style-ticket-reservation-");
    let database = fixture.path().join("ledger.sqlite");
    // Python recognizes fixture directories under a test-runs parent on the build disk.
    let test_runs = fixture.path().join("test-runs");
    fs::create_dir(&test_runs)?;
    let output = python
        .command()
        .env("TMPDIR", &test_runs)
        .args(["-B", "-s", "-c", PYTHON_LEDGER])
        .arg(&database)
        .output()?;
    assert!(
        output.status.success(),
        "Python ledger fixture failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );

    let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for (id, expected) in [
        ("1", TicketState::Queued),
        ("2", TicketState::Assigned),
        ("3", TicketState::Checkpointed),
        ("4", TicketState::Merged),
        ("5", TicketState::Dropped),
    ] {
        assert_eq!(
            StoredTicket::by_id(&connection, id)?.state,
            expected,
            "ticket {id}"
        );
    }
    let unit: String =
        connection.query_row("SELECT unit FROM tickets WHERE id='2'", [], |row| {
            row.get(0)
        })?;
    let active = UnitTickets::read(&connection, &unit)?;
    assert_eq!(
        active
            .open
            .iter()
            .map(|ticket| ticket.id.as_str())
            .collect::<Vec<_>>(),
        ["2"]
    );
    assert_eq!(
        active
            .queued
            .iter()
            .map(|ticket| ticket.id.as_str())
            .collect::<Vec<_>>(),
        ["1"]
    );

    let plan = TicketReservation::read(&connection, "5")?;
    assert_eq!(
        plan.base,
        ReservationBase::Recorded(StoredTicket::by_id(&connection, "4")?.checkpoint)
    );
    assert_eq!(
        plan.paths,
        [
            ReservedPath("crates/alpha/src/a.rs".into(), Source),
            ReservedPath("crates/alpha/src/a_new.rs".into(), NewDestination),
            ReservedPath("crates/alpha/src/extra.rs".into(), CheckpointEdit),
            ReservedPath("crates/alpha/src/extra.rs".into(), RecordedNeed),
            ReservedPath("crates/alpha/src/guide.md".into(), ReferenceUpdate),
            ReservedPath("crates/alpha/src/réservé\"😀.rs".into(), WidenedPath),
            ReservedPath("crates/alpha/src/z.rs".into(), Source),
            ReservedPath("crates/alpha/src/z_new.rs".into(), ExistingDestination),
        ],
    );
    assert_eq!(
        plan.moves,
        [
            ReservedMove(
                "crates/alpha/src/z.rs".into(),
                "crates/alpha/src/z_new.rs".into()
            ),
            ReservedMove(
                "crates/alpha/src/a.rs".into(),
                "crates/alpha/src/a_new.rs".into()
            ),
        ],
    );
    assert_eq!(plan.names, ["zeta", "éclair", "𐐀"]);
    assert_eq!(plan.attributes, PathAttributes::Scan);
    assert_eq!(plan.roots, ["crates/zeta", "crates/α"]);
    let saved: String = connection.query_row(
        "SELECT plan FROM ticket_reservations WHERE ticket='5'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(plan.encode()?.as_bytes(), saved.as_bytes());
    Ok(())
}

#[test]
fn reads_an_older_reservation_without_base_moves_or_reference_inputs() -> Result<(), Box<dyn Error>>
{
    let plan = TicketReservation::decode("1", r#"{"paths": [["a.rs", "source"]], "roots": []}"#)?;
    assert_eq!(plan.base, ReservationBase::Unrecorded);
    assert_eq!(
        plan.paths,
        [ReservedPath("a.rs".into(), ReservationRole::Source)]
    );
    assert_eq!(plan.moves, Vec::<ReservedMove>::new());
    assert_eq!(plan.names, Vec::<String>::new());
    assert_eq!(plan.attributes, PathAttributes::Skip);
    assert_eq!(plan.roots, Vec::<String>::new());
    Ok(())
}
