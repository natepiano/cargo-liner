//! Decode large journal tails concurrently. Only the caller applies events, in journal order.

use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use super::JournalError;
use super::JournalReplay;
use super::complete_prefix;
use super::decode_complete_records;
use crate::ledger::FileOperationError;
use crate::ledger::constants::DECODE_BATCH_BYTES;
use crate::ledger::constants::DECODE_WORKERS;
use crate::ledger::constants::JOURNAL_FILE_NAME;
use crate::ledger::constants::PARALLEL_REPLAY_BYTES;
use crate::ledger::constants::QUEUED_BATCHES_PER_WORKER;

impl JournalReplay {
    pub(in crate::ledger) fn replay_tail(
        self,
        appended: &[u8],
    ) -> Result<(Self, usize), JournalError> {
        if appended.len() < PARALLEL_REPLAY_BYTES {
            return self.extended_over(appended);
        }
        self.decode_batches(appended, DECODE_BATCH_BYTES)
    }

    fn decode_batches(
        mut self,
        appended: &[u8],
        batch_bytes: usize,
    ) -> Result<(Self, usize), JournalError> {
        let complete = complete_prefix(appended);
        let batches = record_batches(complete, batch_bytes);
        let fingerprint = self.fingerprint;
        thread::scope(|scope| {
            let digest = thread::Builder::new()
                .spawn_scoped(scope, || fingerprint.continued(complete))
                .map_err(worker_error)?;
            // Each channel carries one sequence of batches. Dropping the receivers on an error
            // releases blocked senders before the scope joins them.
            let mut receivers = Vec::new();
            for index in 0..DECODE_WORKERS.min(batches.len()) {
                let (sender, receiver) = mpsc::sync_channel(QUEUED_BATCHES_PER_WORKER);
                receivers.push(receiver);
                let assigned = batches.iter().skip(index).step_by(DECODE_WORKERS);
                thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        for batch in assigned {
                            let mut events = Vec::new();
                            let decoded = decode_complete_records(batch, 1, |event, bytes| {
                                events.push((event, bytes));
                            })
                            .map(|_| events);
                            if sender.send(decoded).is_err() {
                                break;
                            }
                        }
                    })
                    .map_err(worker_error)?;
            }
            for receiver in receivers.iter().cycle().take(batches.len()) {
                let batch = receiver
                    .recv()
                    .map_err(|error| worker_error(io::Error::other(error)))?;
                let prior = usize::try_from(self.record_count).map_err(JournalError::too_large)?;
                let events = batch.map_err(|mut error| {
                    if let JournalError::CorruptInteriorRecord { line, .. } = &mut error {
                        *line += prior;
                    }
                    error
                })?;
                for (event, bytes) in events {
                    self.apply_record(event, bytes);
                }
            }
            let fingerprint = digest.join().map_err(|_| {
                worker_error(io::Error::other("journal fingerprint worker stopped"))
            })?;
            self.cover_with_fingerprint(complete.len(), fingerprint)?;
            Ok((self, complete.len()))
        })
    }
}

fn worker_error(error: io::Error) -> JournalError {
    FileOperationError::new(
        "decode journal records",
        Path::new(JOURNAL_FILE_NAME),
        error,
    )
    .into()
}

fn record_batches(mut complete: &[u8], batch_bytes: usize) -> Vec<&[u8]> {
    let mut batches = Vec::new();
    while complete.len() > batch_bytes {
        let Some(end) = complete[batch_bytes..]
            .iter()
            .position(|byte| *byte == b'\n')
        else {
            break;
        };
        let (batch, rest) = complete.split_at(batch_bytes + end + 1);
        batches.push(batch);
        complete = rest;
    }
    if !complete.is_empty() {
        batches.push(complete);
    }
    batches
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::JournalError;
    use super::JournalReplay;
    use crate::ledger::constants::CURRENT_SCHEMA_VERSION;
    use crate::ledger::journal::fold_sequence_events;

    #[test]
    fn batches_preserve_order_fingerprint_and_partial_tail() -> Result<(), Box<dyn Error>> {
        let mut bytes = Vec::new();
        for event in fold_sequence_events()? {
            serde_json::to_writer(&mut bytes, &event)?;
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(b"unfinished");
        let expected = JournalReplay::empty().extended_over(&bytes)?;
        assert_eq!(JournalReplay::empty().decode_batches(&bytes, 1)?, expected);
        Ok(())
    }

    #[test]
    fn batches_report_first_bad_line_after_checkpoint() -> Result<(), Box<dyn Error>> {
        let mut bytes = serde_json::to_vec(&fold_sequence_events()?[0])?;
        bytes.push(b'\n');
        let (prefix, _) = JournalReplay::empty().extended_over(&bytes)?;
        bytes.extend_from_slice(b"\ninvalid\n");
        assert!(matches!(
            prefix.decode_batches(&bytes, 1),
            Err(JournalError::CorruptInteriorRecord { line: 3, .. })
        ));
        Ok(())
    }

    #[test]
    fn batches_reject_unknown_journal_schema() {
        let version = CURRENT_SCHEMA_VERSION + 1;
        let bytes = format!("{{\"schema_version\":{version}}}\n");
        assert!(
            matches!(JournalReplay::empty().decode_batches(bytes.as_bytes(), 1),
            Err(JournalError::UnsupportedSchemaVersion(_, found)) if found == version.into())
        );
    }
}
