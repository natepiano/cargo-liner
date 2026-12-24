//! Keeps the holders and charges of inodes that have several names.

use std::io;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use super::DirectoryId;
use super::FileIndex;
use super::IndexLookup;
use super::inodes::Location;
use crate::file_handle::FileHandle;
use crate::file_handle::IndexHandleFormat;
use crate::file_handle::InodeIdentity;
use crate::output::UnixSeconds;

struct LinkHolders {
    directories: FxHashSet<DirectoryId>,
    links:       u32,
    format:      IndexHandleFormat,
}

#[derive(Default)]
pub(super) struct Links {
    holders: FxHashMap<InodeIdentity, LinkHolders>,
}

impl Links {
    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        let holders = super::map_bytes(&self.holders);
        let directories: usize = self
            .holders
            .values()
            .map(|row| super::table_bytes::<DirectoryId>(row.directories.capacity()))
            .sum();
        println!(
            "link_holders={} link_table_bytes={holders} link_directory_sets_bytes={directories}",
            self.holders.len()
        );
    }

    pub(super) fn clear(&mut self) { self.holders.clear(); }

    pub(super) fn remove(&mut self, inode: InodeIdentity) { self.holders.remove(&inode); }

    pub(super) fn charges(&self) -> impl Iterator<Item = (InodeIdentity, IndexHandleFormat)> + '_ {
        self.holders.iter().map(|(&inode, row)| (inode, row.format))
    }

    pub(super) fn in_directories<'a>(
        &'a self,
        directories: &'a FxHashSet<DirectoryId>,
    ) -> impl Iterator<Item = InodeIdentity> + 'a {
        self.holders.iter().filter_map(move |(&inode, row)| {
            (!row.directories.is_disjoint(directories)).then_some(inode)
        })
    }
}

impl FileIndex {
    pub(crate) fn record_name(
        &mut self,
        handle: FileHandle,
        blocks: u64,
        links: u32,
        directory: DirectoryId,
        at: UnixSeconds,
    ) -> io::Result<()> {
        let inode = handle.inode()?;
        if links > 1 {
            let (_, format) = handle.index_parts()?;
            let previous = match self.parent(inode) {
                IndexLookup::Found(parent) => Some(parent),
                IndexLookup::Outside | IndexLookup::Stale => None,
            };
            let holders = self
                .links
                .holders
                .entry(inode)
                .or_insert_with(|| LinkHolders {
                    directories: previous.into_iter().collect(),
                    links,
                    format,
                });
            holders.directories.insert(directory);
            holders.links = links;
            let charge = previous.unwrap_or(directory);
            let tracked = self.directories.tracked(charge);
            self.set(inode, blocks, tracked, Location::FileIn(charge), at);
        } else {
            self.links.remove(inode);
            self.set(
                inode,
                blocks,
                self.directories.tracked(directory),
                Location::FileIn(directory),
                at,
            );
        }
        Ok(())
    }

    pub(crate) fn link_count(&self, inode: InodeIdentity) -> u32 {
        self.links.holders.get(&inode).map_or(1, |link| link.links)
    }

    pub(crate) fn holders(&self, inode: InodeIdentity) -> FxHashSet<DirectoryId> {
        if let Some(link) = self.links.holders.get(&inode) {
            return link.directories.clone();
        }
        match self.parent(inode) {
            IndexLookup::Found(parent) => std::iter::once(parent).collect(),
            IndexLookup::Outside | IndexLookup::Stale => FxHashSet::default(),
        }
    }

    pub(crate) fn reconcile_names(
        &mut self,
        handle: FileHandle,
        blocks: u64,
        links: u32,
        holders: FxHashSet<DirectoryId>,
        at: UnixSeconds,
    ) -> io::Result<()> {
        let inode = handle.inode()?;
        let charge = match self.parent(inode) {
            IndexLookup::Found(old) if holders.contains(&old) => Some(old),
            IndexLookup::Found(_) | IndexLookup::Stale | IndexLookup::Outside => {
                holders.iter().min().copied()
            },
        };
        let Some(charge) = charge else {
            self.remove(inode, at);
            return Ok(());
        };
        if links > 1 {
            let (_, format) = handle.index_parts()?;
            self.links.holders.insert(
                inode,
                LinkHolders {
                    directories: holders,
                    links,
                    format,
                },
            );
        } else {
            self.links.remove(inode);
        }
        let tracked = self.directories.tracked(charge);
        self.set(inode, blocks, tracked, Location::FileIn(charge), at);
        Ok(())
    }
}
