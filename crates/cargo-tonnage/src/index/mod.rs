//! Index storage by inode, directory and tracked-folder identity.

mod directories;
mod inodes;
mod links;
mod storage;
mod tracked;

#[cfg(test)]
use rustc_hash::FxHashMap;

pub(crate) use self::directories::DirectoryId;
pub(crate) use self::storage::FileIndex;
pub(crate) use self::tracked::IndexReadTime;
pub(crate) use self::tracked::TrackedFolderId;
pub(crate) use self::tracked::TrackedParent;

/// Estimate the data and control bytes of a hash table from its capacity.
#[cfg(test)]
pub(crate) fn map_bytes<K, V>(map: &FxHashMap<K, V>) -> usize {
    table_bytes::<(K, V)>(map.capacity())
}

#[cfg(test)]
pub(crate) const fn table_bytes<T>(capacity: usize) -> usize {
    // A large hash table can fill seven of every eight buckets.
    (capacity * 8).div_ceil(7) * (size_of::<T>() + 1)
}

/// The result of locating an event target or its parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexLookup<T> {
    Found(T),
    Stale,
    Outside,
}
