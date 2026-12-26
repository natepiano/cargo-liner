//! The faults that only the tests cause on the Claude route, and the check that nothing arrived.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::json;

use super::claude_peers;
use super::claude_peers::ClaudePeers;
use super::claude_peers::RECIPIENT_RECORD;

/// The size of each record of `ClaudePeers::add_large_records`, the largest that the program reads.
const LARGE_RECORD_BYTES: usize = 4_096;
/// These records alone have 131,072 bytes, the limit of one search. The records of the two
/// conversations bring the sum above it.
const LARGE_RECORDS: usize = 32;
/// These records and the records of the two conversations have more than 98,304 bytes, where the
/// alert opens, and fewer than the limit of one search.
const RECORDS_NEAR_LIMIT: usize = 26;

impl ClaudePeers<'_> {
    /// Delivers the next request and gives the text that arrived. The transcript of the recipient
    /// is then empty, so no later check can find the message.
    pub(crate) fn deliver_with_empty_transcript(&self) -> io::Result<String> {
        self.deliver_next_with(|_| fs::write(self.scene.transcript(), ""))
    }

    /// Does the work of the Courier for the next request, and ends the conversation of the
    /// recipient before the input of the Courier. The Courier gets no reply.
    pub(crate) fn lose_recipient(&self) -> io::Result<()> {
        let request = self.next_request()?;
        fs::remove_file(self.scene.sessions().join(RECIPIENT_RECORD))?;
        let envelope = claude_peers::envelope(&request)?;
        let mut submitted = claude_peers::submit(&request, &envelope)?;
        claude_peers::require_no_reply(&mut submitted.courier)
    }

    /// Adds valid session records of other conversations. All records together are then above the
    /// limit of one search.
    pub(crate) fn add_large_records(&self) -> io::Result<()> { self.write_records(LARGE_RECORDS) }

    /// Adds fewer of these records, so that one search still reads each record.
    pub(crate) fn add_records_near_limit(&self) -> io::Result<()> {
        self.write_records(RECORDS_NEAR_LIMIT)
    }

    fn write_records(&self, count: usize) -> io::Result<()> {
        let record = json!({ "pid": 1, "sessionId": "other", "procStart": "1" }).to_string();
        // The spaces do not change the value of the record.
        let record = format!("{record:<LARGE_RECORD_BYTES$}");
        self.large_records(count)
            .try_for_each(|path| fs::write(path, &record))
    }

    pub(crate) fn remove_large_records(&self) -> io::Result<()> {
        self.large_records(LARGE_RECORDS)
            .try_for_each(fs::remove_file)
    }

    fn large_records(&self, count: usize) -> impl Iterator<Item = PathBuf> {
        let sessions = self.scene.sessions();
        (0..count).map(move |number| sessions.join(format!("other-{number}.json")))
    }

    /// Stops the test when a message waits at the recipient.
    pub(crate) fn assert_no_arrival(&self) {
        let result = self.require_no_arrival();
        assert!(result.is_ok(), "{result:?}");
    }
}
