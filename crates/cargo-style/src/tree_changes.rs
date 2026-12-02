//! List the paths that differ between two commits from the object database, as
//! `git diff --no-renames --name-only` lists them.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;

use gix::ObjectId;
use gix::Repository;
use gix::objs::tree::EntryKind;

/// The changed paths, or `Unproved` when only `git diff` can answer: a missing or non-commit
/// object, an abbreviated id, a path that is not UTF-8 or a changed submodule entry, which
/// `diff.ignoreSubmodules` can hide.
pub(crate) enum TreeChanges {
    Listed(HashSet<String>),
    Unproved,
}

/// The object database cannot prove the answer; `git diff` decides.
struct Unproved;

/// One entry of a tree: its mode and object.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Entry {
    mode:   u16,
    kind:   EntryKind,
    object: ObjectId,
}

/// Every path that differs between the trees of commits `read` and `tip`.
pub(crate) fn changed_paths(repository: &Repository, read: &str, tip: &str) -> TreeChanges {
    let mut paths = HashSet::new();
    let listed = commit_tree(repository, read)
        .zip(commit_tree(repository, tip))
        .ok_or(Unproved)
        .and_then(|(read, tip)| compare(repository, "", read, tip, &mut paths));
    match listed {
        Ok(()) => TreeChanges::Listed(paths),
        Err(Unproved) => TreeChanges::Unproved,
    }
}

fn commit_tree(repository: &Repository, commit: &str) -> Option<ObjectId> {
    let id = ObjectId::from_hex(commit.as_bytes()).ok()?;
    repository
        .find_commit(id)
        .ok()?
        .tree_id()
        .ok()
        .map(gix::Id::detach)
}

fn entries(repository: &Repository, tree: ObjectId) -> Result<BTreeMap<String, Entry>, Unproved> {
    let tree = repository.find_tree(tree).map_err(|_| Unproved)?;
    let decoded = tree.decode().map_err(|_| Unproved)?;
    decoded
        .entries
        .iter()
        .map(|entry| {
            let name = String::from_utf8(entry.filename.to_vec()).map_err(|_| Unproved)?;
            Ok((
                name,
                Entry {
                    mode:   entry.mode.value(),
                    kind:   entry.mode.kind(),
                    object: entry.oid.to_owned(),
                },
            ))
        })
        .collect()
}

fn compare(
    repository: &Repository,
    prefix: &str,
    read: ObjectId,
    tip: ObjectId,
    paths: &mut HashSet<String>,
) -> Result<(), Unproved> {
    if read == tip {
        return Ok(());
    }
    let old = entries(repository, read)?;
    let new = entries(repository, tip)?;
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    for name in names {
        let (old, new) = (old.get(name).copied(), new.get(name).copied());
        if old == new {
            continue;
        }
        let path = format!("{prefix}{name}");
        match (old, new) {
            (Some(old), Some(new))
                if old.kind == EntryKind::Tree && new.kind == EntryKind::Tree =>
            {
                compare(
                    repository,
                    &format!("{path}/"),
                    old.object,
                    new.object,
                    paths,
                )?;
            },
            _ => {
                for side in [old, new].into_iter().flatten() {
                    add(repository, &path, side, paths)?;
                }
            },
        }
    }
    Ok(())
}

/// Add the file at `path`, or every file under it when it is a tree on one side only.
fn add(
    repository: &Repository,
    path: &str,
    entry: Entry,
    paths: &mut HashSet<String>,
) -> Result<(), Unproved> {
    match entry.kind {
        EntryKind::Tree => {
            for (name, child) in entries(repository, entry.object)? {
                add(repository, &format!("{path}/{name}"), child, paths)?;
            }
        },
        EntryKind::Commit => return Err(Unproved),
        EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link => {
            let _ = paths.insert(path.to_owned());
        },
    }
    Ok(())
}
