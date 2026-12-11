//! Stores the inode records without names.

use std::collections::hash_map::Entry;
use std::mem;

use rustc_hash::FxHashMap;

use super::DirectoryId;
use super::IndexLookup;
use super::TrackedFolderId;
use crate::file_handle::InodeIdentity;

// This count fits the /build index in smaller hash tables with room for growth.
const SHARDS: u32 = 83;
const LOW_BITS: u64 = (1 << u32::BITS) - 1;

/// The meaning of the directory field in one inode record.
#[derive(Clone, Copy)]
pub(super) enum Location {
    Directory(DirectoryId),
    FileIn(DirectoryId),
}

#[derive(Clone, Copy, Debug)]
struct PackedLocation(u32);

impl PackedLocation {
    const fn new(location: Location) -> Self {
        match location {
            Location::Directory(id) => Self(id.slot() | DirectoryId::LIMIT),
            Location::FileIn(id) => Self(id.slot()),
        }
    }

    const fn decode(self) -> Location {
        if self.0 & DirectoryId::LIMIT == 0 {
            Location::FileIn(DirectoryId::from_slot(self.0))
        } else {
            Location::Directory(DirectoryId::from_slot(self.0 & !DirectoryId::LIMIT))
        }
    }
}

pub(super) enum Inserted {
    New,
    Replaced(InodeIdentity, InodeRecord, u64),
}

/// The blocks and owner of one inode. Large allocations use a separate table.
#[derive(Clone, Copy, Debug)]
pub(super) struct InodeRecord {
    generation:         u32,
    blocks:             u32,
    pub(super) tracked: TrackedFolderId,
    location:           PackedLocation,
}

impl InodeRecord {
    pub(super) const fn location(self) -> Location { self.location.decode() }
}

const _: () = assert!(mem::size_of::<InodeRecord>() <= 16);

#[derive(Default)]
pub(super) struct Inodes {
    // Each map grows separately. A shard key fits in 32 bits on ext4.
    shards: FxHashMap<u64, FxHashMap<u32, InodeRecord>>,
    large:  FxHashMap<InodeIdentity, u64>,
}

impl Inodes {
    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        let maps = super::map_bytes(&self.shards);
        let records: usize = self.shards.values().map(super::map_bytes).sum();
        let large = super::map_bytes(&self.large);
        println!(
            "inode_shards_bytes={records} shard_table_bytes={maps} large_allocations_bytes={large}"
        );
    }

    pub(super) fn clear(&mut self) {
        for entries in self.shards.values_mut() {
            entries.clear();
        }
        self.large.clear();
    }

    fn key(number: u64) -> (u64, u32) {
        let high = number & !LOW_BITS;
        let [first, second, third, fourth, ..] = number.to_le_bytes();
        let low = u32::from_le_bytes([first, second, third, fourth]);
        (high | u64::from(low % SHARDS), low / SHARDS)
    }

    fn inode_number(shard: u64, key: u32) -> u64 {
        let low = u64::from(key) * u64::from(SHARDS) + (shard & LOW_BITS);
        (shard & !LOW_BITS) | low
    }

    pub(super) fn insert(
        &mut self,
        inode: InodeIdentity,
        blocks: u64,
        tracked: TrackedFolderId,
        location: Location,
    ) -> Inserted {
        let (shard, key) = Self::key(inode.number);
        let compact = u32::try_from(blocks).unwrap_or(u32::MAX);
        let old = self
            .shards
            .entry(shard)
            .or_default()
            .insert(
                key,
                InodeRecord {
                    generation: inode.generation,
                    blocks: compact,
                    tracked,
                    location: PackedLocation::new(location),
                },
            )
            .map_or(Inserted::New, |record| {
                let id = InodeIdentity {
                    generation: record.generation,
                    ..inode
                };
                let blocks = self
                    .large
                    .remove(&id)
                    .unwrap_or_else(|| u64::from(record.blocks));
                Inserted::Replaced(id, record, blocks)
            });
        if blocks > u64::from(u32::MAX) {
            self.large.insert(inode, blocks);
        }
        old
    }

    pub(super) fn lookup(&self, inode: InodeIdentity) -> IndexLookup<InodeRecord> {
        let (shard, key) = Self::key(inode.number);
        match self
            .shards
            .get(&shard)
            .and_then(|entries| entries.get(&key))
        {
            Some(record) if record.generation == inode.generation => IndexLookup::Found(*record),
            Some(_) => IndexLookup::Stale,
            None => IndexLookup::Outside,
        }
    }

    pub(super) fn remove(&mut self, inode: InodeIdentity) -> IndexLookup<(InodeRecord, u64)> {
        let (shard, key) = Self::key(inode.number);
        let Some(entries) = self.shards.get_mut(&shard) else {
            return IndexLookup::Outside;
        };
        let Entry::Occupied(entry) = entries.entry(key) else {
            return IndexLookup::Outside;
        };
        if entry.get().generation != inode.generation {
            return IndexLookup::Stale;
        }
        let record = entry.remove();
        let blocks = self
            .large
            .remove(&inode)
            .unwrap_or_else(|| u64::from(record.blocks));
        IndexLookup::Found((record, blocks))
    }

    pub(super) fn blocks(&self, inode: InodeIdentity, record: InodeRecord) -> u64 {
        self.large
            .get(&inode)
            .copied()
            .unwrap_or_else(|| u64::from(record.blocks))
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (InodeIdentity, InodeRecord)> + '_ {
        self.shards.iter().flat_map(|(&shard, entries)| {
            entries.iter().map(move |(&key, &record)| {
                let number = Self::inode_number(shard, key);
                (
                    InodeIdentity {
                        number,
                        generation: record.generation,
                    },
                    record,
                )
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::IndexLookup;
    use super::InodeIdentity;
    use super::Inodes;
    use super::Inserted;
    use super::LOW_BITS;
    use super::Location;
    use super::SHARDS;
    use crate::index::DirectoryId;
    use crate::index::FileIndex;
    use crate::index::TrackedParent;

    #[test]
    fn shard_keys_keep_the_high_and_low_inode_bits() {
        let last_lane = u64::from(SHARDS) - 1;
        for number in [
            0,
            last_lane,
            last_lane + 1,
            LOW_BITS,
            LOW_BITS + 1,
            u64::MAX,
        ] {
            let (shard, key) = Inodes::key(number);
            assert_eq!(Inodes::inode_number(shard, key), number);
        }
    }

    #[test]
    fn a_replaced_inode_is_stale_and_cannot_remove_the_new_record() -> anyhow::Result<()> {
        let mut records = Inodes::default();
        let tracked = FileIndex::default().track(TrackedParent::Root)?;
        let location = Location::FileIn(DirectoryId::ROOT);
        let first = InodeIdentity {
            number:     1,
            generation: 1,
        };
        let second = InodeIdentity {
            generation: 2,
            ..first
        };
        let large = u64::from(u32::MAX) + 1;
        assert!(matches!(
            records.insert(first, large, tracked, location),
            Inserted::New
        ));
        assert!(matches!(records.insert(second, 2, tracked, location),
            Inserted::Replaced(inode, _, blocks) if inode == first && blocks == large));
        assert!(matches!(records.remove(first), IndexLookup::Stale));
        assert!(matches!(records.remove(second), IndexLookup::Found((_, 2))));
        assert!(matches!(records.remove(second), IndexLookup::Outside));
        Ok(())
    }
}
