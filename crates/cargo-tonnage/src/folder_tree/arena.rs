/// The place of a value in an [`Arena`]. A free place is used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct ArenaIndex(u32);

enum Slot<T> {
    Used(T),
    Free,
}

/// Values in one allocation, with 4-byte indexes.
pub(super) struct Arena<T> {
    slots: Vec<Slot<T>>,
    free:  Vec<ArenaIndex>,
    next:  u32,
}

impl<T> Arena<T> {
    pub(super) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            free:  Vec::new(),
            next:  0,
        }
    }

    pub(super) fn insert(&mut self, value: T) -> ArenaIndex {
        while let Some(index) = self.free.pop() {
            if let Some(slot) = self.slots.get_mut(index.0 as usize) {
                *slot = Slot::Used(value);
                return index;
            }
        }
        let index = ArenaIndex(self.next);
        self.next += 1;
        self.slots.push(Slot::Used(value));
        index
    }

    pub(super) fn get(&self, index: ArenaIndex) -> Option<&T> {
        match self.slots.get(index.0 as usize) {
            Some(Slot::Used(value)) => Some(value),
            Some(Slot::Free) | None => None,
        }
    }

    pub(super) fn get_mut(&mut self, index: ArenaIndex) -> Option<&mut T> {
        match self.slots.get_mut(index.0 as usize) {
            Some(Slot::Used(value)) => Some(value),
            Some(Slot::Free) | None => None,
        }
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (ArenaIndex, &T)> {
        (0..self.next)
            .zip(&self.slots)
            .filter_map(|(index, slot)| match slot {
                Slot::Used(value) => Some((ArenaIndex(index), value)),
                Slot::Free => None,
            })
    }

    pub(super) fn remove(&mut self, index: ArenaIndex) -> Option<T> {
        let slot = self.slots.get_mut(index.0 as usize)?;
        match std::mem::replace(slot, Slot::Free) {
            Slot::Used(value) => {
                self.free.push(index);
                Some(value)
            },
            Slot::Free => None,
        }
    }
}
