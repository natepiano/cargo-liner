//! The build of the index.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::fs::DirEntry;
use std::fs::File;
use std::fs::OpenOptions;
use std::fs::TryLockError;
use std::io;
use std::io::Error;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::thread;

use serde::Deserialize;
use serde_json::Error as SerdeError;
use serde_json::Value;
use serde_json::value::RawValue;

use super::format;
use super::format::ByteRange;
use super::format::Entry;
use super::format::Header;
use super::format::RecordVersion;
use super::key::IndexKey;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::constants::HomeError;
use crate::routing::constants::BLOCK_BYTES;
use crate::routing::constants::BUILD_TRIES;
use crate::routing::constants::FEWEST_BLOCKS;
use crate::routing::constants::HEADER_BYTES;
use crate::routing::constants::INDEX_MODE;
use crate::routing::constants::LOCK_RETRY;
use crate::routing::constants::MOST_BLOCKS;
use crate::routing::constants::RECORD_BYTES;
use crate::routing::constants::ROWS_PER_KEY;
use crate::routing::constants::SPLIT_BYTES;
use crate::routing::constants::STAFF_SCHEMA;
use crate::support::file_place;
use crate::support::regular_file;

/// The form of the staff record. The value is `null` in a record that names no form.
#[derive(Deserialize)]
struct RecordForm {
    #[serde(default)]
    schema: Value,
}

/// The staff record with the exact text of each row.
#[derive(Deserialize)]
struct StaffRecord<'text> {
    #[serde(borrow)]
    rows: Vec<&'text RawValue>,
}

/// Why a staff record gives no index.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BuildError {
    #[error("the staff record: {0}")]
    Record(SerdeError),
    #[error("the staff record has the `schema` {0}, and the known one is {STAFF_SCHEMA}")]
    Schema(Value),
    #[error("row {number} of the staff record: {error}")]
    Row { number: usize, error: JsonError },
    #[error("the index: {0}")]
    Index(#[from] SerdeError),
    #[error("a block of the index is larger than {BLOCK_BYTES} bytes")]
    BlockTooLarge,
}

/// Why no index was made. The old index stays.
#[derive(Debug, thiserror::Error)]
pub(crate) enum IndexError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("`{}` is the staff record; the index needs another path", .0.display())]
    SameFile(PathBuf),
    #[error("read `{}`: {error}", .path.display())]
    Read { path: PathBuf, error: ReadError },
    #[error("`{}` has more than {RECORD_BYTES} bytes", .0.display())]
    RecordTooLarge(PathBuf),
    #[error(transparent)]
    Build(#[from] BuildError),
    #[error("write `{}`: {error}", .path.display())]
    Write { path: PathBuf, error: Error },
    #[error("`{}` changed during each of {BUILD_TRIES} tries", .0.display())]
    Changed(PathBuf),
    #[error("the build of the index: {0}")]
    Deadline(#[from] DeadlineError),
}

/// A complete index that is not at its place yet. It is removed when nothing installs it.
struct NewIndex {
    temporary: PathBuf,
}

impl NewIndex {
    /// Writes the index beside its place. A file of another program at this path is an error.
    fn write(index: &Path, bytes: &[u8]) -> Result<Self, IndexError> {
        let mut temporary = temporary_prefix(index.as_os_str());
        temporary.push(process::id().to_string());
        let temporary = PathBuf::from(temporary);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(INDEX_MODE)
            .open(&temporary)
            .map_err(|error| unwritable(&temporary, error))?;
        let new_index = Self { temporary };
        file.write_all(bytes)
            .map_err(|error| unwritable(&new_index.temporary, error))?;
        Ok(new_index)
    }

    fn install(self, index: &Path) -> Result<(), IndexError> {
        fs::rename(&self.temporary, index).map_err(|error| unwritable(index, error))
    }
}

impl Drop for NewIndex {
    fn drop(&mut self) {
        // The file is absent after `install`. Another error leaves a file that no lookup reads.
        let _ = fs::remove_file(&self.temporary);
    }
}

/// Makes the index of the staff record `staff` and puts it at `index`.
///
/// The build ends at the deadline of `budget` and debits each byte that it reads. A record that
/// does not fit in the allowance that is left gives a `ReadError::Allowance`.
pub(in crate::routing) fn write_index(
    staff: &Path,
    index: &Path,
    budget: &mut Budget,
) -> Result<(), IndexError> {
    replace_index(staff, index, budget, read_record)
}

/// Replaces the index in one step. An error leaves the old index.
///
/// A record that changes during a build starts the build again. The last check of the record and
/// the replacement are under one lock, so an index never replaces the index of a newer record.
fn replace_index(
    staff: &Path,
    index: &Path,
    budget: &mut Budget,
    mut read: impl FnMut(&Path, &mut Budget) -> Result<(Vec<u8>, RecordVersion), ReadError>,
) -> Result<(), IndexError> {
    if is_same_file(staff, index)? {
        return Err(IndexError::SameFile(index.to_owned()));
    }
    for _ in 0..BUILD_TRIES {
        budget.deadline.remaining()?;
        let (text, version) = read(staff, budget).map_err(|error| unreadable(staff, error))?;
        let bytes = match build(&text, version.modified_ns) {
            Ok(bytes) => bytes,
            Err(error) if current_version(staff)? == version => return Err(error.into()),
            // The text can be a part of the old record and a part of the new one.
            Err(_) => continue,
        };
        let _lock = lock_folder(index, &budget.deadline)?;
        remove_left_files(index, budget);
        budget.deadline.remaining()?;
        let new_index = NewIndex::write(index, &bytes)?;
        budget.deadline.remaining()?;
        if current_version(staff)? == version {
            return new_index.install(index);
        }
    }
    Err(IndexError::Changed(staff.to_owned()))
}

/// Reads the whole staff record. A record that does not fit in the allowance debits nothing, so the
/// attempt can still read other files.
fn read_record(path: &Path, budget: &mut Budget) -> Result<(Vec<u8>, RecordVersion), ReadError> {
    let record = regular_file::open(path)?;
    let version = RecordVersion::of(&record)?;
    // The read needs one more byte to find the end of the record.
    let reservation = budget.reads.reserve(version.bytes.saturating_add(1))?;
    budget.reads.settle(reservation, 0);
    let text = bounded::read_capped(record, RECORD_BYTES, budget)?;
    Ok((text, version))
}

fn current_version(staff: &Path) -> Result<RecordVersion, IndexError> {
    regular_file::open(staff)
        .and_then(|record| RecordVersion::of(&record))
        .map_err(|error| unreadable(staff, error.into()))
}

/// Whether `index` is the file or the place of the staff record. The place matters because the
/// writer of the record can replace the file between the two reads of `is_at`.
fn is_same_file(staff: &Path, index: &Path) -> Result<bool, IndexError> {
    let record = regular_file::open(staff).map_err(|error| unreadable(staff, error.into()))?;
    let is_record = file_place::is_at(&record, index).map_err(|error| unwritable(index, error))?;
    let staff_place = place(staff).map_err(|error| unreadable(staff, error.into()))?;
    let index_place = place(index).map_err(|error| unwritable(index, error))?;
    Ok(is_record || staff_place == index_place)
}

/// The path of a file with no link and no other spelling in its folder.
fn place(path: &Path) -> io::Result<PathBuf> {
    let folder = fs::canonicalize(folder_of(path))?;
    Ok(path
        .file_name()
        .map_or_else(|| folder.clone(), |name| folder.join(name)))
}

/// The folder of a file. A path of one name has an empty parent, and its file is in the working
/// folder.
fn folder_of(path: &Path) -> &Path {
    path.parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Locks the folder of the index against other builds. The lock ends with the returned file.
fn lock_folder(index: &Path, deadline: &Deadline) -> Result<File, IndexError> {
    let path = folder_of(index);
    let folder = File::open(path).map_err(|error| unwritable(path, error))?;
    loop {
        let left = deadline.remaining()?;
        match folder.try_lock() {
            Ok(()) => return Ok(folder),
            Err(TryLockError::WouldBlock) => {
                #[cfg(test)]
                deadline.clock.signal_wait();
                thread::sleep(left.min(LOCK_RETRY));
            },
            Err(TryLockError::Error(error)) => return Err(unwritable(path, error)),
        }
    }
}

/// Removes the temporary file of each build that stopped before its end. A file that cannot be
/// removed stays, because no lookup reads it.
///
/// The caller has the lock of `lock_folder`. A build has this lock from before it creates its
/// temporary file until it renames or removes the file, so no live build loses its file here.
fn remove_left_files(index: &Path, budget: &mut Budget) {
    let Some(name) = index.file_name() else {
        return;
    };
    let prefix = temporary_prefix(name);
    let entries = fs::read_dir(folder_of(index));
    #[cfg(test)]
    budget.deadline.clock.advance(tests::SCAN_TIME.take());
    for entry in entries.into_iter().flatten().flatten() {
        if is_left_file(&entry, &prefix, budget) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `entry` has the name of a temporary index and no other content than a part of an index
/// from its start. Another program can use such a name for its own file.
fn is_left_file(entry: &DirEntry, prefix: &OsStr, budget: &mut Budget) -> bool {
    let has_name = entry
        .file_name()
        .as_encoded_bytes()
        .strip_prefix(prefix.as_encoded_bytes())
        .is_some_and(|id| !id.is_empty() && id.iter().all(u8::is_ascii_digit));
    // A link is no file of a build, also when it leads to an index.
    has_name
        && entry.file_type().is_ok_and(|kind| kind.is_file())
        && regular_file::open(&entry.path())
            .map_err(ReadError::from)
            .and_then(|file| {
                bounded::read_capped(file.take(HEADER_BYTES as u64), HEADER_BYTES, budget)
            })
            .is_ok_and(|header| Header::is_begun(&header))
}

/// The path or the name of a temporary index without the ID of its process.
fn temporary_prefix(index: &OsStr) -> OsString {
    let mut prefix = index.to_owned();
    prefix.push(".");
    prefix
}

/// Makes the index of the staff record `text`.
pub(super) fn build(text: &[u8], modified_ns: u64) -> Result<Vec<u8>, BuildError> {
    // A record of another form can also have other rows, so this check comes first.
    let form: RecordForm = serde_json::from_slice(text).map_err(BuildError::Record)?;
    if !form.schema.is_null() && form.schema != STAFF_SCHEMA {
        return Err(BuildError::Schema(form.schema));
    }
    let record: StaffRecord<'_> = serde_json::from_slice(text).map_err(BuildError::Record)?;
    let mut keys = BTreeMap::<IndexKey, Vec<_>>::new();
    for (number, raw) in (1..).zip(record.rows) {
        let row = format::parse_row(raw.get().as_bytes())
            .map_err(|error| BuildError::Row { number, error })?;
        // `raw` borrows from `text`, so the distance of the addresses is the offset.
        let offset = raw.get().as_ptr().addr() - text.as_ptr().addr();
        let range = ByteRange::from((offset as u64, raw.get().len() as u64));
        for key in IndexKey::of_row(&row) {
            // Rows of one family must not hide the member of a conversation of the other family.
            let family = match key {
                IndexKey::Session(_) => row.family().ok(),
                IndexKey::Name(_) | IndexKey::Id(_) | IndexKey::Duty(_) => None,
            };
            let rows = keys.entry(key).or_default();
            let kept = rows.iter().filter(|(kept, _)| *kept == family).count();
            if kept < ROWS_PER_KEY {
                rows.push((family, range));
            }
        }
    }
    let entries: Vec<_> = keys
        .into_iter()
        .map(|(key, rows)| Entry {
            key,
            rows: rows.into_iter().map(|(_, range)| range).collect(),
        })
        .collect();
    let blocks = split(&entries)?;

    let version = RecordVersion {
        bytes: text.len() as u64,
        modified_ns,
    };
    let header = Header::new(version, blocks.iter().map(Vec::len));
    let mut index = serde_json::to_vec(&header)?;
    index.resize(HEADER_BYTES, b' ');
    index.extend(blocks.into_iter().flatten());
    Ok(index)
}

/// Writes the entries to blocks. The number of blocks doubles while a block is above
/// `SPLIT_BYTES`, up to `MOST_BLOCKS`.
fn split(entries: &[Entry]) -> Result<Vec<Vec<u8>>, BuildError> {
    let mut count = FEWEST_BLOCKS;
    loop {
        let mut blocks = vec![Vec::new(); count];
        for entry in entries {
            let block = &mut blocks[entry.key.block(count)];
            serde_json::to_writer(&mut *block, entry)?;
            block.push(b'\n');
        }
        let largest = blocks.iter().map(Vec::len).max().unwrap_or_default();
        if largest > SPLIT_BYTES && count < MOST_BLOCKS {
            count *= 2;
        } else if largest > BLOCK_BYTES {
            return Err(BuildError::BlockTooLarge);
        } else {
            return Ok(blocks);
        }
    }
}

fn unreadable(path: &Path, error: ReadError) -> IndexError {
    match error {
        ReadError::TooLarge => IndexError::RecordTooLarge(path.to_owned()),
        error => IndexError::Read {
            path: path.to_owned(),
            error,
        },
    }
}

fn unwritable(path: &Path, error: Error) -> IndexError {
    IndexError::Write {
        path: path.to_owned(),
        error,
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashSet;
    use std::fs;
    use std::fs::File;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;
    use std::time::UNIX_EPOCH;

    use serde_json::Deserializer;
    use serde_json::json;
    use tempfile::TempDir;

    use super::BLOCK_BYTES;
    use super::BUILD_TRIES;
    use super::Budget;
    use super::BuildError;
    use super::Entry;
    use super::FEWEST_BLOCKS;
    use super::HEADER_BYTES;
    use super::IndexError;
    use super::IndexKey;
    use super::JsonError;
    use super::RECORD_BYTES;
    use super::ROWS_PER_KEY;
    use super::RecordVersion;
    use super::SPLIT_BYTES;
    use super::STAFF_SCHEMA;
    use super::build;
    use super::current_version;
    use super::format;
    use super::process;
    use super::read_record;
    use super::replace_index;
    use super::split;
    use super::write_index;
    use crate::bounded::ReadError;
    use crate::budget::ReadAllowance;
    use crate::budget::tests;
    use crate::routing::constants::HEADER_START;
    use crate::routing::constants::INDEX_FILE;
    use crate::routing::constants::ROW_BYTES;
    use crate::routing::staff_index::fixture;
    use crate::routing::staff_index::fixture::MODIFIED;
    use crate::routing::staff_index::fixture::RECORD;
    use crate::shared_fixture;

    const STAFF_FILE: &str = "staff.json";

    #[test]
    fn each_key_gives_its_rows() {
        let one = "s00000000001";
        let two = "s00000000002";
        let index = build(RECORD.as_bytes(), MODIFIED).unwrap();
        for (key, ids) in [
            (IndexKey::Name("éa".to_owned()), &[one][..]),
            (IndexKey::Name("old".to_owned()), &[one, two]),
            (IndexKey::Id(two.to_owned()), &[two]),
            (IndexKey::Session("c-1".to_owned()), &[one]),
            (IndexKey::Session(String::new()), &[]),
            (IndexKey::Duty("old".to_owned()), &[one]),
            (IndexKey::Name(one.to_owned()), &[]),
        ] {
            let rows = fixture::found(&index, RECORD, &key);
            assert!(rows.iter().all(|row| key.finds(row)));
            let found: Vec<_> = rows.iter().map(|row| row.id.to_string()).collect();
            assert_eq!(found, ids, "{key:?}");
        }
    }

    #[test]
    fn a_key_of_many_rows_gives_the_first_rows() {
        let rows: Vec<_> = (0..20)
            .map(|number| format!(r#"{{"id":"s{number:011}","kind":"worker","name":"impl"}}"#))
            .collect();
        let record = format!(r#"{{"rows":[{}]}}"#, rows.join(","));
        let index = build(record.as_bytes(), MODIFIED).unwrap();
        let rows = fixture::found(&index, &record, &IndexKey::Name("impl".to_owned()));
        assert_eq!(rows.len(), ROWS_PER_KEY);
        assert_eq!(rows[1].id.to_string(), "s00000000001");
    }

    #[test]
    fn many_rows_of_one_family_do_not_hide_a_row_of_the_other() {
        let mut rows: Vec<_> = (0..=ROWS_PER_KEY)
            .map(|number| {
                json!({
                    "id": format!("s{number:011}"), "kind": "unit", "name": "one",
                    "current_session": "c-1", "family": "claude",
                })
            })
            .collect();
        rows.push(json!({
            "id": "s00000000099", "kind": "unit", "name": "two",
            "current_session": "c-1", "family": "codex",
        }));
        let record = json!({ "rows": rows }).to_string();
        let index = build(record.as_bytes(), MODIFIED).unwrap();
        let rows = fixture::found(&index, &record, &IndexKey::Session("c-1".to_owned()));
        assert_eq!(rows.len(), ROWS_PER_KEY + 1);
        assert_eq!(rows[ROWS_PER_KEY].id.to_string(), "s00000000099");
    }

    #[test]
    fn a_large_record_has_each_key_in_its_block() {
        // Two of the long names are in one of the `FEWEST_BLOCKS` blocks. Together they are above
        // `SPLIT_BYTES`, so the record needs few members.
        const LONG_NAMES: usize = FEWEST_BLOCKS + 1;
        const LONG_NAME_BYTES: usize = SPLIT_BYTES / 2;
        const MEMBERS: usize = 50;
        let rows: Vec<_> = (0..MEMBERS)
            .map(|number| {
                let bytes = if number < LONG_NAMES {
                    LONG_NAME_BYTES
                } else {
                    0
                };
                json!({
                    "id": format!("s{number:011}"),
                    "kind": "session",
                    "name": format!("member-{number}{}", "a".repeat(bytes)),
                    "current_session": format!("00000000-0000-4000-8000-{number:012}"),
                })
            })
            .collect();
        let record = json!({ "rows": rows }).to_string();
        let index = build(record.as_bytes(), MODIFIED).unwrap();
        let blocks = fixture::header(&index, &record).blocks;
        assert!(blocks.len() > FEWEST_BLOCKS);

        let mut keys = HashSet::new();
        for (number, range) in blocks.iter().enumerate() {
            assert!(range.length <= SPLIT_BYTES as u64, "{range:?}");
            let block = fixture::part(&index, *range);
            for entry in Deserializer::from_slice(block).into_iter::<Entry>() {
                let entry = entry.unwrap();
                assert_eq!(entry.key.block(blocks.len()), number, "{entry:?}");
                assert_eq!(entry.rows.len(), 1, "{entry:?}");
                let row = fixture::part(record.as_bytes(), entry.rows[0]);
                assert!(
                    entry.key.finds(&format::parse_row(row).unwrap()),
                    "{entry:?}"
                );
                assert!(keys.insert(serde_json::to_string(&entry.key).unwrap()));
            }
        }
        assert_eq!(keys.len(), 3 * MEMBERS);
    }

    #[test]
    fn a_block_above_the_limit_stops_the_build() {
        let blocks = |length| {
            split(&[Entry {
                key:  IndexKey::Name("a".repeat(length)),
                rows: Vec::new(),
            }])
        };
        assert!(blocks(BLOCK_BYTES - 100).is_ok());
        assert!(matches!(
            blocks(BLOCK_BYTES),
            Err(BuildError::BlockTooLarge)
        ));
    }

    #[test]
    fn a_record_of_an_unknown_schema_is_refused() {
        for schema in [json!(STAFF_SCHEMA), json!(null)] {
            let record = format!(r#"{{"schema":{schema},"rows":[]}}"#);
            assert!(build(record.as_bytes(), MODIFIED).is_ok(), "{schema}");
        }
        // The rows of an unknown form can also be different.
        for (schema, rows) in [("3", "[]"), ("3", "{}"), (r#""2""#, "[]")] {
            let record = format!(r#"{{"schema":{schema},"rows":{rows}}}"#);
            assert_eq!(
                build(record.as_bytes(), MODIFIED).unwrap_err().to_string(),
                format!(
                    "the staff record has the `schema` {schema}, and the known one is \
                     {STAFF_SCHEMA}"
                )
            );
        }
    }

    #[test]
    fn a_row_that_cannot_be_read_stops_the_build() {
        let record = RECORD.replace("s00000000002", "../staff");
        assert!(matches!(
            build(record.as_bytes(), MODIFIED),
            Err(BuildError::Row { number: 2, .. })
        ));
        assert!(matches!(build(b"{}", MODIFIED), Err(BuildError::Record(_))));
        let long = RECORD.replace("Éa", &"a".repeat(ROW_BYTES));
        assert!(matches!(
            build(long.as_bytes(), MODIFIED),
            Err(BuildError::Row {
                number: 1,
                error:  JsonError::TooLarge,
            })
        ));
    }

    /// A staff record of `members` rows, so each number gives another length.
    fn record(members: usize) -> String {
        let rows: Vec<_> = (0..members)
            .map(|number| format!(r#"{{"id":"s{number:011}","kind":"unit","name":"n{number}"}}"#))
            .collect();
        format!(r#"{{"rows":[{}]}}"#, rows.join(","))
    }

    fn change(staff: &Path, members: usize) {
        shared_fixture::replace_file(staff, &record(members));
    }

    /// A folder with a staff record of one member.
    struct Fixture {
        folder: TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let folder = TempDir::new().unwrap();
            fs::write(folder.path().join(STAFF_FILE), record(1)).unwrap();
            Self { folder }
        }

        fn staff(&self) -> PathBuf { self.folder.path().join(STAFF_FILE) }

        fn index(&self) -> PathBuf { self.folder.path().join(INDEX_FILE) }

        /// A path with the name of the index and `end`.
        fn beside(&self, end: &str) -> PathBuf {
            self.folder.path().join(format!("{INDEX_FILE}.{end}"))
        }

        fn replace(
            &self,
            read: impl FnMut(&Path, &mut Budget) -> Result<(Vec<u8>, RecordVersion), ReadError>,
        ) -> Result<(), IndexError> {
            replace_index(&self.staff(), &self.index(), &mut tests::ample(), read)
        }

        /// The index of the record that is now in the folder.
        fn expected(&self) -> Vec<u8> {
            let version = current_version(&self.staff()).unwrap();
            build(&fs::read(self.staff()).unwrap(), version.modified_ns).unwrap()
        }

        fn files(&self) -> usize { fs::read_dir(self.folder.path()).unwrap().count() }
    }

    #[test]
    fn a_record_that_changes_during_a_build_gets_its_own_index() {
        // The second change leaves the length as it is.
        let changes: [fn(&Path); 2] = [
            |path| change(path, 2),
            |path| {
                let record = File::options().write(true).open(path).unwrap();
                record
                    .set_modified(UNIX_EPOCH + Duration::from_secs(1))
                    .unwrap();
            },
        ];
        for change in changes {
            let fixture = Fixture::new();
            let mut reads = 0;
            fixture
                .replace(|path, budget| {
                    let old = read_record(path, budget);
                    reads += 1;
                    if reads == 1 {
                        change(path);
                    }
                    old
                })
                .unwrap();
            assert_eq!(reads, 2);
            assert_eq!(fs::read(fixture.index()).unwrap(), fixture.expected());
            assert_eq!(fixture.files(), 2);
        }
    }

    #[test]
    fn a_text_that_is_no_record_gets_another_try_only_after_a_change() {
        let fixture = Fixture::new();
        let mut reads = 0;
        fixture
            .replace(|path, budget| {
                reads += 1;
                if reads == 1 {
                    shared_fixture::replace_file(path, "{");
                    let damaged = read_record(path, budget);
                    change(path, 2);
                    return damaged;
                }
                read_record(path, budget)
            })
            .unwrap();
        assert_eq!(reads, 2);
        assert_eq!(fs::read(fixture.index()).unwrap(), fixture.expected());

        shared_fixture::replace_file(&fixture.staff(), "{");
        let mut reads = 0;
        let result = fixture.replace(|path, budget| {
            reads += 1;
            read_record(path, budget)
        });
        assert!(matches!(
            result,
            Err(IndexError::Build(BuildError::Record(_)))
        ));
        assert_eq!(reads, 1);
    }

    #[test]
    fn an_unknown_schema_keeps_the_old_index() {
        let fixture = Fixture::new();
        fixture.replace(read_record).unwrap();
        let old = fs::read(fixture.index()).unwrap();
        shared_fixture::replace_file(&fixture.staff(), r#"{"schema":3,"rows":[]}"#);
        assert_eq!(
            fixture.replace(read_record).unwrap_err().to_string(),
            format!("the staff record has the `schema` 3, and the known one is {STAFF_SCHEMA}")
        );
        assert_eq!(fs::read(fixture.index()).unwrap(), old);
        assert_eq!(fixture.files(), 2);
    }

    #[test]
    fn a_record_that_changes_during_each_try_keeps_the_old_index() {
        let fixture = Fixture::new();
        fs::write(fixture.index(), "old").unwrap();
        let mut reads = 0;
        let result = fixture.replace(|path, budget| {
            let old = read_record(path, budget);
            reads += 1;
            change(path, reads + 1);
            old
        });
        assert!(matches!(result, Err(IndexError::Changed(_))));
        assert_eq!(reads, BUILD_TRIES);
        assert_eq!(fs::read_to_string(fixture.index()).unwrap(), "old");
        assert_eq!(fixture.files(), 2);
    }

    #[test]
    fn the_last_check_of_the_record_waits_for_the_other_build() {
        let fixture = Fixture::new();
        let other_build = File::open(fixture.folder.path()).unwrap();
        other_build.lock().unwrap();
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            let build = scope.spawn(|| {
                fixture.replace(|path, budget| {
                    let record = read_record(path, budget);
                    sender.send(()).unwrap();
                    record
                })
            });
            receiver.recv().unwrap();
            // The other build installs the index of a newer record before it releases the lock.
            change(&fixture.staff(), 2);
            fs::write(fixture.index(), fixture.expected()).unwrap();
            other_build.unlock().unwrap();
            build.join().unwrap().unwrap();
        });
        // The build read the old record, so it needed the second read.
        assert!(receiver.try_recv().is_ok());
        assert_eq!(fs::read(fixture.index()).unwrap(), fixture.expected());
    }

    #[test]
    fn a_build_stops_at_its_deadline() {
        let fixture = Fixture::new();
        fs::write(fixture.index(), "old").unwrap();
        let other_build = File::open(fixture.folder.path()).unwrap();
        other_build.lock().unwrap();
        // The other build created its file and wrote nothing yet.
        let other_file = fixture.beside("1");
        fs::write(&other_file, "").unwrap();
        // The first deadline passed, and the second one passes while the other build has the lock.
        for limit in [0, 80] {
            let mut budget = tests::ample();
            budget.deadline = tests::controlled(Duration::from_millis(limit));
            let deadline = budget.deadline;
            let mut build = || write_index(&fixture.staff(), &fixture.index(), &mut budget);
            let result = if limit == 0 {
                build()
            } else {
                tests::after_wait(deadline, Duration::from_millis(limit), build)
            };
            assert!(matches!(
                result,
                Err(IndexError::Deadline(_)
                    | IndexError::Read {
                        error: ReadError::Deadline(_),
                        ..
                    })
            ));
            assert_eq!(fs::read_to_string(fixture.index()).unwrap(), "old");
            assert!(other_file.exists());
        }
        assert_eq!(fixture.files(), 3);
    }

    thread_local! {
        pub(super) static SCAN_TIME: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    }

    #[test]
    fn a_slow_folder_scan_leaves_no_time_to_write_the_index() {
        let fixture = Fixture::new();
        fs::write(fixture.index(), "old").unwrap();
        // A write attempt here gives a write error before the check after the write.
        let temporary = fixture.beside(&process::id().to_string());
        fs::create_dir(&temporary).unwrap();
        let limit = Duration::from_secs(1);
        let mut budget = tests::ample();
        budget.deadline = tests::controlled(limit);
        SCAN_TIME.set(limit);
        let result = write_index(&fixture.staff(), &fixture.index(), &mut budget);
        assert!(matches!(result, Err(IndexError::Deadline(_))), "{result:?}");
        assert_eq!(fs::read_to_string(fixture.index()).unwrap(), "old");
        assert!(temporary.is_dir());
        assert_eq!(fixture.files(), 3);
    }

    #[test]
    fn a_build_debits_its_bytes() {
        let fixture = Fixture::new();
        let bytes = record(1).len() as u64;
        let mut budget = tests::ample();
        budget.reads = ReadAllowance::new(bytes + 1);
        write_index(&fixture.staff(), &fixture.index(), &mut budget).unwrap();
        assert_eq!((budget.reads.remaining(), budget.reads.used()), (1, bytes));
    }

    #[test]
    fn a_record_above_the_allowance_debits_nothing_and_keeps_the_old_index() {
        let fixture = Fixture::new();
        fs::write(fixture.index(), "old").unwrap();
        let bytes = record(1).len() as u64;
        let mut budget = tests::ample();
        budget.reads = ReadAllowance::new(bytes);
        assert!(matches!(
            write_index(&fixture.staff(), &fixture.index(), &mut budget),
            Err(IndexError::Read {
                error: ReadError::Allowance(_),
                ..
            })
        ));
        assert_eq!((budget.reads.remaining(), budget.reads.used()), (bytes, 0));
        assert_eq!(fs::read_to_string(fixture.index()).unwrap(), "old");
        assert_eq!(fixture.files(), 2);
    }

    #[test]
    fn a_record_above_the_limit_is_refused() {
        let fixture = Fixture::new();
        // The file has a length and no data on the disk.
        let staff = File::options().write(true).open(fixture.staff()).unwrap();
        staff.set_len(RECORD_BYTES as u64 + 1).unwrap();
        assert_eq!(
            fixture.replace(read_record).unwrap_err().to_string(),
            format!(
                "`{}` has more than {RECORD_BYTES} bytes",
                fixture.staff().display()
            )
        );
    }

    #[test]
    fn a_build_removes_only_the_files_of_builds_that_stopped() {
        let fixture = Fixture::new();
        let index = fixture.expected();
        let stopped = [
            ("1", index.as_slice()),
            ("2", &index[..HEADER_BYTES / 2]),
            ("3", &index[..HEADER_START.len() / 2]),
            ("4", &b""[..]),
        ];
        let other = [("5", &b"text"[..]), ("old", index.as_slice())];
        for (end, bytes) in stopped.into_iter().chain(other) {
            fs::write(fixture.beside(end), bytes).unwrap();
        }
        fs::create_dir(fixture.beside("6")).unwrap();
        fixture.replace(read_record).unwrap();
        for (end, _) in stopped {
            assert!(!fixture.beside(end).exists(), "{end}");
        }
        for end in ["5", "6", "old"] {
            assert!(fixture.beside(end).exists(), "{end}");
        }
        assert_eq!(fs::read(fixture.index()).unwrap(), index);
        assert_eq!(fixture.files(), 5);
    }

    #[test]
    fn a_build_never_writes_to_the_file_of_another_program() {
        let fixture = Fixture::new();
        let foreign = fixture.beside(&process::id().to_string());
        fs::write(&foreign, "text").unwrap();
        assert!(matches!(
            fixture.replace(read_record),
            Err(IndexError::Write { path, .. }) if path == foreign
        ));
        assert_eq!(fs::read_to_string(foreign).unwrap(), "text");
        assert_eq!(fixture.files(), 2);
    }
}
