//! A cache bounded in two generations. New entries go into the current
//! generation; once it holds `cap` entries it becomes the old generation and
//! the previous old one is dropped. An entry found in the old generation
//! moves back into the current one, so whatever is still in use survives a
//! rollover, what is not goes after two, and reaching the cap never empties
//! the whole cache at once (which would redraw everything on screen in one
//! frame). It holds at most twice `cap` entries.
//!
//! Lookups take any key that hashes like the stored one and compares equal
//! to it with [`PartialEq`], such as a key of borrowed strings for one that
//! owns them, so a hit allocates nothing.

use std::{
    hash::{BuildHasher, Hash, RandomState},
    mem,
};

use hashbrown::HashTable;

pub struct TwoGen<Key, Value> {
    current: HashTable<(Key, Value)>,
    old: HashTable<(Key, Value)>,
    cap: usize,
    hasher: RandomState,
}

impl<Key: Hash + Eq, Value> TwoGen<Key, Value> {
    /// A cache whose generations hold `cap` entries each.
    pub fn new(cap: usize) -> Self {
        TwoGen { current: HashTable::new(), old: HashTable::new(), cap: cap.max(1), hasher: RandomState::new() }
    }

    /// The value for `key`, moved into the current generation if it was in
    /// the old one.
    pub fn get<Query>(&mut self, key: &Query) -> Option<&Value>
    where
        Query: Hash + PartialEq<Key> + ?Sized,
    {
        let hash = self.hasher.hash_one(key);
        let matches = |entry: &(Key, Value)| *key == entry.0;
        let current = match self.current.find_entry(hash, matches) {
            Ok(entry) => return Some(&entry.into_mut().1),
            Err(absent) => absent.into_table(),
        };
        let (found, _) = self.old.find_entry(hash, matches).ok()?.remove();
        Some(&push(current, &mut self.old, self.cap, &self.hasher, hash, found).1)
    }

    /// Stores `value` for `key` in the current generation, replacing any
    /// value it had.
    pub fn insert(&mut self, key: Key, value: Value) {
        let hash = self.hasher.hash_one(&key);
        if let Ok(entry) = self.current.find_entry(hash, |entry| entry.0 == key) {
            entry.into_mut().1 = value;
            return;
        }
        if let Ok(entry) = self.old.find_entry(hash, |entry| entry.0 == key) {
            entry.remove();
        }
        push(&mut self.current, &mut self.old, self.cap, &self.hasher, hash, (key, value));
    }

    /// Every value held, in no particular order.
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.current.iter().chain(self.old.iter()).map(|(_, value)| value)
    }

    /// Every entry held, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&Key, &Value)> {
        self.current.iter().chain(self.old.iter()).map(|(key, value)| (key, value))
    }

    /// Drops everything, for example when what the entries were drawn for
    /// changed.
    pub fn clear(&mut self) {
        self.current.clear();
        self.old.clear();
    }
}

/// Adds `entry` to `current`, which first becomes the old generation if it
/// is full. The emptied table keeps its room, so the next generation fills
/// without growing again.
fn push<'table, Key: Hash, Value>(
    current: &'table mut HashTable<(Key, Value)>,
    old: &mut HashTable<(Key, Value)>,
    cap: usize,
    hasher: &RandomState,
    hash: u64,
    entry: (Key, Value),
) -> &'table mut (Key, Value) {
    if current.len() >= cap {
        mem::swap(current, old);
        current.clear();
    }
    current.insert_unique(hash, entry, |(key, _)| hasher.hash_one(key)).into_mut()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key that owns its name, looked up by one that borrows it.
    #[derive(Debug, PartialEq, Eq, Hash)]
    struct Named<Str> {
        name: Str,
        size: u32,
    }

    impl PartialEq<Named<String>> for Named<&str> {
        fn eq(&self, other: &Named<String>) -> bool {
            self.name == other.name && self.size == other.size
        }
    }

    fn named(name: &str, size: u32) -> Named<String> {
        Named { name: name.to_owned(), size }
    }

    #[test]
    fn borrowed_keys_find_owned_ones() {
        let mut cache = TwoGen::new(4);
        cache.insert(named("firefox", 24), 1);
        cache.insert(named("firefox", 32), 2);
        assert_eq!(cache.get(&Named { name: "firefox", size: 24 }), Some(&1));
        assert_eq!(cache.get(&Named { name: "firefox", size: 32 }), Some(&2));
        assert_eq!(cache.get(&Named { name: "firefox", size: 48 }), None);
        assert_eq!(cache.get(&Named { name: "files", size: 24 }), None);
    }

    #[test]
    fn hits_survive_a_rollover() {
        let mut cache = TwoGen::new(2);
        cache.insert(1, "one");
        cache.insert(2, "two");
        // Full: the third starts a new generation and the first two are old.
        cache.insert(3, "three");
        assert_eq!(cache.get(&1), Some(&"one"));
        // 1 moved into the current generation (now 3 and 1); the next
        // insert rolls over again and drops 2, which was never used.
        cache.insert(4, "four");
        assert_eq!(cache.get(&1), Some(&"one"));
        assert_eq!(cache.get(&3), Some(&"three"));
        assert_eq!(cache.get(&4), Some(&"four"));
        assert_eq!(cache.get(&2), None);
    }

    #[test]
    fn unused_entries_go_after_two_rollovers() {
        let mut cache = TwoGen::new(2);
        cache.insert(0, ());
        cache.insert(1, ());
        // First rollover: 0 and 1 are old, but still found.
        cache.insert(2, ());
        cache.insert(3, ());
        assert!(cache.iter().any(|(&key, _)| key == 0));
        // Second rollover: 0 and 1 were never used again, so they are gone.
        cache.insert(4, ());
        assert_eq!(cache.get(&0), None);
        assert_eq!(cache.get(&1), None);
        assert!(cache.get(&4).is_some());
    }

    #[test]
    fn the_cap_bounds_entries_to_twice_it() {
        let mut cache = TwoGen::new(8);
        for key in 0..1000 {
            cache.insert(key, key);
            assert!(cache.iter().count() <= 16, "{} entries after {key}", cache.iter().count());
            assert!(cache.current.len() <= 8 && cache.old.len() <= 8);
        }
        // The most recent eight are always kept.
        assert!((992..1000).all(|key| cache.get(&key) == Some(&key)));
    }

    #[test]
    fn a_working_set_within_the_cap_is_never_dropped() {
        let mut cache = TwoGen::new(4);
        for round in 0..10 {
            for key in 0..4 {
                if cache.get(&key).is_none() {
                    assert_eq!(round, 0, "{key} was dropped in round {round}");
                    cache.insert(key, key);
                }
            }
            // Something used once in passing.
            cache.insert(100 + round, round);
        }
        assert!(cache.iter().count() <= 8);
    }

    #[test]
    fn insert_replaces_in_either_generation() {
        let mut cache = TwoGen::new(1);
        cache.insert("label", 1);
        cache.insert("other", 2);
        // "label" is in the old generation now.
        cache.insert("label", 3);
        assert_eq!(cache.get(&"label"), Some(&3));
        assert_eq!(cache.iter().filter(|entry| *entry.0 == "label").count(), 1);
    }

    #[test]
    fn clear_drops_both_generations() {
        let mut cache = TwoGen::new(1);
        cache.insert(1, 1);
        cache.insert(2, 2);
        cache.clear();
        assert_eq!(cache.iter().count(), 0);
        assert_eq!(cache.get(&1), None);
    }
}
