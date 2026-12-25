//! A bounded read of the claim records of the journal.

use std::io::BufRead;
use std::io::BufReader;
use std::io::Seek;
use std::io::SeekFrom;
use std::path::Path;

use super::JournalError;
use super::JournalEvent;
use super::JournalFileIdentity;
use super::session_journal;
use super::session_journal::JournalGenerationHeader;
use super::session_journal::SessionJournalPosition;
use crate::ledger::FileOperationError;
use crate::ledger::constants::CLAIM_OPERATION;
use crate::ledger::constants::JOURNAL_FILE_NAME;
use crate::ledger::constants::READ_JOURNAL;
use crate::ledger::constants::SEEK_JOURNAL;

/// How far one bounded read of the claim records came.
pub(crate) enum ClaimRecordsRead {
    /// More records can follow this position.
    To(SessionJournalPosition),
    /// The read reached the end of the journal.
    All,
}

/// Read the claim records after `position`, one record at a time.
///
/// The read ends after `maximum_bytes`, at the end of a record. A position that names no prefix of
/// the journal starts the read again at the first record. The text search finds the few claims
/// before a decode, and memory holds one record.
pub(crate) fn read_claim_records(
    directory: &Path,
    position: Option<SessionJournalPosition>,
    maximum_bytes: u64,
    mut apply: impl FnMut(&JournalEvent),
) -> Result<ClaimRecordsRead, JournalError> {
    let path = &directory.join(JOURNAL_FILE_NAME);
    let (mut journal, metadata) = session_journal::open_session_journal(path)?;
    let start = position
        .filter(|position| position.matches_prefix(&mut journal, &metadata))
        .map_or(0, |position| position.end);
    journal
        .seek(SeekFrom::Start(start))
        .map_err(FileOperationError::at(SEEK_JOURNAL, path))?;
    let mut journal = BufReader::new(journal);
    let mut record = Vec::new();
    let mut end = start;
    loop {
        record.clear();
        let bytes = journal
            .read_until(b'\n', &mut record)
            .map_err(FileOperationError::at(READ_JOURNAL, path))?;
        let Some(complete) = record.strip_suffix(b"\n") else {
            return Ok(ClaimRecordsRead::All);
        };
        end += u64::try_from(bytes).map_err(JournalError::too_large)?;
        // Only a complete ledger replay reports a damaged record. Its claim stays missing here.
        if std::str::from_utf8(complete).is_ok_and(|text| text.contains(CLAIM_OPERATION))
            && let Ok(event) = super::decode_record(complete, 1)
        {
            apply(&event);
        }
        if end - start >= maximum_bytes
            && let Ok(header) = serde_json::from_slice::<JournalGenerationHeader>(complete)
        {
            return Ok(ClaimRecordsRead::To(SessionJournalPosition {
                file: JournalFileIdentity::from(&metadata),
                end,
                generation: header.projection_generation,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::Path;

    use tempfile::tempdir;

    use super::ClaimRecordsRead;
    use super::SessionJournalPosition;
    use super::read_claim_records;
    use crate::ids::ReservationId;
    use crate::ledger::constants::JOURNAL_FILE_NAME;
    use crate::ledger::journal::JournalError;
    use crate::ledger::journal::JournalEvent;
    use crate::ledger::journal::JournalOperation;
    use crate::ledger::journal::tests;

    /// The last part finds only a record that another process still writes.
    #[test]
    fn claim_record_parts_continue_where_the_last_part_ended()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let ids = write_claim_journal(directory.path(), 3)?;
        let mut journal = fs::File::options()
            .append(true)
            .open(directory.path().join(JOURNAL_FILE_NAME))?;
        journal.write_all(br#"{"op":"claim""#)?;

        assert_eq!(read_claims_in_parts(directory.path(), None)?, (ids, 4));
        Ok(())
    }

    #[test]
    fn a_replaced_journal_gives_its_claim_records_from_the_start()
    -> Result<(), Box<dyn std::error::Error>> {
        let (old, new) = (tempdir()?, tempdir()?);
        write_claim_journal(old.path(), 1)?;
        let ClaimRecordsRead::To(position) = read_claim_records(old.path(), None, 1, |_| {})?
        else {
            return Err("the part should end at the first record".into());
        };
        let ids = write_claim_journal(new.path(), 2)?;

        assert_eq!(read_claims_in_parts(new.path(), Some(position))?, (ids, 3));
        Ok(())
    }

    fn write_claim_journal(
        directory: &Path,
        claims: usize,
    ) -> Result<Vec<ReservationId>, Box<dyn std::error::Error>> {
        let ids = (0..claims)
            .map(|_| ReservationId::new())
            .collect::<Vec<_>>();
        let mut journal = fs::File::create(directory.join(JOURNAL_FILE_NAME))?;
        for id in &ids {
            let mut event = serde_json::to_value(tests::fully_populated_claim_event())?;
            event["reservation_id"] = serde_json::to_value(id)?;
            // The journal keeps the field order of `JournalEvent`.
            let event: JournalEvent = serde_json::from_value(event)?;
            writeln!(journal, "{}", serde_json::to_string(&event)?)?;
        }
        Ok(ids)
    }

    /// Read parts of one record each, and return the claims and the number of parts.
    fn read_claims_in_parts(
        directory: &Path,
        mut position: Option<SessionJournalPosition>,
    ) -> Result<(Vec<ReservationId>, usize), JournalError> {
        let mut claims = Vec::new();
        for parts in 1.. {
            let read = read_claim_records(directory, position, 1, |event| {
                if let JournalOperation::Claim { reservation_id, .. } = &event.operation {
                    claims.push(*reservation_id);
                }
            })?;
            match read {
                ClaimRecordsRead::To(end) => position = Some(end),
                ClaimRecordsRead::All => return Ok((claims, parts)),
            }
        }
        Ok((claims, 0))
    }
}
