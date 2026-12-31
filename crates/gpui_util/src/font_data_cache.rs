use crate::collections::FxHashMap;
use std::{
    hash::Hash,
    sync::{Arc, Weak},
};

/// Shares font files between users of native text backends that must copy their bytes.
/// Files stay loaded within a fixed budget, and beyond it only while they are in use.
pub struct FontDataCache<K> {
    files: FxHashMap<K, CachedFile>,
    remaining: usize,
}

enum CachedFile {
    Retained(Arc<Vec<u8>>),
    /// Didn't fit in the budget, so only its users keep it alive.
    InUse(Weak<Vec<u8>>),
}

impl<K> Default for FontDataCache<K> {
    fn default() -> Self {
        Self {
            files: FxHashMap::default(),
            remaining: 64 * 1024 * 1024,
        }
    }
}

impl<K: Eq + Hash> FontDataCache<K> {
    /// Looks up a previously copied file by its native identity.
    pub fn get(&self, key: &K) -> Option<Arc<Vec<u8>>> {
        match self.files.get(key)? {
            CachedFile::Retained(bytes) => Some(bytes.clone()),
            CachedFile::InUse(bytes) => bytes.upgrade(),
        }
    }

    /// Publishes a file loaded outside the backend lock. Reuse a concurrent
    /// load if it won the race, and share files over budget only while they are in use.
    pub fn insert(&mut self, key: K, bytes: Vec<u8>) -> Arc<Vec<u8>> {
        if let Some(cached) = self.get(&key) {
            return cached;
        }
        let bytes = Arc::new(bytes);
        let file = if bytes.len() <= self.remaining {
            self.remaining -= bytes.len();
            CachedFile::Retained(bytes.clone())
        } else {
            CachedFile::InUse(Arc::downgrade(&bytes))
        };
        self.files.insert(key, file);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_over_budget_is_shared_until_its_last_user_drops_it() {
        let mut cache = FontDataCache {
            remaining: 1,
            ..Default::default()
        };
        let first = cache.insert(1, vec![1; 2]);
        assert!(Arc::ptr_eq(&first, &cache.get(&1).unwrap()));
        assert!(Arc::ptr_eq(&first, &cache.insert(1, vec![1; 2])));

        drop(first);
        assert!(cache.get(&1).is_none());

        let reloaded = cache.insert(1, vec![1; 2]);
        assert!(Arc::ptr_eq(&reloaded, &cache.get(&1).unwrap()));

        let within_budget = cache.insert(2, vec![2; 1]);
        assert!(Arc::ptr_eq(&within_budget, &cache.get(&2).unwrap()));
    }

    #[test]
    fn a_racing_insert_reuses_the_winner_without_spending_the_budget_twice() {
        let mut cache = FontDataCache {
            remaining: 4,
            ..Default::default()
        };
        let first = cache.insert(1, vec![1; 2]);
        let racing = cache.insert(1, vec![1; 2]);
        assert!(Arc::ptr_eq(&first, &racing));
        assert_eq!(*cache.insert(2, vec![2; 3]), [2; 3]);
        assert!(cache.get(&2).is_none());
        let exact = cache.insert(3, vec![3; 2]);
        assert!(Arc::ptr_eq(&exact, &cache.get(&3).unwrap()));
        assert!(Arc::ptr_eq(&first, &cache.get(&1).unwrap()));
    }
}
