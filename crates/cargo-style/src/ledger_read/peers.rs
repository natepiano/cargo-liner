//! Select the checkpoints on both sides of a ticket dependency.

use rusqlite::Connection;
use rusqlite::Error;

pub(super) fn checkpoints(connection: &Connection, id: &str) -> Result<Vec<String>, Error> {
    let mut statement = connection.prepare_cached(
        "SELECT peer.checkpoint FROM ticket_predecessors p JOIN tickets peer
             ON peer.id=CASE WHEN p.ticket=?1 THEN p.predecessor ELSE p.ticket END
             WHERE (p.ticket=?1 OR p.predecessor=?1) AND peer.checkpoint<>''",
    )?;
    let commits = statement
        .query_map([id], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(commits)
}
