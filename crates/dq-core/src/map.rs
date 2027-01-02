//! [`Map`] — the members of an object, in order.

use std::hash::{BuildHasher, RandomState};
use std::ops::Index as IndexOf;

use crate::document::Value;

/// From this many keys on a lookup goes through an index; below it, looking
/// at every key is as fast and an object is its members and nothing else.
const INDEXED_FROM: usize = 16;

/// The members of an object: pairs of key and value in the order they were
/// put in, each key once.
///
/// A value put in under a key that is there takes the place of the old one,
/// in its position. Two maps are equal when they hold the same members, in
/// whatever order.
#[derive(Clone, Default)]
pub struct Map(Members);

#[derive(Clone)]
enum Members {
    /// Fewer than [`INDEXED_FROM`].
    Few(Vec<(String, Value)>),
    Many(Box<Indexed>),
}

impl Default for Members {
    fn default() -> Self {
        Self::Few(Vec::new())
    }
}

/// Members with an index over their keys: open addressing, at most half of
/// the slots taken.
#[derive(Clone)]
struct Indexed {
    pairs: Vec<(String, Value)>,
    /// Positions in `pairs`, a power of two of them; [`FREE`] where there
    /// is none.
    slots: Vec<usize>,
    hasher: RandomState,
}

/// No member has this position: it is a slot nothing is in.
const FREE: usize = usize::MAX;

impl Indexed {
    fn new(pairs: Vec<(String, Value)>) -> Self {
        let mut indexed = Self {
            pairs,
            slots: Vec::new(),
            hasher: RandomState::new(),
        };
        indexed.rebuild();
        indexed
    }

    /// The index anew, with room for as many members again.
    fn rebuild(&mut self) {
        let size = (self.pairs.len().max(INDEXED_FROM) * 4).next_power_of_two();
        self.slots.clear();
        self.slots.resize(size, FREE);
        for at in 0..self.pairs.len() {
            let slot = self.slot_of(&self.pairs[at].0);
            self.slots[slot] = at;
        }
    }

    /// The slot `key` is in, or the free one where it goes.
    fn slot_of(&self, key: &str) -> usize {
        let mask = self.slots.len() - 1;
        // The mask keeps the low bits, whatever the width of `usize`.
        let mut slot = self.hasher.hash_one(key) as usize & mask;
        loop {
            match self.slots[slot] {
                FREE => return slot,
                at if self.pairs[at].0 == key => return slot,
                _ => slot = (slot + 1) & mask,
            }
        }
    }

    fn position(&self, key: &str) -> Option<usize> {
        let at = self.slots[self.slot_of(key)];
        (at != FREE).then_some(at)
    }

    /// Puts a member behind the others; its key is not there yet.
    fn push(&mut self, key: String, value: Value) {
        if (self.pairs.len() + 1) * 2 > self.slots.len() {
            self.rebuild();
        }
        let slot = self.slot_of(&key);
        self.slots[slot] = self.pairs.len();
        self.pairs.push((key, value));
    }
}

impl Map {
    /// A map without members.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A map without members, with room for `members` of them.
    #[must_use]
    pub fn with_capacity(members: usize) -> Self {
        Self(Members::Few(Vec::with_capacity(members)))
    }

    fn pairs(&self) -> &[(String, Value)] {
        match &self.0 {
            Members::Few(pairs) => pairs,
            Members::Many(indexed) => &indexed.pairs,
        }
    }

    fn pairs_mut(&mut self) -> &mut Vec<(String, Value)> {
        match &mut self.0 {
            Members::Few(pairs) => pairs,
            Members::Many(indexed) => &mut indexed.pairs,
        }
    }

    /// How many members there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pairs().len()
    }

    /// Whether there is no member.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pairs().is_empty()
    }

    /// The position of the member under `key`.
    #[must_use]
    pub fn get_index_of(&self, key: &str) -> Option<usize> {
        match &self.0 {
            Members::Few(pairs) => pairs.iter().position(|(k, _)| k == key),
            Members::Many(indexed) => indexed.position(key),
        }
    }

    /// The value under `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.get_index_of(key).map(|at| &self.pairs()[at].1)
    }

    /// The value under `key`, to change it.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.get_index_of(key).map(|at| &mut self.pairs_mut()[at].1)
    }

    /// Whether there is a member under `key`.
    #[must_use]
    pub fn contains_key(&self, key: &str) -> bool {
        self.get_index_of(key).is_some()
    }

    /// The member at position `at`.
    #[must_use]
    pub fn get_index(&self, at: usize) -> Option<(&String, &Value)> {
        self.pairs().get(at).map(|(key, value)| (key, value))
    }

    /// The member at position `at`, its value to change.
    pub fn get_index_mut(&mut self, at: usize) -> Option<(&String, &mut Value)> {
        let (key, value) = self.pairs_mut().get_mut(at)?;
        Some((key, value))
    }

    /// Puts `value` under `key`: in the place of the value that is there,
    /// which is given back, or behind the other members.
    pub fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        match self.get_index_of(&key) {
            Some(at) => Some(std::mem::replace(&mut self.pairs_mut()[at].1, value)),
            None => {
                self.push(key, value);
                None
            }
        }
    }

    fn push(&mut self, key: String, value: Value) {
        match &mut self.0 {
            Members::Many(indexed) => indexed.push(key, value),
            Members::Few(pairs) => {
                pairs.push((key, value));
                if pairs.len() >= INDEXED_FROM {
                    let pairs = std::mem::take(pairs);
                    self.0 = Members::Many(Box::new(Indexed::new(pairs)));
                }
            }
        }
    }

    /// Puts a member at the front; one that is there under `key` goes.
    pub fn insert_first(&mut self, key: String, value: Value) {
        let mut pairs = self.take_pairs();
        pairs.retain(|(k, _)| *k != key);
        pairs.insert(0, (key, value));
        *self = Self::of_distinct(pairs);
    }

    /// The value under `key`, with the one `make` gives put there first
    /// when there is none.
    pub fn get_or_insert_with(&mut self, key: String, make: impl FnOnce() -> Value) -> &mut Value {
        let at = match self.get_index_of(&key) {
            Some(at) => at,
            None => {
                self.push(key, make());
                self.len() - 1
            }
        };
        &mut self.pairs_mut()[at].1
    }

    /// Takes the member under `key` out; the others keep their order.
    pub fn shift_remove(&mut self, key: &str) -> Option<Value> {
        let at = self.get_index_of(key)?;
        let (_, value) = self.pairs_mut().remove(at);
        if let Members::Many(indexed) = &mut self.0 {
            // Every position behind the member is another one now.
            indexed.rebuild();
        }
        Some(value)
    }

    /// The members in order.
    pub fn iter(&self) -> Iter<'_> {
        Iter(self.pairs().iter())
    }

    /// The members in order, their values to change.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut Value)> {
        self.pairs_mut()
            .iter_mut()
            .map(|(key, value)| (&*key, value))
    }

    /// The keys in order.
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &String> + DoubleEndedIterator + Clone {
        self.pairs().iter().map(|(key, _)| key)
    }

    /// The values in order.
    pub fn values(&self) -> impl ExactSizeIterator<Item = &Value> + DoubleEndedIterator + Clone {
        self.pairs().iter().map(|(_, value)| value)
    }

    /// The values in order, to change them.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.pairs_mut().iter_mut().map(|(_, value)| value)
    }

    fn take_pairs(&mut self) -> Vec<(String, Value)> {
        match std::mem::take(&mut self.0) {
            Members::Few(pairs) => pairs,
            Members::Many(indexed) => indexed.pairs,
        }
    }

    /// The map of `pairs`, no key of which is there twice.
    fn of_distinct(pairs: Vec<(String, Value)>) -> Self {
        Self(if pairs.len() < INDEXED_FROM {
            Members::Few(pairs)
        } else {
            Members::Many(Box::new(Indexed::new(pairs)))
        })
    }
}

/// The members of a [`Map`] in order.
#[derive(Clone)]
pub struct Iter<'a>(std::slice::Iter<'a, (String, Value)>);

impl<'a> Iterator for Iter<'a> {
    type Item = (&'a String, &'a Value);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(key, value)| (key, value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl DoubleEndedIterator for Iter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(key, value)| (key, value))
    }
}

impl ExactSizeIterator for Iter<'_> {}

impl<'a> IntoIterator for &'a Map {
    type Item = (&'a String, &'a Value);
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

impl IntoIterator for Map {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;

    fn into_iter(mut self) -> Self::IntoIter {
        self.take_pairs().into_iter()
    }
}

impl Extend<(String, Value)> for Map {
    fn extend<I: IntoIterator<Item = (String, Value)>>(&mut self, members: I) {
        for (key, value) in members {
            self.insert(key, value);
        }
    }
}

impl FromIterator<(String, Value)> for Map {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(members: I) -> Self {
        let members = members.into_iter();
        let mut map = Self::with_capacity(members.size_hint().0);
        map.extend(members);
        map
    }
}

impl<const N: usize> From<[(String, Value); N]> for Map {
    fn from(members: [(String, Value); N]) -> Self {
        members.into_iter().collect()
    }
}

impl IndexOf<&str> for Map {
    type Output = Value;

    /// # Panics
    ///
    /// When there is no member under `key`.
    fn index(&self, key: &str) -> &Value {
        match self.get(key) {
            Some(value) => value,
            None => panic!("no member {key:?}"),
        }
    }
}

impl PartialEq for Map {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .zip(other)
                // Mostly in the same order: then nothing is looked up.
                .all(|((key, value), (same, there))| {
                    if key == same {
                        value == there
                    } else {
                        other.get(key) == Some(value)
                    }
                })
    }
}

impl std::fmt::Debug for Map {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;
    use proptest::prelude::*;

    fn keys_of(map: &Map) -> Vec<&str> {
        map.keys().map(String::as_str).collect()
    }

    fn numbered(n: i64) -> Map {
        (0..n).map(|i| (format!("k{i}"), Value::Int(i))).collect()
    }

    #[test]
    fn a_value_of_a_tree_takes_32_bytes() {
        assert_eq!(size_of::<Value>(), 32);
    }

    #[test]
    fn a_value_is_changed_by_its_position() {
        for n in [3, 40] {
            let mut map = numbered(n);
            let (key, value) = map.get_index_mut(2).expect("it is there");
            assert_eq!(key, "k2");
            *value = Value::Null;
            assert_eq!(map.get("k2"), Some(&Value::Null));
            assert!(map.get_index_mut(n as usize).is_none());
        }
    }

    #[test]
    fn members_are_found_and_stay_in_order_below_and_above_the_index() {
        for n in [0, 1, 15, 16, 17, 33, 1000] {
            let map = numbered(n);
            assert_eq!(map.iter().len(), usize::try_from(n).unwrap());
            for i in 0..n {
                assert_eq!(map.get(&format!("k{i}")), Some(&Value::Int(i)), "{n}");
            }
            assert!(!map.contains_key("k-1"), "{n}");
            let values: Vec<_> = map.values().cloned().collect();
            assert_eq!(values, (0..n).map(Value::Int).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_key_put_in_twice_keeps_its_place_and_takes_the_last_value() {
        let pair = |key: &str, n| (key.to_owned(), Value::Int(n));
        let map = Map::from([pair("a", 1), pair("b", 2), pair("a", 3)]);
        assert_eq!(keys_of(&map), ["a", "b"]);
        assert_eq!(map["a"], Value::Int(3));
    }

    #[test]
    fn a_member_taken_out_leaves_the_others_to_be_found() {
        let mut map = numbered(40);
        for i in (0..40).step_by(2) {
            assert_eq!(map.shift_remove(&format!("k{i}")), Some(Value::Int(i)));
        }
        assert_eq!(map.shift_remove("k0"), None);
        assert_eq!(map.len(), 20);
        for i in (1..40).step_by(2) {
            assert_eq!(map.get(&format!("k{i}")), Some(&Value::Int(i)));
        }
    }

    #[test]
    fn a_member_goes_to_the_front() {
        let mut map = numbered(20);
        map.insert_first("k7".to_owned(), Value::Null);
        assert_eq!(map.len(), 20);
        assert_eq!(map.get_index(0), Some((&"k7".to_owned(), &Value::Null)));
        assert_eq!(map.get("k19"), Some(&Value::Int(19)));
    }

    #[test]
    fn order_does_not_count_in_a_comparison() {
        let map = numbered(20);
        let back: Map = map
            .iter()
            .rev()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(map, back);
        let mut other = back.clone();
        other.insert("k3".to_owned(), Value::Null);
        assert_ne!(map, other);
        other.shift_remove("k3");
        other.insert("x".to_owned(), Value::Int(3));
        assert_ne!(map, other);
    }

    proptest! {
        #[test]
        fn it_does_what_an_index_map_does(
            steps in prop::collection::vec((0u8..4, 0u8..60, any::<i64>()), 0..200)
        ) {
            let mut map = Map::new();
            let mut model: IndexMap<String, Value> = IndexMap::new();
            for (step, key, n) in steps {
                let key = format!("key {key}");
                match step {
                    0 => prop_assert_eq!(map.shift_remove(&key), model.shift_remove(&key)),
                    1 => {
                        let made = map.get_or_insert_with(key.clone(), || Value::Int(n)).clone();
                        prop_assert_eq!(&made, model.entry(key).or_insert(Value::Int(n)));
                    }
                    _ => prop_assert_eq!(
                        map.insert(key.clone(), Value::Int(n)),
                        model.insert(key, Value::Int(n))
                    ),
                }
                prop_assert!(map.iter().eq(model.iter()));
            }
            for (key, value) in &model {
                prop_assert_eq!(map.get(key), Some(value));
            }
        }
    }
}
