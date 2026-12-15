// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared TTL cache component.
//!
//! This module provides a reusable concurrent cache with:
//! - per-entry expiration timestamp
//! - last-access timestamp for sampled LRU eviction
//! - lightweight helpers for periodic cleanup tasks
//!
//! It is designed for plugin-level caches where each plugin keeps its own key
//! and value types but shares the same cache behavior.

use std::hash::Hash;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ahash::RandomState as AHashBuilder;
use dashmap::{DashMap, Entry};

/// Snapshot of one cached entry with metadata.
#[derive(Debug, Clone)]
pub struct TtlCacheEntry<V> {
    /// User data stored in cache.
    pub value: V,
    /// Insert/update timestamp in milliseconds.
    pub cache_time_ms: u64,
    /// Expiration timestamp in milliseconds.
    pub expire_at_ms: u64,
    /// Last access timestamp in milliseconds.
    pub last_access_ms: u64,
}

/// Result of a retained-entry lookup.
#[derive(Debug, Clone)]
pub enum TtlCacheLookup<V> {
    /// Entry exists and is still retained.
    Hit(TtlCacheEntry<V>),
    /// Entry existed but expired and was removed.
    Expired,
}

/// Shared concurrent TTL cache.
#[derive(Debug)]
pub struct TtlCache<K, V>
where
    K: Eq + Hash,
{
    map: Arc<DashMap<K, TtlCacheEntry<V>, AHashBuilder>>,
    len: Arc<AtomicUsize>,
    /// Starting shard for expired-entry sweeps.
    expire_cursor: Arc<AtomicUsize>,
    /// Starting shard for LRU eviction sampling. Kept apart from
    /// `expire_cursor` so interleaved sweeps and samples cannot make either
    /// one skip shards.
    evict_cursor: Arc<AtomicUsize>,
}

impl<K, V> Clone for TtlCache<K, V>
where
    K: Eq + Hash,
{
    fn clone(&self) -> Self {
        Self {
            map: self.map.clone(),
            len: self.len.clone(),
            expire_cursor: self.expire_cursor.clone(),
            evict_cursor: self.evict_cursor.clone(),
        }
    }
}

#[allow(dead_code)]
impl<K, V> TtlCache<K, V>
where
    K: Eq + Hash,
{
    /// Create cache using AHash hasher with expected capacity.
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            map: Arc::new(DashMap::with_capacity_and_hasher(
                capacity,
                AHashBuilder::default(),
            )),
            len: Arc::new(AtomicUsize::new(0)),
            expire_cursor: Arc::new(AtomicUsize::new(0)),
            evict_cursor: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[inline]
    fn sub_len(&self, count: usize) {
        if count == 0 {
            return;
        }
        let mut current = self.len.load(Ordering::Relaxed);
        while current > 0 {
            let next = current.saturating_sub(count);
            match self.len.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    #[inline]
    fn dec_len(&self) {
        self.sub_len(1);
    }

    /// Current number of cached entries (O(1) lock-free).
    #[inline]
    pub fn len(&self) -> usize {
        self.len.load(Ordering::Relaxed)
    }

    /// Returns true when cache has no entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<K, V> TtlCache<K, V>
where
    K: Eq + Hash,
{
    /// Insert or update one entry using "now" for cache and access timestamps.
    #[inline]
    pub fn insert_or_update(&self, key: K, value: V, now_ms: u64, expire_at_ms: u64) {
        self.insert_or_update_with_meta(key, value, now_ms, expire_at_ms, now_ms);
    }

    /// Insert or update one entry with explicit metadata.
    pub fn insert_or_update_with_meta(
        &self,
        key: K,
        value: V,
        cache_time_ms: u64,
        expire_at_ms: u64,
        last_access_ms: u64,
    ) {
        match self.map.entry(key) {
            Entry::Occupied(mut e) => {
                let existing = e.get_mut();
                existing.value = value;
                existing.cache_time_ms = cache_time_ms;
                existing.expire_at_ms = expire_at_ms;
                existing.last_access_ms = last_access_ms;
            }
            Entry::Vacant(e) => {
                // Keep the shard write lock held while incrementing `len` so
                // concurrent `remove` / `clear` calls observing this entry
                // always happen after the increment.
                let _entry = e.insert(TtlCacheEntry {
                    value,
                    cache_time_ms,
                    expire_at_ms,
                    last_access_ms,
                });
                self.len.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Get one retained, non-expired entry and optionally refresh its access
    /// timestamp.
    ///
    /// This method only enforces the shared cache-retention deadline
    /// (`expire_at_ms`). Callers that need a fresh/stale split can apply their
    /// own semantics using the returned metadata.
    #[inline]
    pub fn get_retained_cloned(
        &self,
        key: &K,
        now_ms: u64,
        touch_interval_ms: u64,
    ) -> Option<TtlCacheEntry<V>>
    where
        V: Clone,
    {
        match self.get_retained_cloned_status(key, now_ms, touch_interval_ms) {
            Some(TtlCacheLookup::Hit(entry)) => Some(entry),
            Some(TtlCacheLookup::Expired) | None => None,
        }
    }

    /// Get one retained entry and distinguish expired entries from missing
    /// keys while preserving the expired-entry removal behavior.
    #[inline]
    pub fn get_retained_cloned_status(
        &self,
        key: &K,
        now_ms: u64,
        touch_interval_ms: u64,
    ) -> Option<TtlCacheLookup<V>>
    where
        V: Clone,
    {
        let entry = self.map.get(key)?;
        if entry.expire_at_ms <= now_ms {
            drop(entry);
            if self
                .map
                .remove_if(key, |_, existing| existing.expire_at_ms <= now_ms)
                .is_some()
            {
                self.dec_len();
            }
            return Some(TtlCacheLookup::Expired);
        }

        let snapshot = TtlCacheEntry {
            value: entry.value.clone(),
            cache_time_ms: entry.cache_time_ms,
            expire_at_ms: entry.expire_at_ms,
            last_access_ms: entry.last_access_ms,
        };
        drop(entry);

        if touch_interval_ms > 0
            && now_ms.saturating_sub(snapshot.last_access_ms) >= touch_interval_ms
            && let Some(mut existing) = self.map.get_mut(key)
            && existing.expire_at_ms > now_ms
            && existing.last_access_ms < now_ms
        {
            existing.last_access_ms = now_ms;
        }

        Some(TtlCacheLookup::Hit(snapshot))
    }

    /// Remove one entry only when already expired at `now_ms`.
    #[inline]
    pub fn remove_if_expired(&self, key: &K, now_ms: u64) -> bool {
        let removed = self
            .map
            .remove_if(key, |_, existing| existing.expire_at_ms <= now_ms)
            .is_some();
        if removed {
            self.dec_len();
        }
        removed
    }

    /// Remove one entry by key.
    #[inline]
    pub fn remove(&self, key: &K) -> bool {
        let removed = self.map.remove(key).is_some();
        if removed {
            self.dec_len();
        }
        removed
    }

    /// Remove one entry only when the current entry matches `predicate`.
    #[inline]
    pub fn remove_if(&self, key: &K, predicate: impl FnOnce(&TtlCacheEntry<V>) -> bool) -> bool {
        let removed = self
            .map
            .remove_if(key, |_, existing| predicate(existing))
            .is_some();
        if removed {
            self.dec_len();
        }
        removed
    }

    /// Remove all cached entries and shrink shard tables so heap pages can be
    /// reclaimed by the allocator.
    #[inline]
    pub fn clear(&self) {
        for shard in self.map.shards() {
            let mut guard = shard.write();
            let removed = guard.len();
            guard.clear();
            guard.shrink_to(0, |_| 0);
            if removed > 0 {
                self.sub_len(removed);
            }
        }
    }
}

impl<K, V> TtlCache<K, V>
where
    K: Eq + Hash + Clone,
{
    /// Remove at most `batch` expired entries and return removed count.
    #[inline]
    pub fn remove_expired_batch(&self, now_ms: u64, batch: usize) -> usize {
        if batch == 0 {
            return 0;
        }

        let shards = self.map.shards();
        let shard_count = shards.len();
        if shard_count == 0 {
            return 0;
        }

        let start = self.expire_cursor.fetch_add(1, Ordering::Relaxed) % shard_count;
        let mut expired_keys = Vec::with_capacity(batch.min(self.len()));
        'outer: for offset in 0..shard_count {
            let shard = shards[(start + offset) % shard_count].read();
            // SAFETY: Holding the shard read lock prevents concurrent table
            // mutation or reallocation while iterating raw buckets.
            unsafe {
                for bucket in shard.iter() {
                    let (key, value) = bucket.as_ref();
                    if value.get().expire_at_ms <= now_ms {
                        expired_keys.push(key.clone());
                        if expired_keys.len() >= batch {
                            break 'outer;
                        }
                    }
                }
            }
        }

        let mut removed = 0usize;
        for key in expired_keys {
            if self
                .map
                .remove_if(&key, |_, existing| existing.expire_at_ms <= now_ms)
                .is_some()
            {
                self.dec_len();
                removed += 1;
            }
        }

        removed
    }

    /// Remove at most `batch` expired entries while inspecting at most
    /// `max_scan` entries, starting from the next shard in rotation.
    ///
    /// Unlike [`Self::remove_expired_batch`], the work is bounded even when
    /// the cache is large and few entries have expired, so it is safe to call
    /// on a request path. It is best effort: entries beyond the scan window
    /// are left for later calls or a full sweep.
    #[inline]
    pub fn remove_expired_scan(&self, now_ms: u64, max_scan: usize, batch: usize) -> usize {
        if max_scan == 0 || batch == 0 {
            return 0;
        }

        let shards = self.map.shards();
        let shard_count = shards.len();
        if shard_count == 0 {
            return 0;
        }

        let start = self.expire_cursor.fetch_add(1, Ordering::Relaxed) % shard_count;
        let mut expired_keys = Vec::new();
        let mut scanned = 0usize;
        'outer: for offset in 0..shard_count {
            let shard = shards[(start + offset) % shard_count].read();
            // SAFETY: Holding the shard read lock prevents concurrent table
            // mutation or reallocation while iterating raw buckets.
            unsafe {
                for bucket in shard.iter() {
                    if scanned >= max_scan {
                        break 'outer;
                    }
                    scanned += 1;
                    let (key, value) = bucket.as_ref();
                    if value.get().expire_at_ms <= now_ms {
                        expired_keys.push(key.clone());
                        if expired_keys.len() >= batch {
                            break 'outer;
                        }
                    }
                }
            }
        }

        let mut removed = 0usize;
        for key in expired_keys {
            if self
                .map
                .remove_if(&key, |_, existing| existing.expire_at_ms <= now_ms)
                .is_some()
            {
                self.dec_len();
                removed += 1;
            }
        }

        removed
    }

    /// Collect up to `limit` key + last-access pairs for sampled LRU eviction,
    /// rotating across DashMap shards to avoid shard-0 bias.
    #[inline]
    pub fn sample_last_access(&self, limit: usize) -> Vec<(K, u64)> {
        if limit == 0 {
            return Vec::new();
        }

        let shards = self.map.shards();
        let shard_count = shards.len();
        if shard_count == 0 {
            return Vec::new();
        }

        let start = self.evict_cursor.fetch_add(1, Ordering::Relaxed) % shard_count;
        let cap = self.len().min(limit);
        let mut sample = Vec::with_capacity(cap);
        for offset in 0..shard_count {
            let shard = shards[(start + offset) % shard_count].read();
            // SAFETY: Holding the shard read lock prevents concurrent table
            // mutation or reallocation while iterating raw buckets.
            unsafe {
                for bucket in shard.iter() {
                    let (key, value) = bucket.as_ref();
                    sample.push((key.clone(), value.get().last_access_ms));
                    if sample.len() >= limit {
                        return sample;
                    }
                }
            }
        }
        sample
    }

    /// Snapshot all entries (key + metadata + cloned value).
    #[inline]
    pub fn iter_entries_cloned(&self) -> Vec<(K, TtlCacheEntry<V>)>
    where
        V: Clone,
    {
        let mut entries = Vec::with_capacity(self.len());
        for item in self.map.iter() {
            let value = item.value();
            entries.push((
                item.key().clone(),
                TtlCacheEntry {
                    value: value.value.clone(),
                    cache_time_ms: value.cache_time_ms,
                    expire_at_ms: value.expire_at_ms,
                    last_access_ms: value.last_access_ms,
                },
            ));
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_insert_get_and_remove_if_expired() {
        let cache = TtlCache::with_capacity(4);
        cache.insert_or_update("k", 1u32, 100, 200);

        let hit = cache
            .get_retained_cloned(&"k", 150, 0)
            .expect("entry should exist");
        assert_eq!(hit.value, 1);

        assert!(cache.remove_if_expired(&"k", 250));
        assert!(cache.get_retained_cloned(&"k", 260, 0).is_none());
    }

    #[test]
    fn test_remove_expired_batch_and_sample_last_access() {
        let cache = TtlCache::with_capacity(8);
        cache.insert_or_update_with_meta("a", 1u32, 10, 20, 11);
        cache.insert_or_update_with_meta("b", 2u32, 10, 200, 12);
        cache.insert_or_update_with_meta("c", 3u32, 10, 15, 13);

        let removed = cache.remove_expired_batch(30, 10);
        assert_eq!(removed, 2);
        assert_eq!(cache.len(), 1);

        let sample = cache.sample_last_access(10);
        assert_eq!(sample.len(), 1);
        assert_eq!(sample[0].0, "b");
    }

    #[test]
    fn test_get_retained_cloned_refreshes_last_access_after_touch_interval() {
        // Arrange
        let cache = TtlCache::with_capacity(4);
        cache.insert_or_update_with_meta("k", 1u32, 10, 100, 10);

        // Act
        let hit = cache
            .get_retained_cloned(&"k", 25, 10)
            .expect("entry should exist");
        let (_, stored) = cache
            .iter_entries_cloned()
            .into_iter()
            .next()
            .expect("entry should remain cached");

        // Assert
        assert_eq!(hit.last_access_ms, 10);
        assert_eq!(stored.last_access_ms, 25);
    }

    #[test]
    fn test_get_retained_cloned_does_not_refresh_last_access_before_touch_interval() {
        // Arrange
        let cache = TtlCache::with_capacity(4);
        cache.insert_or_update_with_meta("k", 1u32, 10, 100, 10);

        // Act
        let _ = cache
            .get_retained_cloned(&"k", 15, 10)
            .expect("entry should exist");
        let (_, stored) = cache
            .iter_entries_cloned()
            .into_iter()
            .next()
            .expect("entry should remain cached");

        // Assert
        assert_eq!(stored.last_access_ms, 10);
    }

    #[test]
    fn test_get_retained_cloned_removes_expired_entry() {
        // Arrange
        let cache = TtlCache::with_capacity(4);
        cache.insert_or_update_with_meta("k", 1u32, 10, 20, 10);

        // Act
        let hit = cache.get_retained_cloned(&"k", 20, 10);

        // Assert
        assert!(hit.is_none());
        assert!(cache.is_empty());
    }

    #[test]
    fn test_get_retained_cloned_status_reports_expired_entry() {
        let cache = TtlCache::with_capacity(4);
        cache.insert_or_update_with_meta("k", 1u32, 10, 20, 10);

        let status = cache.get_retained_cloned_status(&"k", 20, 10);

        assert!(matches!(status, Some(TtlCacheLookup::Expired)));
        assert!(cache.is_empty());
    }

    #[test]
    fn test_insert_or_update_replaces_existing_entry_without_growing_cache() {
        // Arrange
        let cache = TtlCache::with_capacity(4);
        cache.insert_or_update_with_meta("k", 1u32, 10, 20, 11);

        // Act
        cache.insert_or_update_with_meta("k", 2u32, 30, 40, 31);
        let (_, stored) = cache
            .iter_entries_cloned()
            .into_iter()
            .next()
            .expect("entry should exist");

        // Assert
        assert_eq!(cache.len(), 1);
        assert_eq!(stored.value, 2);
        assert_eq!(stored.cache_time_ms, 30);
        assert_eq!(stored.expire_at_ms, 40);
        assert_eq!(stored.last_access_ms, 31);
    }

    #[test]
    fn test_atomic_len_and_clear_shrink_stay_consistent() {
        let cache = TtlCache::with_capacity(64);
        for i in 0..256u32 {
            cache.insert_or_update(format!("k-{i}"), i, 10, 100);
        }
        assert_eq!(cache.len(), 256);
        // Overwrite existing key must not increment length.
        cache.insert_or_update("k-0".to_string(), 999, 10, 100);
        assert_eq!(cache.len(), 256);
        assert!(cache.remove(&"k-1".to_string()));
        assert!(!cache.remove(&"k-1".to_string()));
        assert_eq!(cache.len(), 255);

        let s1 = cache.sample_last_access(32);
        let s2 = cache.sample_last_access(32);
        assert_eq!(s1.len(), 32);
        assert_eq!(s2.len(), 32);
        assert_ne!(s1, s2, "shard rotation should advance starting shard");

        cache.clear();
        assert_eq!(cache.len(), 0);
        assert!(cache.is_empty());
        assert_eq!(cache.map.capacity(), 0);
    }

    #[test]
    fn test_concurrent_insert_remove_clear_keeps_atomic_len_consistent() {
        let cache = TtlCache::with_capacity(32);
        std::thread::scope(|scope| {
            for worker in 0..4u32 {
                let cache = cache.clone();
                scope.spawn(move || {
                    for i in 0..500u32 {
                        let key = format!("w{worker}-k{}", i % 128);
                        cache.insert_or_update(key.clone(), i, 10, 100);
                        if i % 3 == 0 {
                            cache.remove(&key);
                        }
                        if worker == 0 && i % 100 == 0 {
                            cache.clear();
                        }
                    }
                });
            }
        });

        assert_eq!(cache.len(), cache.map.len());
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.map.len(), 0);
    }

    #[test]
    fn test_interleaved_sweeps_and_samples_cover_every_shard() {
        let cache = TtlCache::with_capacity(4096);
        for i in 0..4096u32 {
            cache.insert_or_update(i, i, 10, 1_000);
        }
        let shard_count = cache.map.shards().len();

        let mut sampled_shards = std::collections::HashSet::new();
        for _ in 0..shard_count {
            // Nothing has expired; the sweep only advances its own cursor.
            assert_eq!(cache.remove_expired_batch(20, 1), 0);
            let sample = cache.sample_last_access(1);
            sampled_shards.insert(cache.map.determine_map(&sample[0].0));
        }

        assert_eq!(
            sampled_shards.len(),
            shard_count,
            "eviction sampling must not skip shards when sweeps run in between"
        );
    }

    #[test]
    fn test_remove_expired_scan_bounds_inspected_and_removed_entries() {
        let cache = TtlCache::with_capacity(1024);
        for i in 0..1024u32 {
            cache.insert_or_update(i, i, 10, 15);
        }
        cache.insert_or_update(5000u32, 0, 10, 1_000);

        assert_eq!(cache.remove_expired_scan(20, 0, 100), 0);
        // Every entry is expired, so the scan window alone limits the work.
        assert_eq!(cache.remove_expired_scan(20, 10, 100), 10);
        // The removal batch limits it when the window is larger.
        assert_eq!(cache.remove_expired_scan(20, 1_000, 5), 5);
        assert_eq!(cache.len(), 1025 - 15);
        assert_eq!(cache.len(), cache.map.len());

        while cache.remove_expired_batch(20, 256) > 0 {}
        assert_eq!(cache.len(), 1);
        assert!(cache.map.contains_key(&5000));
    }

    // Cleanup loop used by dual_selector, ip_selector, rate_limiter and
    // reverse_lookup: `while cache.remove_expired_batch(now, n) > 0 {}`.
    #[test]
    fn test_drain_loop_removes_every_expired_entry_across_shards() {
        let cache = TtlCache::with_capacity(64);
        for i in 0..4000u32 {
            let expire_at = if i % 3 == 0 { 15 } else { 1_000 };
            cache.insert_or_update(i, i, 10, expire_at);
        }
        let expired = (0..4000u32).filter(|i| i % 3 == 0).count();

        let mut removed = 0usize;
        loop {
            let batch = cache.remove_expired_batch(20, 256);
            if batch == 0 {
                break;
            }
            removed += batch;
        }

        assert_eq!(removed, expired);
        assert_eq!(cache.len(), 4000 - expired);
        assert_eq!(cache.len(), cache.map.len());
        for i in 0..4000u32 {
            assert_eq!(cache.map.contains_key(&i), i % 3 != 0, "key {i}");
        }
    }

    // Size enforcement used by reverse_lookup (bounded overflow batches) and
    // ip_selector's probe cache (one sampled pass).
    #[test]
    fn test_sampled_overflow_eviction_keeps_len_exact() {
        let size = 1000usize;
        let cache = TtlCache::with_capacity(64);
        for i in 0..1500u32 {
            cache.insert_or_update_with_meta(i, i, 10, 10_000, u64::from(i));
        }

        while cache.len() > size {
            let overflow = cache.len().saturating_sub(size).min(256);
            let mut keys = cache.sample_last_access(overflow);
            keys.sort_unstable_by_key(|(_, last_access_ms)| *last_access_ms);
            for (key, _) in keys.into_iter().take(overflow) {
                cache.remove(&key);
            }
        }
        assert_eq!(cache.len(), size);
        assert_eq!(cache.len(), cache.map.len());

        for i in 1500..1700u32 {
            cache.insert_or_update_with_meta(i, i, 10, 10_000, u64::from(i));
        }
        let current = cache.len();
        let mut sample = cache.sample_last_access(current.min(4096));
        sample.sort_unstable_by_key(|(_, last_access_ms)| *last_access_ms);
        for (key, _) in sample.into_iter().take(current - size) {
            cache.remove(&key);
        }
        assert_eq!(cache.len(), size);
        assert_eq!(cache.len(), cache.map.len());
    }
}
