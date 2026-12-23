//! Unified member table for `tTJSCustomObject` (tjsObject.cpp / tjsHashSearch.h).
//! Stores member values, flags, and exact Kirikiri bucket/chain enumeration order
//! in a single hash table keyed by `HashedKey`.
use crate::value::{HashedKey, Value};

#[derive(Clone, Debug)]
pub(crate) struct MemberEntry {
    pub key: HashedKey,
    pub value: Value,
    pub flags: u32,
}

#[derive(Clone, Debug, Default)]
struct Bucket {
    head: Option<MemberEntry>,
    chain: Vec<MemberEntry>,
}

#[derive(Clone, Debug)]
pub(crate) struct MemberTable {
    buckets: Vec<Bucket>,
    count: usize,
}

impl Default for MemberTable {
    fn default() -> Self {
        Self::with_buckets(8)
    }
}

impl MemberTable {
    pub fn with_buckets(size: usize) -> Self {
        debug_assert!(size.is_power_of_two());
        Self {
            buckets: vec![Bucket::default(); size],
            count: 0,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count
    }

    #[inline]
    fn bucket_index(&self, hash: u32) -> usize {
        hash as usize & (self.buckets.len() - 1)
    }

    pub fn rehash(&mut self, count: usize) {
        let bits = if count == 0 { 2 } else { count.ilog2() + 2 };
        let size = 1usize << bits;
        if self.buckets.len() == size {
            return;
        }
        let mut entries = Vec::with_capacity(self.count);
        for bucket in &mut self.buckets {
            entries.append(&mut bucket.chain);
            if let Some(head) = bucket.head.take() {
                entries.push(head);
            }
        }
        self.buckets = vec![Bucket::default(); size];
        self.count = 0;
        for entry in entries {
            self.insert(entry.key, entry.value, entry.flags);
        }
    }

    #[inline]
    pub fn get(&self, key: &HashedKey) -> Option<&MemberEntry> {
        let bucket = &self.buckets[self.bucket_index(key.hash)];
        if let Some(head) = &bucket.head
            && head.key == *key
        {
            return Some(head);
        }
        bucket.chain.iter().find(|entry| entry.key == *key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: &HashedKey) -> Option<&mut MemberEntry> {
        let index = self.bucket_index(key.hash);
        let bucket = &mut self.buckets[index];
        if bucket.head.as_ref().is_some_and(|head| head.key == *key) {
            return bucket.head.as_mut();
        }
        bucket.chain.iter_mut().find(|entry| entry.key == *key)
    }

    #[inline]
    pub fn get_touch_mut(&mut self, key: &HashedKey) -> Option<&mut MemberEntry> {
        let index = self.bucket_index(key.hash);
        let bucket = &mut self.buckets[index];
        if bucket.head.as_ref().is_some_and(|head| head.key == *key) {
            return bucket.head.as_mut();
        }
        let pos = bucket.chain.iter().position(|entry| entry.key == *key)?;
        if pos > 2 {
            let entry = bucket.chain.remove(pos);
            bucket.chain.insert(0, entry);
            bucket.chain.first_mut()
        } else {
            bucket.chain.get_mut(pos)
        }
    }

    #[inline]
    pub fn get_touch(&mut self, key: &HashedKey) -> Option<&MemberEntry> {
        self.get_touch_mut(key).map(|entry| &*entry)
    }

    #[inline]
    pub fn contains_key(&self, key: &HashedKey) -> bool {
        self.get(key).is_some()
    }

    #[inline]
    pub fn flags(&self, key: &HashedKey) -> u32 {
        self.get(key).map_or(0, |entry| entry.flags)
    }

    pub fn set_flags(&mut self, key: &HashedKey, flags: u32) -> bool {
        if let Some(entry) = self.get_mut(key) {
            entry.flags = flags;
            true
        } else {
            false
        }
    }

    pub fn insert(&mut self, key: HashedKey, value: Value, flags: u32) {
        let index = self.bucket_index(key.hash);
        let bucket = &mut self.buckets[index];
        if let Some(head) = &mut bucket.head
            && head.key == key
        {
            head.value = value;
            head.flags = flags;
            return;
        }
        if let Some(pos) = bucket.chain.iter().position(|entry| entry.key == key) {
            if pos > 2 {
                let mut entry = bucket.chain.remove(pos);
                entry.value = value;
                entry.flags = flags;
                bucket.chain.insert(0, entry);
            } else {
                bucket.chain[pos].value = value;
                bucket.chain[pos].flags = flags;
            }
            return;
        }
        let entry = MemberEntry { key, value, flags };
        if bucket.head.is_none() {
            bucket.head = Some(entry);
        } else {
            bucket.chain.insert(0, entry);
        }
        self.count += 1;
    }

    pub fn remove(&mut self, key: &HashedKey) -> bool {
        let index = self.bucket_index(key.hash);
        let bucket = &mut self.buckets[index];
        if bucket.head.as_ref().is_some_and(|head| head.key == *key) {
            bucket.head = None;
            self.count -= 1;
            true
        } else if let Some(pos) = bucket.chain.iter().position(|entry| entry.key == *key) {
            bucket.chain.remove(pos);
            self.count -= 1;
            true
        } else {
            false
        }
    }

    /// Iterate entries in exact Kirikiri `tTJSCustomObject` enumeration order.
    pub fn iter_entries(&self) -> impl Iterator<Item = &MemberEntry> {
        self.buckets
            .iter()
            .flat_map(|bucket| bucket.chain.iter().chain(bucket.head.iter()))
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.iter_entries().map(|entry| &entry.value)
    }

    /// Snapshot non-static entries in sorted key order to match prior `BTreeMap`
    /// insertion behavior when cloning class members onto instances.
    pub fn non_static_snapshot(&self, static_mask: u32) -> Self {
        let mut entries: Vec<&MemberEntry> = self
            .iter_entries()
            .filter(|entry| entry.flags & static_mask == 0)
            .collect();
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        let mut snapshot = Self::default();
        for entry in entries {
            snapshot.insert(entry.key.clone(), entry.value.clone(), entry.flags);
        }
        snapshot
    }

    /// Clone a template table while binding every object member's `this` context.
    pub fn materialize_for_context(&self, context: usize) -> Self {
        let mut table = self.clone();
        for bucket in &mut table.buckets {
            if let Some(head) = &mut bucket.head
                && let Value::Object(reference) = &mut head.value
            {
                reference.set_context(Some(context));
            }
            for entry in &mut bucket.chain {
                if let Value::Object(reference) = &mut entry.value {
                    reference.set_context(Some(context));
                }
            }
        }
        table
    }
}
