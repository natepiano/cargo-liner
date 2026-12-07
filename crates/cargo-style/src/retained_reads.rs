//! Bound the reads that a proof keeps for reuse.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::hash::Hash;

/// Keep recent reads under their size budget. An oversized read can occupy the cache alone.
pub(crate) struct RetainedReads<K, V> {
    reads:  HashMap<K, V>,
    order:  VecDeque<(K, usize)>,
    bytes:  usize,
    budget: usize,
}

impl<K: Clone + Eq + Hash, V> RetainedReads<K, V> {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            reads: HashMap::new(),
            order: VecDeque::new(),
            bytes: 0,
            budget,
        }
    }

    pub(crate) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        self.reads.get(key)
    }

    pub(crate) fn keep(&mut self, key: K, value: V, bytes: usize) -> &V {
        if self.reads.contains_key(&key) {
            return &self.reads[&key];
        }
        let bytes = bytes.max(size_of::<(K, V)>());
        while self.bytes.saturating_add(bytes) > self.budget {
            let Some((oldest, old_bytes)) = self.order.pop_front() else {
                break;
            };
            let _ = self.reads.remove(&oldest);
            self.bytes -= old_bytes;
        }
        self.bytes += bytes;
        self.order.push_back((key.clone(), bytes));
        self.reads.entry(key).insert_entry(value).into_mut()
    }

    pub(crate) fn read<E>(
        &mut self,
        key: K,
        read: impl FnOnce(&K) -> Result<(V, usize), E>,
    ) -> Result<&V, E> {
        if self.reads.contains_key(&key) {
            return Ok(&self.reads[&key]);
        }
        let (value, bytes) = read(&key)?;
        Ok(self.keep(key, value, bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::RetainedReads;

    #[test]
    fn retains_recent_reads_under_the_size_budget() {
        let size = size_of::<(u8, u8)>();
        let mut reads = RetainedReads::<u8, u8>::new(2 * size);
        assert_eq!(reads.keep(1, 10, size), &10);
        assert_eq!(reads.keep(2, 20, size), &20);
        assert_eq!(reads.keep(3, 30, size), &30);
        assert_eq!(reads.get(&1), None);
        assert_eq!(reads.get(&2), Some(&20));
        assert_eq!(reads.get(&3), Some(&30));
        assert_eq!(reads.bytes, 2 * size);
        assert_eq!(reads.keep(4, 40, 3 * size), &40);
        assert_eq!(reads.read(4, |_| Err::<_, _>("already read")), Ok(&40));
        assert_eq!(reads.keep(5, 50, size), &50);
        assert_eq!(reads.get(&4), None);
        assert_eq!(reads.bytes, size);
    }
}
