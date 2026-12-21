use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

const K: u64 = 0x517c_c1b7_2722_0a95;

#[derive(Clone, Copy, Debug, Default)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while rest.len() >= 8 {
            let Some((head, tail)) = rest.split_at_checked(8) else {
                break;
            };
            if let Ok(arr) = <[u8; 8]>::try_from(head) {
                self.add_to_hash(u64::from_le_bytes(arr));
            }
            rest = tail;
        }
        if rest.len() >= 4
            && let Some((head, tail)) = rest.split_at_checked(4)
        {
            if let Ok(arr) = <[u8; 4]>::try_from(head) {
                self.add_to_hash(u64::from(u32::from_le_bytes(arr)));
            }
            rest = tail;
        }
        if rest.len() >= 2
            && let Some((head, tail)) = rest.split_at_checked(2)
        {
            if let Ok(arr) = <[u8; 2]>::try_from(head) {
                self.add_to_hash(u64::from(u16::from_le_bytes(arr)));
            }
            rest = tail;
        }
        if let Some(&b) = rest.first() {
            self.add_to_hash(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }
}

pub type FxBuildHasher = BuildHasherDefault<FxHasher>;
pub type FxHashMap<K, V> = HashMap<K, V, FxBuildHasher>;
pub type FxHashSet<T> = HashSet<T, FxBuildHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fxhash_map_and_set_work_deterministically() {
        let mut map: FxHashMap<&str, u32> = FxHashMap::default();
        map.insert("alpha", 1);
        map.insert("beta", 2);
        assert_eq!(map.get("alpha"), Some(&1));
        assert_eq!(map.get("beta"), Some(&2));

        let mut h1 = FxHasher::default();
        h1.write(b"norma-nmg2-hash-check");
        let mut h2 = FxHasher::default();
        h2.write(b"norma-nmg2-hash-check");
        assert_eq!(h1.finish(), h2.finish());

        let mut set: FxHashSet<u64> = FxHashSet::default();
        assert!(set.insert(42));
        assert!(!set.insert(42));
    }
}
