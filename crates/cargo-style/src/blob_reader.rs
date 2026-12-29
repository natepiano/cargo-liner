//! Finds the Rust blobs of commits and reads their facts on every CPU.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::env;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use gix::Blob;
use gix::ObjectId;
use gix::Repository;
use gix::ThreadSafeRepository;
use gix::odb::pack::index;
use gix::odb::pack::multi_index;
use gix::odb::store::structure::IndexState;
use gix::odb::store::structure::Record;
use gix::traverse::tree::Recorder;
use rayon::prelude::*;

use crate::cache_constants::PARSE_COUNT_ENV;
use crate::constants::BLOB_BATCH_SIZE;
use crate::error::ReaderError;
use crate::fact_store::FactCache;
use crate::facts::BlobSource;
use crate::facts::FactReading;
use crate::git_objects;
use crate::git_objects::ReplacementRefs;
use crate::history_reader::HistoryReader;
use crate::module_sites::ModuleSitesQuery;
use crate::request::FactKind;
use crate::request::NameWordClass;
use crate::stage_times::Stage;
use crate::stage_times::during;
use crate::tree_inventory::TreeInventory;

/// One repository, shared by the reader threads.
pub(crate) struct BlobReader {
    path:         PathBuf,
    repository:   ThreadSafeRepository,
    replacements: ReplacementRefs,
}

impl BlobReader {
    pub(crate) fn open(path: &Path) -> Result<Self, ReaderError> {
        let (repository, replacements) = during!(Stage::Git, || {
            let repository = gix::open(path).map_err(|source| ReaderError::Open {
                path: path.to_owned(),
                source,
            })?;
            let replacements = ReplacementRefs::read(&repository);
            Ok::<_, ReaderError>((repository.into_sync(), replacements))
        })?;
        Ok(Self {
            path: path.to_owned(),
            repository,
            replacements,
        })
    }

    pub(crate) fn has_git_overrides() -> bool {
        [
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
            "GIT_OBJECT_DIRECTORY",
        ]
        .iter()
        .any(|name| env::var_os(name).is_some())
    }

    /// The blob proof already opened this commit. Leave symbolic and indirect names to Git.
    pub(crate) fn branch_at_checkpoint(&self, branch: &str, commit: &str) -> bool {
        if !branch.starts_with("refs/heads/")
            || !self.has_stable_objects()
            || Self::has_git_overrides()
        {
            return false;
        }
        let repo = self.repository.to_thread_local();
        let Ok(reference) = repo.find_reference(branch) else {
            return false;
        };
        reference.name().as_bstr() == branch.as_bytes()
            && reference.try_id().is_some_and(|id| id == commit)
    }

    // Check all path encodings once for the whole batch, as raw_file does.
    pub(crate) fn checkpoint_blobs<'a>(
        &self,
        commit: &str,
        paths: &BTreeSet<&'a str>,
    ) -> Option<BTreeMap<&'a str, Vec<u8>>> {
        if !self.has_stable_objects() || commit.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return None;
        }
        let repo = self.repository.to_thread_local();
        let id = ObjectId::from_hex(commit.as_bytes()).ok()?;
        if id.kind() != repo.object_hash() {
            return None;
        }
        let tree = repo.find_commit(id).ok()?.tree().ok()?;
        let mut recorder = Recorder::default();
        tree.traverse().breadthfirst(&mut recorder).ok()?;
        let mut blobs = BTreeMap::new();
        for entry in recorder.records {
            let path = std::str::from_utf8(&entry.filepath).ok()?;
            if entry.mode.is_blob()
                && let Some(&key) = paths.get(path)
            {
                blobs.insert(key, repo.find_blob(entry.oid).ok()?.detach().data);
            }
        }
        Some(blobs)
    }

    /// Read each tree once, including directories, links, and submodules.
    pub(crate) fn inventories(
        &self,
        commits: &[String],
    ) -> Result<Vec<TreeInventory>, ReaderError> {
        commits
            .iter()
            .map(|commit| self.inventory(commit))
            .collect()
    }

    pub(crate) fn inventory(&self, commit: &str) -> Result<TreeInventory, ReaderError> {
        during!(Stage::Git, || {
            if self.replacements.can_change_tree() {
                TreeInventory::read_git(&self.path, commit)
            } else {
                TreeInventory::read(&self.repository.to_thread_local(), commit)
            }
        })
    }

    pub(crate) fn existing_fact_cache(&self) -> FactCache {
        during!(Stage::Cache, || {
            FactCache::open_existing(self.repository.to_thread_local().common_dir())
        })
    }

    pub(crate) fn writable_fact_cache(&self) -> FactCache {
        during!(Stage::Cache, || {
            FactCache::open(self.repository.to_thread_local().common_dir())
        })
    }

    /// Whether object ids name their contents: no replacement ref can change a tree or blob.
    pub(crate) fn has_stable_objects(&self) -> bool { !self.replacements.can_change_tree() }

    /// Git must resolve names, tags and replacement refs.
    pub(crate) fn is_commit_id(&self, revision: &str) -> bool {
        let Ok(id) = ObjectId::from_hex(revision.as_bytes()) else {
            return false;
        };
        self.has_stable_objects()
            && !revision.bytes().any(|byte| byte.is_ascii_uppercase())
            && during!(Stage::Git, || {
                let repo = self.repository.to_thread_local();
                id.kind() == repo.object_hash() && repo.find_commit(id).is_ok()
            })
    }

    pub(crate) fn history_reader(&self) -> HistoryReader {
        HistoryReader::open(
            self.repository.to_thread_local(),
            self.replacements.can_change_tree(),
        )
    }

    /// Read the text of `blob` from the Git object database.
    pub(crate) fn source(&self, blob: &str) -> Result<BlobSource, ReaderError> {
        during!(Stage::Git, || {
            let (repository, id) = self.blob_lookup(blob)?;
            if self.replacements.can_change_blob(id) {
                return Ok(git_blob(&self.path, id)?
                    .as_deref()
                    .map_or(BlobSource::Missing, unparsed_source));
            }
            Ok(read_blob_object(&repository, id)?
                .map_or(BlobSource::Missing, |blob| unparsed_source(&blob.data)))
        })
    }

    pub(crate) fn raw_bytes(&self, blob: &str) -> Result<Option<Vec<u8>>, ReaderError> {
        during!(Stage::Git, || {
            let (repository, id) = self.blob_lookup(blob)?;
            if self.replacements.can_change_blob(id) {
                return git_blob(&self.path, id);
            }
            Ok(read_blob_object(&repository, id)?.map(|blob| blob.detach().data))
        })
    }

    fn blob_lookup(&self, blob: &str) -> Result<(Repository, ObjectId), ReaderError> {
        let id =
            ObjectId::from_hex(blob.as_bytes()).map_err(|source| ReaderError::QueryBlobId {
                blob: blob.to_owned(),
                source,
            })?;
        let mut repository = self.repository.to_thread_local();
        repository.objects.ignore_replacements = true;
        Ok((repository, id))
    }

    /// Write all facts and queries in bounded batches, including queried blobs outside the commits.
    pub(crate) fn write_request(
        &self,
        blobs: &[ObjectId],
        kinds: &[FactKind],
        queries: &[ModuleSitesQuery],
        word_class: NameWordClass,
        output: &mut impl Write,
    ) -> Result<(), ReaderError> {
        let mut grouped: BTreeMap<ObjectId, Vec<&ModuleSitesQuery>> = BTreeMap::new();
        for query in queries {
            let id = ObjectId::from_hex(query.blob.as_bytes()).map_err(|source| {
                ReaderError::QueryBlobId {
                    blob: query.blob.clone(),
                    source,
                }
            })?;
            grouped.entry(id).or_default().push(query);
        }
        let all: Vec<_> = blobs
            .iter()
            .copied()
            .chain(grouped.keys().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let requested: BTreeSet<_> = blobs.iter().copied().collect();
        if all.is_empty() {
            return Ok(());
        }
        let mut parsed = 0;
        for batch in all.chunks(BLOB_BATCH_SIZE) {
            let lines = batch
                .par_iter()
                .map_init(
                    || {
                        let mut repository = self.repository.to_thread_local();
                        repository.objects.ignore_replacements = true;
                        repository
                    },
                    |repository, blob| {
                        let kinds = if requested.contains(blob) { kinds } else { &[] };
                        let queries = grouped.get(blob).map_or(&[][..], Vec::as_slice);
                        read_and_render(repository, *blob, kinds, queries, word_class)
                    },
                )
                .collect::<Result<Vec<_>, _>>()?;
            for line in lines {
                parsed += line.parsed;
                output
                    .write_all(line.json.as_bytes())
                    .map_err(ReaderError::Write)?;
            }
        }
        report_parse_count(parsed);
        Ok(())
    }
}

/// The reply lines and parse count for one blob.
struct BlobOutput {
    json:   String,
    parsed: usize,
}

fn unparsed_source(bytes: &[u8]) -> BlobSource {
    during!(Stage::Facts, || match String::from_utf8_lossy(bytes) {
        Cow::Borrowed(text) => BlobSource::Utf8(text.to_owned()),
        Cow::Owned(text) => BlobSource::NotUtf8(text),
    })
}

fn git_blob(repo: &Path, blob: ObjectId) -> Result<Option<Vec<u8>>, ReaderError> {
    git_objects::blob(repo, blob).map_err(|source| ReaderError::Blob {
        blob,
        source: Box::new(source),
    })
}

fn read_and_render(
    repository: &Repository,
    blob: ObjectId,
    kinds: &[FactKind],
    queries: &[&ModuleSitesQuery],
    word_class: NameWordClass,
) -> Result<BlobOutput, ReaderError> {
    let reading = read_blob(repository, blob)?;
    Ok(BlobOutput {
        json:   reading
            .render(blob, kinds, queries, word_class)
            .map_err(|source| ReaderError::Serialize { blob, source })?,
        parsed: usize::from(!matches!(reading, FactReading::MissingBlob)),
    })
}

fn read_blob(repository: &Repository, blob: ObjectId) -> Result<FactReading, ReaderError> {
    let Some(object) = read_blob_object(repository, blob)? else {
        return Ok(FactReading::MissingBlob);
    };
    FactReading::parse(&object.data).map_err(|source| ReaderError::Serialize { blob, source })
}

fn read_blob_object(
    repository: &Repository,
    blob: ObjectId,
) -> Result<Option<Blob<'_>>, ReaderError> {
    let object = repository
        .try_find_object(blob)
        .map_err(|source| ReaderError::Blob {
            blob,
            source: Box::new(source),
        })?;
    let Some(object) = object else {
        check_unloaded_pack_indexes(repository, blob)?;
        return Ok(None);
    };
    object
        .try_into_blob()
        .map(Some)
        .map_err(|source| ReaderError::Blob {
            blob,
            source: Box::new(source),
        })
}

fn check_unloaded_pack_indexes(repository: &Repository, blob: ObjectId) -> Result<(), ReaderError> {
    // gix can skip an unreadable index and report a missing object.
    let store = repository.objects.store_ref();
    let metrics = store.metrics();
    if metrics.open_reachable_indices == metrics.known_reachable_indices {
        return Ok(());
    }

    let read_error = |source| ReaderError::Blob {
        blob,
        source: Box::new(source),
    };
    for record in store.structure().map_err(read_error)? {
        match record {
            Record::Index {
                path,
                state: IndexState::Unloaded,
            } => {
                let _ = index::File::at(path, repository.object_hash()).map_err(read_error)?;
            },
            Record::MultiIndex {
                path,
                state: IndexState::Unloaded,
            } => {
                let _ = multi_index::File::at(path, None).map_err(read_error)?;
            },
            _ => {},
        }
    }
    Ok(())
}

fn report_parse_count(parsed: usize) {
    if cfg!(debug_assertions) && env::var_os(PARSE_COUNT_ENV).is_some_and(|value| value == "1") {
        eprintln!("cargo-style: parsed {parsed} blobs");
    }
}
