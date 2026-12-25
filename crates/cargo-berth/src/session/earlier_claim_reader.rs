//! The read of the claims from before an update that the session index does not hold yet.

use std::path::Path;
use std::time::Duration;
use std::time::Instant;

use super::EarlierClaims;
use super::SessionIdentityStore;
use super::SessionIndexPublication;
use super::SessionMappingChange;
use super::identity_mapping_path;
use crate::ledger;
use crate::ledger::ClaimRecordsRead;
use crate::ledger::JournalError;

/// Reads the claim records in parts, and saves the index after each part.
///
/// A process that a hook limit stops thus loses only the parts that it did not save.
pub(super) struct EarlierClaimReader {
    /// The progress in the saved index, which holds the claims of all records before it.
    saved:   EarlierClaims,
    /// The claims after `saved`.
    unsaved: Vec<SessionMappingChange>,
}

impl EarlierClaimReader {
    /// The lock file of the one process that reads the earlier claims.
    pub(super) const LOCK_FILE_NAME: &'static str = "earlier-claims.lock";
    const PART_BYTES: u64 = 32 * 1024 * 1024;
    /// The read starts no part when this time has passed since the read began.
    const TIME_LIMIT: Duration = Duration::from_secs(3);

    pub(super) const fn new(index: &SessionIdentityStore) -> Self {
        Self {
            saved:   index.earlier_claims,
            unsaved: Vec::new(),
        }
    }

    pub(super) fn read(mut self, index: &mut SessionIdentityStore, ledger_directory: &Path) {
        let start = Instant::now();
        while !index.holds_earlier_claims() && start.elapsed() < Self::TIME_LIMIT {
            // The ledger read of the same command reports a journal that it cannot open.
            if self
                .read_part(index, ledger_directory, Self::PART_BYTES)
                .is_err()
            {
                return;
            }
        }
    }

    fn read_part(
        &mut self,
        index: &mut SessionIdentityStore,
        ledger_directory: &Path,
        maximum_bytes: u64,
    ) -> Result<(), JournalError> {
        let position = match index.earlier_claims {
            EarlierClaims::ReadTo(position) => Some(position),
            EarlierClaims::Unread | EarlierClaims::Read => None,
        };
        let read =
            ledger::read_claim_records(ledger_directory, position, maximum_bytes, |event| {
                self.unsaved.push(SessionMappingChange::for_event(event));
            })?;
        let progress = match read {
            ClaimRecordsRead::To(position) => EarlierClaims::ReadTo(position),
            ClaimRecordsRead::All => EarlierClaims::Read,
        };
        index.add_earlier_claims(&self.unsaved, progress);
        self.save(index, ledger_directory);
        Ok(())
    }

    /// Save the claims in the current index. This does not wait for another writer. Without a save,
    /// the claims stay for the save of the next part.
    ///
    /// Another writer can replace the index with one that it prepared before the last save, or with
    /// a complete one. The read then continues from that index and its progress.
    fn save(&mut self, index: &mut SessionIdentityStore, ledger_directory: &Path) {
        let Some(publication) = SessionIndexPublication::try_lock(ledger_directory) else {
            return;
        };
        let mapping_path = identity_mapping_path(ledger_directory);
        let Ok(mut current) = SessionIdentityStore::read_saved(&mapping_path) else {
            return;
        };
        current.catch_up(ledger_directory);
        // An index without a journal position cannot save the progress of this read.
        if current.earlier_claims != self.saved || current.journal_position.is_none() {
            self.saved = current.earlier_claims;
            self.unsaved.clear();
            *index = current;
            return;
        }
        current.add_earlier_claims(&self.unsaved, index.earlier_claims);
        if let Ok(bytes) = serde_json::to_vec(&current)
            && publication.replace(&mapping_path, &bytes).is_ok()
        {
            self.saved = index.earlier_claims;
            self.unsaved.clear();
        }
    }
}

#[cfg(test)]
pub(super) use tests::CLAIM_RECORD;

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::Path;

    use serde_json::Value;

    use super::EarlierClaimReader;
    use super::SessionIdentityStore;
    use super::SessionIndexPublication;
    use crate::ids::ReservationId;
    use crate::ledger;
    use crate::session;

    const CLAIMANT: &str = "53cbd814-74dd-4655-a2e1-dc6615f1fb9d";
    /// One claim that the Claude Code session `CLAIMANT` made under the name `WORK_NAME`.
    pub(in crate::session) const CLAIM_RECORD: &str = r#"{"schema_version":2,"event_id":"01a2a829-5a54-7d93-9fdb-2d69ab899a5c","actor":{"repository":"01a069e3-f5b0-7b72-b619-006afc838755","worktree":"01a2a6f7-c644-7d70-bf16-87211b785fab","run":"01a2a829-5a28-7e42-822f-7b279762b98a"},"identity_inputs":{"status":"recorded","invocation_directory":{"status":"utf8","path":"/repository"},"cargo_berth_session_id":{"status":"utf8","value":"unit.phase-one"},"claude_code_session_id":{"status":"utf8","value":"53cbd814-74dd-4655-a2e1-dc6615f1fb9d"},"cargo_berth_run":{"status":"unset"},"git_dir":{"status":"unset"},"git_common_dir":{"status":"unset"}},"resolved_session":{"status":"available","session_id":"unit.phase-one"},"at":"2026-12-24T13:06:52.116Z","projection_generation":1,"op":"claim","reservation_id":"01a2a829-5a28-7e42-822f-7b33873ec9b1","scopes":[{"path":"seed.rs","kind":"file"}],"source":{"kind":"explicit"},"purpose":{"kind":"not_provided_by_caller"},"trunk_at_claim":"29c3d189b132e888529f04b7dfa7ff8bef6a2d0f","target":{"target":"refs/heads/main","source":"claim_argument"},"head_snapshot":{"kind":"branch","full_ref":"refs/heads/main","head":"1ca9e9d92a75bc90edc3289fc281431b1bfcb696"},"phase_start_head":"1ca9e9d92a75bc90edc3289fc281431b1bfcb696","worktree_root":"/repository","worktree_administrative_locator":"worktrees/worktree","authorization":{"kind":"no_conflict"},"coordination_identity_provenance":"not_presented"}"#;
    const RECORDED_ID: &str = "01a2a829-5a28-7e42-822f-7b33873ec9b1";
    const RUN: &str = "01a2a829-5a28-7e42-822f-7b279762b98a";
    const WORK_NAME: &str = "unit.phase-one";

    fn saved_index(directory: &Path) -> Result<Value, Box<dyn Error>> {
        Ok(serde_json::from_slice(&fs::read(
            session::identity_mapping_path(directory),
        )?)?)
    }

    /// Write a journal with two claims and an index that does not know the claimant.
    fn write_older_index(directory: &Path) -> Result<([String; 2], Value), Box<dyn Error>> {
        let ids = [ReservationId::new(), ReservationId::new()].map(|id| id.to_string());
        let journal = ids
            .iter()
            .map(|id| CLAIM_RECORD.replace(RECORDED_ID, id) + "\n")
            .collect::<String>();
        fs::write(directory.join(ledger::JOURNAL_FILE_NAME), journal)?;
        let position = ledger::read_session_journal(directory, None, |_| {})?;
        let older = serde_json::json!({
            "identities": {},
            "owned_reservations": {WORK_NAME: {&ids[0]: RUN, &ids[1]: RUN}},
            "journal_position": position,
        });
        fs::write(session::identity_mapping_path(directory), older.to_string())?;
        Ok((ids, older))
    }

    /// A writer prepares its index before the first save of the reader, and publishes it after.
    #[test]
    fn a_replaced_index_loses_no_claim_of_an_earlier_part() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let directory = directory.path();
        let (ids, older) = write_older_index(directory)?;
        let mut index = SessionIdentityStore::read_current(directory)?;
        let mut reader = EarlierClaimReader::new(&index);

        reader.read_part(&mut index, directory, 1)?;

        let first = saved_index(directory)?;
        assert_eq!(first["renamed_claims"][CLAIMANT][&ids[0]], RUN);
        assert!(first["earlier_claims"]["read_to"].is_object(), "{first}");

        // One part finds the older index. Two parts read a claim each, and the last finds the end.
        fs::write(session::identity_mapping_path(directory), older.to_string())?;
        for _ in 0..4 {
            assert!(!index.holds_earlier_claims());
            reader.read_part(&mut index, directory, 1)?;
        }

        let complete = saved_index(directory)?;
        assert_eq!(complete["earlier_claims"], "read");
        for id in &ids {
            assert_eq!(complete["renamed_claims"][CLAIMANT][id], RUN);
        }
        Ok(())
    }

    /// Another writer holds the index lock, so the first part stays unsaved until the next save.
    #[test]
    fn a_reader_saves_a_part_after_another_writer_ends() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let directory = directory.path();
        let (ids, older) = write_older_index(directory)?;
        let mut index = SessionIdentityStore::read_current(directory)?;
        let mut reader = EarlierClaimReader::new(&index);
        let writer = SessionIndexPublication::lock(directory)?;
        reader.read_part(&mut index, directory, 1)?;
        assert_eq!(saved_index(directory)?, older);
        drop(writer);

        reader.read_part(&mut index, directory, 1)?;

        let saved = saved_index(directory)?;
        for id in &ids {
            assert_eq!(saved["renamed_claims"][CLAIMANT][id], RUN);
        }
        Ok(())
    }

    /// Another writer replays the complete journal while the reader has only the first claim.
    #[test]
    fn a_reader_takes_the_claims_of_a_complete_index() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let directory = directory.path();
        let (ids, mut complete) = write_older_index(directory)?;
        let mut index = SessionIdentityStore::read_current(directory)?;
        let mut reader = EarlierClaimReader::new(&index);
        reader.read_part(&mut index, directory, 1)?;
        complete["earlier_claims"] = "read".into();
        complete["renamed_claims"] = serde_json::json!({CLAIMANT: {&ids[0]: RUN, &ids[1]: RUN}});
        fs::write(
            session::identity_mapping_path(directory),
            complete.to_string(),
        )?;

        reader.read_part(&mut index, directory, 1)?;

        assert!(index.holds_earlier_claims());
        assert_eq!(serde_json::to_value(&index)?, complete);
        Ok(())
    }
}
