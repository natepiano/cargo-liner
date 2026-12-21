//! Select the checkpoints on both sides of a ticket dependency.

use rusqlite::Error;
use rusqlite::Statement;

pub(super) const CHECKPOINTS: &str =
    "SELECT peer.checkpoint FROM ticket_predecessors p JOIN tickets peer
             ON peer.id=CASE WHEN p.ticket=?1 THEN p.predecessor ELSE p.ticket END
             WHERE (p.ticket=?1 OR p.predecessor=?1) AND peer.checkpoint<>''";

pub(super) fn checkpoints(statement: &mut Statement<'_>, id: &str) -> Result<Vec<String>, Error> {
    statement.query_map([id], |row| row.get(0))?.collect()
}
