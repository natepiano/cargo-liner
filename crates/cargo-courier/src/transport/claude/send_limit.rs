//! The limit on the messages of one sender to one recipient.
//!
//! A Claude session drops a message when messages of one sender come too fast, and the sender gets
//! no error. The Courier therefore counts the places of each `Pair` and stays below that limit.
//!
//! One file of the folder `send_limit` keeps one time for each pair: the time at which each place
//! is free again. A message moves this time `PLACE_INTERVAL` later. The name of the file comes from
//! a hash of the pair. The file is a JSON object with `version`, `address`, `recipient` and `time`,
//! and it holds nothing of a message.
//!
//! When the clock goes forward, places can be free too early.

use std::fs;
use std::io::Error as IoError;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::constants::PLACE_INTERVAL;
use super::constants::PLACES_WINDOW;
use super::constants::RECORD_EXTENSION;
use super::constants::SEND_LIMIT_FOLDER;
use super::constants::SEND_LIMIT_LIMITS;
use super::constants::SEND_LIMIT_VERSION;
use crate::budget::Budget;
use crate::budget::DeadlineError;
use crate::constants::CHECKSUM_PREFIX;
use crate::identity::Checksum;
use crate::mailbox;
use crate::mailbox::durable;
use crate::mailbox::durable::DurableError;
use crate::mailbox::lock::LockError;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::record;
use crate::mailbox::record::RecordError;
use crate::message::Timestamp;

/// The sender and the recipient that share the places.
#[derive(Clone, Copy, Debug)]
pub(super) struct Pair<'a> {
    /// The address that the session of the recipient counts.
    pub(super) address:   &'a str,
    /// The ID of the conversation of the recipient.
    pub(super) recipient: &'a str,
}

/// Whether a message of a `Pair` can go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Free,
    /// Each place is in use. The next one is free at this time.
    Later(Timestamp),
}

/// Why the places of a `Pair` are not known.
#[derive(Debug, thiserror::Error)]
pub(super) enum LimitError {
    #[error("the lock of the send limit")]
    Lock(#[from] LockError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error("the record of the send limit cannot be read")]
    Record(#[from] RecordError),
    #[error("the record of the send limit has no JSON form")]
    Form(#[from] Error),
    #[error("the address of the sender is too long for the send limit")]
    TooLong,
    #[error("the record of the send limit cannot be stored")]
    Durable(#[from] DurableError),
}

/// The content of the file of one `Pair`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PairRecord {
    version:   u64,
    address:   String,
    recipient: String,
    /// The time at which each place is free again.
    time:      Timestamp,
}

impl PairRecord {
    fn belongs_to(&self, pair: Pair<'_>) -> bool {
        self.version == SEND_LIMIT_VERSION
            && self.address == pair.address
            && self.recipient == pair.recipient
    }
}

/// The files of the send limit of this machine.
pub(super) struct SendLimit {
    state_root: PathBuf,
    folder:     PathBuf,
}

impl SendLimit {
    pub(super) fn new(state_root: &Path) -> Self {
        Self {
            state_root: state_root.to_owned(),
            folder:     state_root.join(SEND_LIMIT_FOLDER),
        }
    }

    /// Tells whether a place of `pair` is free now, and takes none. It repairs a damaged file, so a
    /// place becomes free also when no message goes.
    ///
    /// It reads `clock` one time, under the lock. A time from before the lock can be older than the
    /// time that another process stored, and that process would lose a part of its place.
    pub(super) fn check(
        &self,
        pair: Pair<'_>,
        clock: impl FnOnce() -> Timestamp,
        budget: &mut Budget,
    ) -> Result<Place, LimitError> {
        let lock = self.lock(budget)?;
        let now = clock();
        let all_free = self.all_free(&lock, pair, now, budget)?;
        Ok(place(all_free, now))
    }

    /// Takes a place of `pair`. Nothing gives it back. It reads `clock` as `check` does.
    pub(super) fn take(
        &self,
        pair: Pair<'_>,
        clock: impl FnOnce() -> Timestamp,
        budget: &mut Budget,
    ) -> Result<Place, LimitError> {
        let lock = self.lock(budget)?;
        let now = clock();
        let all_free = self.all_free(&lock, pair, now, budget)?;
        let place = place(all_free, now);
        if place == Place::Free {
            store(&lock, pair, all_free.plus(PLACE_INTERVAL))?;
            // The message has its place, so an error here changes nothing. The bytes of each file
            // that the search reads debit `budget`, also those of a file that stays.
            let _ = self.remove_one_past(&lock, now, budget);
        }
        Ok(place)
    }

    /// Takes the lock of the folder. A link in the place of the folder is an error.
    fn lock(&self, budget: &Budget) -> Result<MailboxLock, LimitError> {
        durable::create_record_folder_below(&self.state_root, &self.folder)?;
        Ok(MailboxLock::with_clock(
            &self.folder,
            budget.deadline.remaining()?,
            budget.deadline.clock,
        )?)
    }

    /// The time at which each place of `pair` is free, and `now` when that time is past. A damaged
    /// file counts as full, and so does a time that is too late for the present clock. Both are
    /// replaced, because the time must stay the same for the next call.
    fn all_free(
        &self,
        lock: &MailboxLock,
        pair: Pair<'_>,
        now: Timestamp,
        budget: &mut Budget,
    ) -> Result<Timestamp, LimitError> {
        let full = now.plus(PLACES_WINDOW);
        match read(&self.folder.join(file_name(pair)?), budget) {
            Err(RecordError::Missing) => return Ok(now),
            Ok(record) if record.belongs_to(pair) && record.time <= full => {
                return Ok(record.time.max(now));
            },
            Err(error) if !error.is_lost() => return Err(error.into()),
            Ok(_) | Err(_) => {},
        }
        store(lock, pair, full)?;
        Ok(full)
    }

    /// Removes the first file that it finds with a past time, and then stops. Each other send waits
    /// for the lock, so one send removes one file at most. A damaged file of another pair stays,
    /// because that pair counts as full.
    fn remove_one_past(
        &self,
        lock: &MailboxLock,
        now: Timestamp,
        budget: &mut Budget,
    ) -> Result<(), IoError> {
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == RECORD_EXTENSION)
            }) else {
                continue;
            };
            let is_past = read(&entry.path(), budget)
                .is_ok_and(|record| record.version == SEND_LIMIT_VERSION && record.time <= now);
            if is_past {
                let _ = mailbox::remove_record(lock, name);
                break;
            }
        }
        Ok(())
    }
}

/// The place that the next message finds. It needs one more `PLACE_INTERVAL` in the window.
fn place(all_free: Timestamp, now: Timestamp) -> Place {
    let wait = all_free.plus(PLACE_INTERVAL).since(now.plus(PLACES_WINDOW));
    if wait.is_zero() {
        Place::Free
    } else {
        Place::Later(now.plus(wait))
    }
}

fn read(path: &Path, budget: &mut Budget) -> Result<PairRecord, RecordError> {
    record::read(path, SEND_LIMIT_LIMITS, budget)
}

fn store(lock: &MailboxLock, pair: Pair<'_>, time: Timestamp) -> Result<(), LimitError> {
    let bytes = serde_json::to_vec(&PairRecord {
        version: SEND_LIMIT_VERSION,
        address: pair.address.to_owned(),
        recipient: pair.recipient.to_owned(),
        time,
    })?;
    // A later read cannot read a larger file, and the pair would stay full.
    if bytes.len() > SEND_LIMIT_LIMITS.bytes {
        return Err(LimitError::TooLong);
    }
    Ok(durable::replace(lock, &file_name(pair)?, &bytes)?)
}

/// The hexadecimal digits of the checksum of `pair`, with the extension of a record.
fn file_name(pair: Pair<'_>) -> Result<String, LimitError> {
    let digits: String = Checksum::of(serde_json::to_vec(&[pair.address, pair.recipient])?)
        .to_string()
        .chars()
        .skip(CHECKSUM_PREFIX.len())
        .collect();
    Ok(format!("{digits}.{RECORD_EXTENSION}"))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use serde_json::Value;
    use tempfile::TempDir;

    use super::LimitError;
    use super::LockError;
    use super::MailboxLock;
    use super::PLACE_INTERVAL;
    use super::PLACES_WINDOW;
    use super::Pair;
    use super::Place;
    use super::SEND_LIMIT_FOLDER;
    use super::SEND_LIMIT_LIMITS;
    use super::SendLimit;
    use super::Timestamp;
    use crate::budget::tests;
    use crate::mailbox::fixture;
    use crate::transport::claude::constants::SEND_PLACES;

    const OTHER_ADDRESS: Pair<'static> = Pair {
        address: "uds:/run/b.sock",
        ..PAIR
    };
    const OTHER_PAIR: Pair<'static> = Pair {
        recipient: OTHER_RECIPIENT.recipient,
        ..OTHER_ADDRESS
    };
    const OTHER_RECIPIENT: Pair<'static> = Pair {
        recipient: "c-other",
        ..PAIR
    };
    const PAIR: Pair<'static> = Pair {
        address:   "uds:/run/a.sock",
        recipient: "c-recipient",
    };

    struct Fixture {
        send_limit: SendLimit,
        root:       TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let root = fixture::folder();
            Self {
                send_limit: SendLimit::new(root.path()),
                root,
            }
        }

        fn check(&self, pair: Pair<'_>, now: Timestamp) -> Place {
            self.send_limit
                .check(pair, || now, &mut tests::ample())
                .unwrap()
        }

        fn take(&self, pair: Pair<'_>, now: Timestamp) -> Place {
            self.send_limit
                .take(pair, || now, &mut tests::ample())
                .unwrap()
        }

        /// Takes each place of `PAIR`.
        fn fill(&self, now: Timestamp) {
            for _ in 0..SEND_PLACES {
                assert_eq!(self.take(PAIR, now), Place::Free);
            }
        }

        fn file(&self, pair: Pair<'_>) -> PathBuf {
            self.send_limit.folder.join(super::file_name(pair).unwrap())
        }

        /// The stored time of `PAIR`.
        fn time(&self) -> Timestamp {
            super::read(&self.file(PAIR), &mut tests::ample())
                .unwrap()
                .time
        }
    }

    fn now() -> Timestamp { Timestamp::try_from("2026-02-28T10:00:00Z").unwrap() }

    /// The time when the first of the places that are in use since `now` is free.
    fn next() -> Timestamp { now().plus(PLACE_INTERVAL) }

    #[test]
    fn twenty_four_messages_go_and_the_next_one_gets_its_time() {
        assert_eq!(SEND_PLACES, 24);
        let fixture = Fixture::new();
        for _ in 0..SEND_PLACES {
            // A check takes no place.
            assert_eq!(fixture.check(PAIR, now()), Place::Free);
            assert_eq!(fixture.take(PAIR, now()), Place::Free);
        }
        assert_eq!(fixture.check(PAIR, now()), Place::Later(next()));
        assert_eq!(fixture.take(PAIR, now()), Place::Later(next()));

        let text = fs::read_to_string(fixture.file(PAIR)).unwrap();
        let record: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(record["address"], PAIR.address);
        assert_eq!(record["recipient"], PAIR.recipient);
        assert_eq!(
            record["time"],
            now().plus(PLACES_WINDOW).to_string().as_str()
        );
    }

    #[test]
    fn one_place_is_free_after_three_seconds() {
        assert_eq!(PLACE_INTERVAL.as_secs(), 3);
        let fixture = Fixture::new();
        fixture.fill(now());
        assert_eq!(fixture.take(PAIR, next()), Place::Free);
        let later = next().plus(PLACE_INTERVAL);
        assert_eq!(fixture.take(PAIR, next()), Place::Later(later));
        // Each place is free after the window.
        fixture.fill(next().plus(PLACES_WINDOW));
    }

    #[test]
    fn the_clock_is_read_under_the_lock_and_no_stored_time_moves_back() {
        let fixture = Fixture::new();
        // Another process filled the places while a call waited for the lock.
        let late = now().plus(Duration::from_millis(400));
        fixture.fill(late);
        let reads = Cell::new(0);
        let clock = || {
            let lock = MailboxLock::acquire(&fixture.send_limit.folder, Duration::ZERO);
            assert!(matches!(lock, Err(LockError::Busy)), "{lock:?}");
            reads.set(reads.get() + 1);
            late
        };
        let budget = &mut tests::ample();
        let expected = Place::Later(late.plus(PLACE_INTERVAL));
        assert_eq!(
            fixture.send_limit.check(PAIR, clock, budget).unwrap(),
            expected
        );
        assert_eq!(
            fixture.send_limit.take(PAIR, clock, budget).unwrap(),
            expected
        );
        assert_eq!(reads.get(), 2);
        assert_eq!(fixture.time(), late.plus(PLACES_WINDOW));
    }

    #[test]
    fn two_holders_take_exactly_the_free_places() {
        let fixture = Fixture::new();
        let root = &fixture.root;
        let start = Barrier::new(2);
        // Each read of the clock gives a later time.
        let reads = AtomicU64::new(0);
        let clock = || now().plus(Duration::from_millis(reads.fetch_add(1, Ordering::Relaxed)));
        // Each call opens the lock file again, so two threads use the lock as two processes do.
        let taken: usize = thread::scope(|scope| {
            [(); 2]
                .map(|()| {
                    scope.spawn(|| {
                        let send_limit = SendLimit::new(root.path());
                        let budget = &mut tests::ample();
                        start.wait();
                        (0..SEND_PLACES)
                            .filter(|_| {
                                send_limit.take(PAIR, clock, budget).unwrap() == Place::Free
                            })
                            .count()
                    })
                })
                .map(|holder| holder.join().unwrap())
                .iter()
                .sum()
        });
        assert_eq!(taken, SEND_PLACES as usize);
        // No holder lost a part of a place. The first read gave `now()`.
        assert_eq!(fixture.time(), now().plus(PLACES_WINDOW));
    }

    #[test]
    fn a_damaged_file_is_full_and_gives_a_place_after_three_seconds() {
        for damage in [
            "{".to_owned(),
            // The record of another version.
            format!(
                r#"{{"version":9,"address":"{}","recipient":"{}","time":"{}"}}"#,
                PAIR.address,
                PAIR.recipient,
                now()
            ),
            " ".repeat(SEND_LIMIT_LIMITS.bytes + 1),
        ] {
            let fixture = Fixture::new();
            assert_eq!(fixture.take(PAIR, now()), Place::Free);
            fs::write(fixture.file(PAIR), damage).unwrap();
            assert_eq!(fixture.check(PAIR, now()), Place::Later(next()));
            // The first check stored the time, so the place does not move away.
            assert_eq!(fixture.check(PAIR, next()), Place::Free);
            assert_eq!(fixture.take(PAIR, next()), Place::Free);
        }
    }

    #[test]
    fn a_clock_that_goes_back_counts_as_full() {
        let fixture = Fixture::new();
        let early = now();
        assert_eq!(
            fixture.take(PAIR, early.plus(2 * PLACES_WINDOW)),
            Place::Free
        );
        assert_eq!(fixture.check(PAIR, early), Place::Later(next()));
        assert_eq!(fixture.take(PAIR, next()), Place::Free);
    }

    #[test]
    fn another_recipient_has_its_own_places() {
        let fixture = Fixture::new();
        fixture.fill(now());
        for pair in [OTHER_ADDRESS, OTHER_RECIPIENT] {
            assert_eq!(fixture.take(pair, now()), Place::Free);
        }
    }

    #[test]
    fn each_send_removes_one_past_file_and_a_damaged_one_of_another_pair_stays() {
        let fixture = Fixture::new();
        fixture.take(OTHER_ADDRESS, now());
        fixture.take(OTHER_PAIR, now());
        fixture.take(OTHER_RECIPIENT, now());
        fs::write(fixture.file(OTHER_RECIPIENT), "{").unwrap();

        let count = || {
            [OTHER_ADDRESS, OTHER_PAIR]
                .into_iter()
                .filter(|pair| fixture.file(*pair).exists())
                .count()
        };
        // At the first time, no file is past.
        for (time, expected) in [(now(), 2), (next(), 1), (next(), 0)] {
            fixture.take(PAIR, time);
            assert_eq!(count(), expected);
        }
        assert!(fixture.file(OTHER_RECIPIENT).exists());
        assert!(fixture.file(PAIR).exists());
    }

    #[test]
    fn a_folder_error_takes_no_place() {
        let outside = TempDir::new().unwrap();
        let [file, link] = [(); 2].map(|()| TempDir::new().unwrap());
        fs::write(file.path().join(SEND_LIMIT_FOLDER), "").unwrap();
        symlink(outside.path(), link.path().join(SEND_LIMIT_FOLDER)).unwrap();
        for root in [file, link] {
            let send_limit = SendLimit::new(root.path());
            let budget = &mut tests::ample();
            for result in [
                send_limit.check(PAIR, now, budget),
                send_limit.take(PAIR, now, budget),
            ] {
                assert!(matches!(result, Err(LimitError::Durable(_))), "{result:?}");
            }
        }
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_address_above_the_size_of_a_record_takes_no_place() {
        let fixture = Fixture::new();
        let address = "a".repeat(SEND_LIMIT_LIMITS.bytes);
        let pair = Pair {
            address: &address,
            ..PAIR
        };
        let result = fixture.send_limit.take(pair, now, &mut tests::ample());
        assert!(matches!(result, Err(LimitError::TooLong)), "{result:?}");
        assert!(!fixture.file(pair).exists());
    }
}
