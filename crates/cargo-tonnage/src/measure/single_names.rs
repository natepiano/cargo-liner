//! Finds the part that held the first name of a newly linked file.

const PAYLOAD_BITS: u32 = 7;
const CONTINUATION_BIT: u8 = 1 << PAYLOAD_BITS;
const PAYLOAD_MASK: u8 = CONTINUATION_BIT - 1;

#[derive(Default)]
pub(super) enum SingleNames {
    #[default]
    Empty,
    Files {
        first:  u64,
        last:   u64,
        deltas: Box<[u8]>,
    },
}

impl SingleNames {
    pub(super) fn encode(mut numbers: Vec<u64>) -> Self {
        numbers.sort_unstable();
        numbers.dedup();
        let &[first, ..] = numbers.as_slice() else {
            return Self::Empty;
        };
        let mut last = 0;
        let mut deltas = Vec::with_capacity(numbers.len());
        for number in numbers {
            let mut gap = number - last;
            last = number;
            // The high bit says that another group of seven bits follows.
            while gap >= u64::from(CONTINUATION_BIT) {
                deltas.push(gap.to_le_bytes()[0] | CONTINUATION_BIT);
                gap >>= PAYLOAD_BITS;
            }
            deltas.push(gap.to_le_bytes()[0]);
        }
        Self::Files {
            first,
            last,
            deltas: deltas.into_boxed_slice(),
        }
    }

    /// Compare all candidates in ascending order in one pass through the set.
    pub(super) fn intersects(&self, candidates: &[u64]) -> bool {
        let Self::Files {
            first,
            last,
            deltas,
        } = self
        else {
            return false;
        };
        let mut index = candidates.partition_point(|number| number < first);
        if candidates.get(index).is_none_or(|number| number > last) {
            return false;
        }
        let mut number = 0;
        let mut shift = 0;
        for &byte in deltas {
            number += u64::from(byte & PAYLOAD_MASK) << shift;
            if byte & CONTINUATION_BIT != 0 {
                shift += PAYLOAD_BITS;
                continue;
            }
            shift = 0;
            while candidates[index] < number {
                index += 1;
                if candidates
                    .get(index)
                    .is_none_or(|candidate| candidate > last)
                {
                    return false;
                }
            }
            if candidates[index] == number {
                return true;
            }
        }
        false
    }

    #[cfg(test)]
    pub(super) fn inode_count(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Files { deltas, .. } => deltas
                .iter()
                .filter(|&&byte| byte & CONTINUATION_BIT == 0)
                .count(),
        }
    }

    #[cfg(test)]
    pub(super) const fn memory_bytes(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Files { deltas, .. } => deltas.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SingleNames;

    #[test]
    fn only_the_recorded_inodes_match() {
        for numbers in [
            vec![],
            vec![42],
            (1..=256).rev().collect(),
            vec![0, 127, 255, 16_639, 1 << 40, u64::MAX],
            vec![u64::MAX],
        ] {
            let set = SingleNames::encode(numbers.clone());
            assert_eq!(set.inode_count(), numbers.len());
            assert!(!set.intersects(&[]));
            assert!(!set.intersects(&[257, 258, 259]));
            for &number in &numbers {
                assert!(set.intersects(&[number]));
                assert!(set.intersects(&[
                    number.saturating_sub(1),
                    number,
                    number.saturating_add(1)
                ]));
                for neighbour in [number.checked_sub(1), number.checked_add(1)]
                    .into_iter()
                    .flatten()
                {
                    assert_eq!(set.intersects(&[neighbour]), numbers.contains(&neighbour));
                }
            }
        }
    }
}
