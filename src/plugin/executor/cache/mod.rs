// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! DNS response cache executor plugin.
//!
//! Provides an in-memory cache keyed by normalized query name + query context
//! (qtype/qclass/DO/CD and optional ECS scope). Cache entries expire by TTL and
//! are periodically cleaned up.
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ahash::AHashSet;
use async_trait::async_trait;
use serde::Deserialize;
use serde_yaml_ng::Value;
use tokio::sync::OnceCell;
use tracing::{Level, debug, event_enabled, warn};

use self::key::{CacheKey, build_cache_key as build_cache_key_internal};
use self::persistence::{dump_cache_to_file, load_cache_from_file};
use self::single_flight::{ColdFlight, ColdFlights};
use crate::config::types::PluginConfig;
use crate::core::context::DnsContext;
use crate::core::response::{ResponseDisposition, classify_response};
use crate::infra::cache::ttl::{TtlCache, TtlCacheLookup};
use crate::infra::clock::AppClock;
use crate::infra::error::{DnsError, Result};
use crate::infra::observability::metrics::{
    MetricLabel, MetricSample, MetricSink, MetricSource, register_metric_source,
    unregister_metric_source,
};
use crate::infra::task as task_center;
#[cfg(not(test))]
use crate::infra::task::spawn_fixed as spawn_fixed_maintenance;
// Unit tests each own a Tokio runtime; a process-global scheduler may otherwise
// die with another test or be stopped by its application-reload cleanup.
#[cfg(test)]
use crate::infra::task::spawn_fixed_isolated as spawn_fixed_maintenance;
use crate::plugin::executor::{ExecStep, Executor, ExecutorNext};
use crate::plugin::{Plugin, PluginFactory, UninitializedPlugin};
use crate::proto::{Message, RData};
use crate::{continue_next, plugin_factory};

#[cfg(feature = "api")]
mod api;
mod key;
mod persistence;
mod single_flight;

// Default cache size.
const DEFAULT_CACHE_SIZE: usize = 1024;
// Default cleanup interval (seconds).
const DEFAULT_CLEANUP_INTERVAL: u64 = 60;
// Default dump interval (seconds).
const DEFAULT_DUMP_INTERVAL: u64 = 600;
// Minimum key updates required to trigger periodic dump.
const MINIMUM_CHANGES_TO_DUMP: u64 = 1024;
// Default fallback TTL (seconds) for NXDOMAIN/NODATA without SOA.
const DEFAULT_NEGATIVE_TTL_WITHOUT_SOA: u32 = 60;
// Default max TTL (seconds) for negative cache entries.
const DEFAULT_MAX_NEGATIVE_TTL: u32 = 300;
// Adaptive minimum intervals for updating LRU timestamp on cache hit.
const TOUCH_INTERVAL_REFRESH_MS: u64 = 1000;
const TOUCH_LOW_OCCUPANCY_PERCENT: usize = 50;
const TOUCH_MEDIUM_OCCUPANCY_PERCENT: usize = 75;
const TOUCH_HIGH_OCCUPANCY_PERCENT: usize = 90;
const TOUCH_MEDIUM_INTERVAL_MS: u64 = 30_000;
const TOUCH_HIGH_INTERVAL_MS: u64 = 5_000;
const TOUCH_CRITICAL_INTERVAL_MS: u64 = 1_000;
const SMALL_CACHE_TOUCH_SIZE: usize = 4096;
const MEDIUM_CACHE_TOUCH_SIZE: usize = 32_768;

// Cleanup tuning.
const MAX_INITIAL_CACHE_CAPACITY: usize = 16_384;
const INLINE_MAINTENANCE_INTERVAL_MS: u64 = 1000;
const INLINE_EXPIRED_SWEEP_BATCH: usize = 512;
const INLINE_EVICTION_SAMPLE_SIZE: usize = 512;
const INLINE_EVICTION_MAX_BATCH: usize = 512;
const EVICT_HIGH_WATERMARK_PERCENT: usize = 95;
const EVICT_LOW_WATERMARK_PERCENT: usize = 85;
const EXPIRED_SWEEP_BATCH: usize = 2048;
const EXPIRED_SWEEP_ROUNDS: usize = 4;
const EXPIRED_SWEEP_MIN_LIMIT: usize = EXPIRED_SWEEP_BATCH * EXPIRED_SWEEP_ROUNDS;
const EXPIRED_SWEEP_MAX_LIMIT: usize = 65_536;
const EVICTION_SAMPLE_SIZE: usize = 4096;
const FULL_TRIM_CACHE_SIZE_LIMIT: usize = 100_000;
const LARGE_CACHE_EVICTION_MAX_BATCH: usize = 65_536;
const DEFAULT_LAZY_REFRESH_TIMEOUT: Duration = Duration::from_secs(5);
const COLD_INFLIGHT_WAIT_TIMEOUT: Duration = DEFAULT_LAZY_REFRESH_TIMEOUT;

#[allow(dead_code)]
#[derive(Clone, Debug, Deserialize)]
pub struct CacheConfig {
    /// Maximum number of entries allowed in the cache.
    size: Option<usize>,

    /// Optional override TTL (seconds) for newly cached responses.
    ///
    /// When set, this replaces computed positive/negative TTL.
    lazy_cache_ttl: Option<u32>,

    /// Optional path to persist cache contents.
    dump_file: Option<String>,

    /// Interval (seconds) for dumping cache contents to disk.
    dump_interval: Option<u64>,

    /// Whether to short-circuit the executor chain on cache hit.
    short_circuit: Option<bool>,

    /// Whether to cache negative responses (NXDOMAIN/NODATA).
    cache_negative: Option<bool>,

    /// Maximum TTL (seconds) for negative responses.
    max_negative_ttl: Option<u32>,

    /// Fallback TTL (seconds) when negative response has no SOA.
    ///
    /// If set to 0, negative response without SOA will not be cached.
    negative_ttl_without_soa: Option<u32>,

    /// Optional upper bound TTL (seconds) for positive responses.
    max_positive_ttl: Option<u32>,

    /// Optional lower bound TTL (seconds) for positive responses to be cached.
    min_positive_ttl: Option<u32>,

    /// Whether ECS scope is part of cache key.
    ///
    /// Default: false.
    ecs_in_key: Option<bool>,
}

type CacheMap = TtlCache<CacheKey, Arc<CacheItem>>;

#[derive(Debug, Clone)]
pub struct CacheItem {
    /// Cached DNS response message.
    resp: Message,

    /// TTL used for this cached entry (seconds).
    ttl: u32,

    /// Deadline when the response transitions from fresh to stale.
    fresh_until_ms: u64,

    /// Whether cache admission or persistence loading has already validated
    /// this response against its query key.
    validation: CacheEntryValidation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheEntryValidation {
    Validated,
    #[cfg_attr(not(test), allow(dead_code))]
    Unknown,
}

impl CacheItem {
    #[cfg_attr(not(test), allow(dead_code))]
    fn new(resp: Message, ttl: u32, fresh_until_ms: u64) -> Self {
        Self {
            resp,
            ttl,
            fresh_until_ms,
            validation: CacheEntryValidation::Unknown,
        }
    }

    fn new_validated(resp: Message, ttl: u32, fresh_until_ms: u64) -> Self {
        Self {
            resp,
            ttl,
            fresh_until_ms,
            validation: CacheEntryValidation::Validated,
        }
    }

    #[inline]
    fn is_validated(&self) -> bool {
        self.validation == CacheEntryValidation::Validated
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheHitKind {
    Fresh,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheMissKind {
    Miss,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheSkipReason {
    NoTtl,
    IncompleteAnswer,
    LowPositiveTtl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheTtlDecision {
    Cache(u32),
    Skip(CacheSkipReason),
}

#[derive(Debug, Clone)]
struct CacheLookup {
    key: CacheKey,
    hit_kind: Option<CacheHitKind>,
    miss_kind: Option<CacheMissKind>,
    refresh_entry: Option<CacheEntryIdentity>,
}

#[derive(Debug, Clone)]
struct CacheEntryIdentity {
    value: Arc<CacheItem>,
    cache_time_ms: u64,
    expire_at_ms: u64,
}

#[derive(Debug)]
struct CacheMetrics {
    tag: String,
    cache_map: OnceLock<CacheMap>,
    lookup_total: AtomicU64,
    fresh_hit_total: AtomicU64,
    stale_hit_total: AtomicU64,
    miss_total: AtomicU64,
    expired_total: AtomicU64,
    insert_total: AtomicU64,
    skip_truncated_total: AtomicU64,
    skip_no_ttl_total: AtomicU64,
    skip_incomplete_answer_total: AtomicU64,
    skip_low_positive_ttl_total: AtomicU64,
    lazy_refresh_started_total: AtomicU64,
    lazy_refresh_success_total: AtomicU64,
    lazy_refresh_failed_total: AtomicU64,
}

impl CacheMetrics {
    fn new(tag: String) -> Self {
        Self {
            tag,
            cache_map: OnceLock::new(),
            lookup_total: AtomicU64::new(0),
            fresh_hit_total: AtomicU64::new(0),
            stale_hit_total: AtomicU64::new(0),
            miss_total: AtomicU64::new(0),
            expired_total: AtomicU64::new(0),
            insert_total: AtomicU64::new(0),
            skip_truncated_total: AtomicU64::new(0),
            skip_no_ttl_total: AtomicU64::new(0),
            skip_incomplete_answer_total: AtomicU64::new(0),
            skip_low_positive_ttl_total: AtomicU64::new(0),
            lazy_refresh_started_total: AtomicU64::new(0),
            lazy_refresh_success_total: AtomicU64::new(0),
            lazy_refresh_failed_total: AtomicU64::new(0),
        }
    }

    fn set_cache_map(&self, cache_map: CacheMap) {
        let _ = self.cache_map.set(cache_map);
    }

    fn record_skip(&self, reason: CacheSkipReason) {
        match reason {
            CacheSkipReason::NoTtl => {
                self.skip_no_ttl_total.fetch_add(1, Ordering::Relaxed);
            }
            CacheSkipReason::IncompleteAnswer => {
                self.skip_incomplete_answer_total
                    .fetch_add(1, Ordering::Relaxed);
            }
            CacheSkipReason::LowPositiveTtl => {
                self.skip_low_positive_ttl_total
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl MetricSource for CacheMetrics {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn plugin_type(&self) -> &'static str {
        "cache"
    }

    fn collect(&self, sink: &mut dyn MetricSink) {
        let base = [MetricLabel::new("plugin_tag", self.tag.as_str())];
        sink.emit(MetricSample::counter(
            "cache_lookup_total",
            "Total cache lookups with a cacheable request key.",
            &base,
            self.lookup_total.load(Ordering::Relaxed),
        ));
        let fresh = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("kind", "fresh"),
        ];
        sink.emit(MetricSample::counter(
            "cache_hit_total",
            "Total cache hits by freshness kind.",
            &fresh,
            self.fresh_hit_total.load(Ordering::Relaxed),
        ));
        let stale = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("kind", "stale"),
        ];
        sink.emit(MetricSample::counter(
            "cache_hit_total",
            "Total cache hits by freshness kind.",
            &stale,
            self.stale_hit_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "cache_miss_total",
            "Total cache misses.",
            &base,
            self.miss_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "cache_expired_total",
            "Total cache lookups that found and removed expired entries.",
            &base,
            self.expired_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "cache_insert_total",
            "Total cache entry inserts or updates.",
            &base,
            self.insert_total.load(Ordering::Relaxed),
        ));
        let skip_truncated = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("reason", "truncated"),
        ];
        sink.emit(MetricSample::counter(
            "cache_skip_total",
            "Total responses skipped by cache write policy.",
            &skip_truncated,
            self.skip_truncated_total.load(Ordering::Relaxed),
        ));
        let skip_no_ttl = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("reason", "no_ttl"),
        ];
        sink.emit(MetricSample::counter(
            "cache_skip_total",
            "Total responses skipped by cache write policy.",
            &skip_no_ttl,
            self.skip_no_ttl_total.load(Ordering::Relaxed),
        ));
        let skip_incomplete_answer = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("reason", "incomplete_answer"),
        ];
        sink.emit(MetricSample::counter(
            "cache_skip_total",
            "Total responses skipped by cache write policy.",
            &skip_incomplete_answer,
            self.skip_incomplete_answer_total.load(Ordering::Relaxed),
        ));
        let skip_low_positive_ttl = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("reason", "low_positive_ttl"),
        ];
        sink.emit(MetricSample::counter(
            "cache_skip_total",
            "Total responses skipped by cache write policy.",
            &skip_low_positive_ttl,
            self.skip_low_positive_ttl_total.load(Ordering::Relaxed),
        ));
        let lazy_started = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("result", "started"),
        ];
        sink.emit(MetricSample::counter(
            "cache_lazy_refresh_total",
            "Total lazy refresh attempts by result.",
            &lazy_started,
            self.lazy_refresh_started_total.load(Ordering::Relaxed),
        ));
        let lazy_success = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("result", "success"),
        ];
        sink.emit(MetricSample::counter(
            "cache_lazy_refresh_total",
            "Total lazy refresh attempts by result.",
            &lazy_success,
            self.lazy_refresh_success_total.load(Ordering::Relaxed),
        ));
        let lazy_failed = [
            MetricLabel::new("plugin_tag", self.tag.as_str()),
            MetricLabel::new("result", "failed"),
        ];
        sink.emit(MetricSample::counter(
            "cache_lazy_refresh_total",
            "Total lazy refresh attempts by result.",
            &lazy_failed,
            self.lazy_refresh_failed_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::gauge(
            "cache_entry_count",
            "Current number of cache entries.",
            &base,
            self.cache_map
                .get()
                .map(|cache_map| cache_map.len() as u64)
                .unwrap_or(0),
        ));
    }
}

/// DNS response cache executor.
#[derive(Debug)]
pub struct Cache {
    /// Thread-safe cache map shared across tasks.
    cache_map: OnceCell<CacheMap>,

    /// Plugin identifier.
    tag: String,

    /// Whether to cache negative responses (NXDOMAIN/NODATA).
    cache_negative: bool,

    /// Maximum TTL (seconds) for negative responses.
    max_negative_ttl: u32,

    /// Fallback TTL (seconds) when negative response has no SOA.
    ///
    /// If set to 0, negative response without SOA will not be cached.
    negative_ttl_without_soa: u32,

    /// Maximum number of entries allowed in the cache.
    cache_size: usize,

    /// Cache configuration parameters.
    config: CacheConfig,

    /// Whether to short-circuit the executor chain on cache hit.
    short_circuit: bool,

    /// Whether to include ECS scope in cache key.
    ecs_in_key: bool,

    /// Number of cache entry updates since last dump.
    updated_keys: Arc<AtomicU64>,

    /// Low-overhead cache metrics.
    metrics: Arc<CacheMetrics>,

    /// Created only by on_ready after the owning startup operation succeeds.
    dump_task_handle: Mutex<Option<task_center::ManagedTaskHandle>>,

    /// Successful activation, also retained for the final shutdown dump. The
    /// flag makes repeated notifications harmless even if scheduling fails.
    persistence_ready: AtomicBool,

    /// Set during init only after the dump is absent or completely restored
    /// and pruned. I/O/decode failure protects the original file for this
    /// instance's lifetime; readiness and API imports cannot lift protection.
    persistence_writable: bool,

    /// Periodic cleanup task handle.
    cleanup_task_handle: Mutex<Option<task_center::ManagedTaskHandle>>,

    /// Deduplicates background refreshes for stale lazy cache hits.
    lazy_refresh_inflight: Arc<Mutex<AHashSet<CacheKey>>>,

    /// Coalesces concurrent cold-start cache misses for the same key.
    cold_flights: ColdFlights,

    /// Next timestamp when an inline write-side maintenance pass may run.
    next_inline_maintenance_ms: AtomicU64,

    /// Cached hit-side last-access touch interval.
    touch_interval_ms: AtomicU64,

    /// Next timestamp when the hit-side touch interval may be recomputed.
    next_touch_interval_refresh_ms: AtomicU64,
}

impl Cache {
    fn spawn_dump_task(
        &self,
        cache_map: CacheMap,
        dump_path: String,
        dump_interval: u64,
        updated_keys: Arc<AtomicU64>,
    ) -> Result<task_center::ManagedTaskHandle> {
        spawn_fixed_maintenance(
            format!("cache:{}:dump", self.tag),
            Duration::from_secs(dump_interval),
            task_center::TaskOptions::default(),
            move |_| {
                let cache_map = cache_map.clone();
                let dump_path = dump_path.clone();
                let updated_keys = updated_keys.clone();
                async move {
                    // Creation requires both successful restoration in init
                    // and runtime activation. No per-tick startup checks or
                    // request-path synchronization are needed.
                    let changed = updated_keys.swap(0, Ordering::Relaxed);
                    if changed < MINIMUM_CHANGES_TO_DUMP {
                        // Keep sparse updates accumulated so low-write
                        // workloads still persist
                        // eventually without triggering dump every interval.
                        if changed > 0 {
                            updated_keys.fetch_add(changed, Ordering::Relaxed);
                        }
                        return;
                    }
                    if let Err(e) = dump_cache_to_file(&cache_map, &dump_path).await {
                        warn!("Failed to dump cache to {}: {}", dump_path, e);
                    }
                }
            },
        )
    }

    fn spawn_cleanup_task(
        &self,
        cache_map: CacheMap,
        cache_size: usize,
    ) -> Result<task_center::ManagedTaskHandle> {
        spawn_fixed_maintenance(
            format!("cache:{}:cleanup", self.tag),
            Duration::from_secs(DEFAULT_CLEANUP_INTERVAL),
            task_center::TaskOptions::default(),
            move |_| {
                let cache_map = cache_map.clone();
                async move {
                    let stats = Cache::prune_cache_periodic(
                        &cache_map,
                        cache_size,
                        AppClock::elapsed_millis(),
                    );
                    if stats.expired_removed > 0 {
                        debug!("Cleaned {} expired cache entries", stats.expired_removed);
                    }
                    if stats.evicted > 0 {
                        warn!(
                            "LRU eviction: removed {} items, cache size {} -> {}",
                            stats.evicted, stats.before_len, stats.after_len
                        );
                    }
                }
            },
        )
    }

    #[inline]
    fn initial_cache_capacity(cache_size: usize) -> usize {
        cache_size.clamp(1, MAX_INITIAL_CACHE_CAPACITY)
    }

    #[inline]
    fn adaptive_touch_interval_ms(cache_len: usize, cache_size: usize) -> u64 {
        let occupancy_percent = cache_len.saturating_mul(100) / cache_size.max(1);
        let interval = if occupancy_percent < TOUCH_LOW_OCCUPANCY_PERCENT {
            0
        } else if occupancy_percent < TOUCH_MEDIUM_OCCUPANCY_PERCENT {
            TOUCH_MEDIUM_INTERVAL_MS
        } else if occupancy_percent < TOUCH_HIGH_OCCUPANCY_PERCENT {
            TOUCH_HIGH_INTERVAL_MS
        } else {
            TOUCH_CRITICAL_INTERVAL_MS
        };

        Self::scale_touch_interval_ms(interval, cache_size)
    }

    #[inline]
    fn scale_touch_interval_ms(interval_ms: u64, cache_size: usize) -> u64 {
        if interval_ms == 0 {
            return 0;
        }

        if cache_size <= SMALL_CACHE_TOUCH_SIZE {
            return (interval_ms / 4).max(TOUCH_CRITICAL_INTERVAL_MS);
        }
        if cache_size <= MEDIUM_CACHE_TOUCH_SIZE {
            return (interval_ms / 2).max(TOUCH_CRITICAL_INTERVAL_MS);
        }

        interval_ms
    }

    #[inline]
    fn current_touch_interval_ms(&self, cache_map: &CacheMap, now: u64) -> u64 {
        let cached = self.touch_interval_ms.load(Ordering::Relaxed);
        let next_refresh = self.next_touch_interval_refresh_ms.load(Ordering::Relaxed);
        if now < next_refresh {
            return cached;
        }

        let new_next_refresh = now.saturating_add(TOUCH_INTERVAL_REFRESH_MS);
        if self
            .next_touch_interval_refresh_ms
            .compare_exchange(
                next_refresh,
                new_next_refresh,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return cached;
        }

        let interval = Self::adaptive_touch_interval_ms(cache_map.len(), self.cache_size);
        self.touch_interval_ms.store(interval, Ordering::Relaxed);
        interval
    }

    #[inline]
    fn periodic_expired_sweep_limit(cache_size: usize) -> usize {
        cache_size.clamp(EXPIRED_SWEEP_MIN_LIMIT, EXPIRED_SWEEP_MAX_LIMIT)
    }

    #[inline]
    fn periodic_eviction_limit(cache_size: usize, evict_target: usize) -> usize {
        if cache_size <= FULL_TRIM_CACHE_SIZE_LIMIT {
            evict_target
        } else {
            evict_target.min(LARGE_CACHE_EVICTION_MAX_BATCH)
        }
    }

    fn remove_expired_with_limit(
        cache_map: &CacheMap,
        now: u64,
        limit: usize,
        batch: usize,
    ) -> usize {
        if limit == 0 || batch == 0 {
            return 0;
        }

        let mut removed_total = 0usize;
        while removed_total < limit {
            let current_batch = (limit - removed_total).min(batch);
            let removed = cache_map.remove_expired_batch(now, current_batch);
            removed_total += removed;
            if removed < current_batch {
                break;
            }
        }
        removed_total
    }

    fn evict_lru_sampled(cache_map: &CacheMap, evict_target: usize, sample_size: usize) -> usize {
        if evict_target == 0 || sample_size == 0 {
            return 0;
        }

        let mut evicted_total = 0usize;
        while evicted_total < evict_target {
            let mut sample = cache_map.sample_last_access(sample_size);
            if sample.is_empty() {
                break;
            }

            // Approximate LRU: sort sampled keys by last-access and evict
            // oldest subset.
            sample.sort_unstable_by_key(|(_, last)| *last);
            let wanted = (evict_target - evicted_total).min(sample.len());
            let mut evicted_batch = 0usize;
            for (key, _) in sample.into_iter().take(wanted) {
                if cache_map.remove(&key) {
                    evicted_batch += 1;
                }
            }

            if evicted_batch == 0 {
                break;
            }
            evicted_total += evicted_batch;
        }
        evicted_total
    }

    fn prune_cache_periodic(cache_map: &CacheMap, cache_size: usize, now: u64) -> CachePruneStats {
        let before_len = cache_map.len();
        let expired_removed = Self::remove_expired_with_limit(
            cache_map,
            now,
            Self::periodic_expired_sweep_limit(cache_size),
            EXPIRED_SWEEP_BATCH,
        );

        let current_size = cache_map.len();
        let high_watermark = cache_size
            .saturating_mul(EVICT_HIGH_WATERMARK_PERCENT)
            .saturating_div(100)
            .max(1);

        let evicted = if current_size > high_watermark {
            let low_watermark = cache_size
                .saturating_mul(EVICT_LOW_WATERMARK_PERCENT)
                .saturating_div(100)
                .max(1);
            let target_size = low_watermark.min(current_size);
            let evict_target = current_size.saturating_sub(target_size);
            Self::evict_lru_sampled(
                cache_map,
                Self::periodic_eviction_limit(cache_size, evict_target),
                EVICTION_SAMPLE_SIZE,
            )
        } else {
            0
        };

        CachePruneStats {
            before_len,
            after_len: cache_map.len(),
            expired_removed,
            evicted,
        }
    }

    fn prune_cache_after_load(
        cache_map: &CacheMap,
        cache_size: usize,
        now: u64,
    ) -> CachePruneStats {
        let before_len = cache_map.len();
        let expired_removed =
            Self::remove_expired_with_limit(cache_map, now, before_len, EXPIRED_SWEEP_BATCH);

        let current_size = cache_map.len();
        let evicted = if current_size > cache_size {
            Self::evict_lru_sampled(
                cache_map,
                current_size.saturating_sub(cache_size),
                EVICTION_SAMPLE_SIZE,
            )
        } else {
            0
        };

        CachePruneStats {
            before_len,
            after_len: cache_map.len(),
            expired_removed,
            evicted,
        }
    }

    fn prune_cache_after_insert(
        cache_map: &CacheMap,
        cache_size: usize,
        now: u64,
    ) -> CachePruneStats {
        let before_len = cache_map.len();
        let expired_removed = Self::remove_expired_with_limit(
            cache_map,
            now,
            INLINE_EXPIRED_SWEEP_BATCH,
            INLINE_EXPIRED_SWEEP_BATCH,
        );

        let current_size = cache_map.len();
        let evicted = if current_size > cache_size {
            let evict_target = current_size
                .saturating_sub(cache_size)
                .min(INLINE_EVICTION_MAX_BATCH);
            Self::evict_lru_sampled(cache_map, evict_target, INLINE_EVICTION_SAMPLE_SIZE)
        } else {
            0
        };

        CachePruneStats {
            before_len,
            after_len: cache_map.len(),
            expired_removed,
            evicted,
        }
    }

    fn maybe_prune_after_insert(&self, cache_map: &CacheMap, now: u64) {
        if cache_map.len() <= self.cache_size {
            return;
        }

        let next_due = self.next_inline_maintenance_ms.load(Ordering::Relaxed);
        if now < next_due {
            return;
        }

        let new_next_due = now.saturating_add(INLINE_MAINTENANCE_INTERVAL_MS);
        if self
            .next_inline_maintenance_ms
            .compare_exchange(next_due, new_next_due, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }

        let stats = Self::prune_cache_after_insert(cache_map, self.cache_size, now);
        if stats.total_removed() > 0 {
            debug!(
                expired_removed = stats.expired_removed,
                evicted = stats.evicted,
                before = stats.before_len,
                after = stats.after_len,
                "Pruned cache after insert"
            );
        }
    }

    #[inline]
    fn build_cache_key(context: &mut DnsContext, ecs_in_key: bool) -> Option<CacheKey> {
        build_cache_key_internal(context, ecs_in_key)
    }

    #[inline]
    fn restore_cached_message(item: &CacheItem, request_id: u16, remaining_ttl: u32) -> Message {
        item.resp
            .clone_with_id_and_record_ttl(request_id, remaining_ttl)
    }

    #[inline]
    fn stale_reply_ttl(&self, item: &CacheItem) -> u32 {
        self.config
            .lazy_cache_ttl
            .map(|ttl| ttl.min(item.ttl))
            .unwrap_or(item.ttl)
    }

    #[inline]
    fn compute_fresh_until_ms(now: u64, ttl: u32) -> u64 {
        now.saturating_add(u64::from(ttl) * 1000)
    }

    #[inline]
    fn compute_expire_time(&self, now: u64, ttl: u32, enable_lazy: bool) -> u64 {
        if enable_lazy && let Some(lazy_ttl) = self.config.lazy_cache_ttl {
            return now.saturating_add(u64::from(ttl.max(lazy_ttl)) * 1000);
        }
        Self::compute_fresh_until_ms(now, ttl)
    }

    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    fn try_cache_hit(&self, context: &mut DnsContext, cache_map: &CacheMap) -> Option<CacheLookup> {
        self.try_cache_hit_with_metrics(context, cache_map, true)
    }

    #[inline]
    #[hotpath::measure]
    fn try_cache_hit_with_metrics(
        &self,
        context: &mut DnsContext,
        cache_map: &CacheMap,
        record_miss_immediately: bool,
    ) -> Option<CacheLookup> {
        let key = Self::build_cache_key(context, self.ecs_in_key)?;
        self.metrics.lookup_total.fetch_add(1, Ordering::Relaxed);

        let now = AppClock::elapsed_millis();
        let touch_interval_ms = self.current_touch_interval_ms(cache_map, now);

        match cache_map.get_retained_cloned_status(&key, now, touch_interval_ms) {
            Some(TtlCacheLookup::Hit(item)) => {
                let invalid_disposition = if item.value.is_validated() {
                    None
                } else {
                    let disposition = response_disposition_for_cache(&item.value.resp, &key);
                    (!is_cache_disposition_valid(disposition)).then_some(disposition)
                };
                if let Some(disposition) = invalid_disposition {
                    if cache_map.remove_if(&key, |existing| {
                        existing.cache_time_ms == item.cache_time_ms
                            && existing.expire_at_ms == item.expire_at_ms
                            && Arc::ptr_eq(&existing.value, &item.value)
                    }) {
                        self.updated_keys.fetch_add(1, Ordering::Relaxed);
                        self.metrics
                            .record_skip(cache_skip_reason_for_disposition(disposition));
                        debug!(
                            "evicted invalid cache entry: domain={}, type={:?}, class={:?}, do={}, cd={}, ecs={}",
                            key.domain,
                            key.record_type,
                            key.dns_class,
                            key.do_bit,
                            key.cd_bit,
                            key.ecs_scope.is_some()
                        );
                    }
                } else if now < item.value.fresh_until_ms {
                    self.metrics.fresh_hit_total.fetch_add(1, Ordering::Relaxed);
                    let remaining_ttl = item
                        .value
                        .fresh_until_ms
                        .saturating_sub(now)
                        .saturating_div(1000) as u32;
                    let resp = Self::restore_cached_message(
                        &item.value,
                        context.request.id(),
                        remaining_ttl,
                    );
                    context.set_response(resp);

                    debug!(
                        "cache hit: domain={}, type={:?}, class={:?}, do={}, cd={}, ecs={}, kind=fresh",
                        key.domain,
                        key.record_type,
                        key.dns_class,
                        key.do_bit,
                        key.cd_bit,
                        key.ecs_scope.is_some()
                    );
                    return Some(CacheLookup {
                        key,
                        hit_kind: Some(CacheHitKind::Fresh),
                        miss_kind: None,
                        refresh_entry: None,
                    });
                } else if self.config.lazy_cache_ttl.is_some() && now < item.expire_at_ms {
                    let refresh_entry = CacheEntryIdentity {
                        value: item.value.clone(),
                        cache_time_ms: item.cache_time_ms,
                        expire_at_ms: item.expire_at_ms,
                    };
                    self.metrics.stale_hit_total.fetch_add(1, Ordering::Relaxed);
                    let resp = Self::restore_cached_message(
                        &item.value,
                        context.request.id(),
                        self.stale_reply_ttl(&item.value),
                    );
                    context.set_response(resp);

                    debug!(
                        "cache hit: domain={}, type={:?}, class={:?}, do={}, cd={}, ecs={}, kind=stale",
                        key.domain,
                        key.record_type,
                        key.dns_class,
                        key.do_bit,
                        key.cd_bit,
                        key.ecs_scope.is_some()
                    );
                    return Some(CacheLookup {
                        key,
                        hit_kind: Some(CacheHitKind::Stale),
                        miss_kind: None,
                        refresh_entry: Some(refresh_entry),
                    });
                }
            }
            Some(TtlCacheLookup::Expired) => {
                if record_miss_immediately {
                    self.metrics.expired_total.fetch_add(1, Ordering::Relaxed);
                }
                debug!(
                    "cache expired: domain={}, type={:?}, class={:?}, do={}, cd={}, ecs={}",
                    key.domain,
                    key.record_type,
                    key.dns_class,
                    key.do_bit,
                    key.cd_bit,
                    key.ecs_scope.is_some()
                );
                return Some(CacheLookup {
                    key,
                    hit_kind: None,
                    miss_kind: Some(CacheMissKind::Expired),
                    refresh_entry: None,
                });
            }
            None => {}
        }

        let miss_kind = if cache_map.remove_if_expired(&key, now) {
            if record_miss_immediately {
                self.metrics.expired_total.fetch_add(1, Ordering::Relaxed);
            }
            debug!(
                "cache expired: domain={}, type={:?}, class={:?}, do={}, cd={}, ecs={}",
                key.domain,
                key.record_type,
                key.dns_class,
                key.do_bit,
                key.cd_bit,
                key.ecs_scope.is_some()
            );
            CacheMissKind::Expired
        } else {
            if record_miss_immediately {
                self.metrics.miss_total.fetch_add(1, Ordering::Relaxed);
            }
            debug!(
                "cache miss: domain={}, type={:?}, class={:?}, do={}, cd={}, ecs={}",
                key.domain,
                key.record_type,
                key.dns_class,
                key.do_bit,
                key.cd_bit,
                key.ecs_scope.is_some()
            );
            CacheMissKind::Miss
        };

        Some(CacheLookup {
            key,
            hit_kind: None,
            miss_kind: Some(miss_kind),
            refresh_entry: None,
        })
    }

    #[inline]
    fn record_miss_metric(&self, miss_kind: Option<CacheMissKind>) {
        match miss_kind {
            Some(CacheMissKind::Expired) => {
                self.metrics.expired_total.fetch_add(1, Ordering::Relaxed);
            }
            Some(CacheMissKind::Miss) => {
                self.metrics.miss_total.fetch_add(1, Ordering::Relaxed);
            }
            None => {}
        }
    }

    #[inline]
    fn should_short_circuit(&self, cache_hit: bool) -> bool {
        if !cache_hit || !self.short_circuit {
            return false;
        }

        if event_enabled!(Level::DEBUG) {
            debug!("cache short-circuit hit");
        }

        true
    }

    #[inline]
    fn compute_positive_ttl_for_disposition(
        &self,
        response: &Message,
        disposition: ResponseDisposition,
    ) -> CacheTtlDecision {
        if !disposition.is_complete_positive() {
            return CacheTtlDecision::Skip(CacheSkipReason::NoTtl);
        }

        let Some(ttl) = response.min_answer_ttl() else {
            return CacheTtlDecision::Skip(CacheSkipReason::NoTtl);
        };
        let ttl = if let Some(max) = self.config.max_positive_ttl {
            ttl.min(max)
        } else {
            ttl
        };

        if ttl == 0 {
            return CacheTtlDecision::Skip(CacheSkipReason::NoTtl);
        }

        if let Some(min) = self.config.min_positive_ttl
            && ttl < min
        {
            return CacheTtlDecision::Skip(CacheSkipReason::LowPositiveTtl);
        }

        CacheTtlDecision::Cache(ttl)
    }

    #[inline]
    fn compute_negative_ttl_for_disposition(
        &self,
        response: &Message,
        key: &CacheKey,
        disposition: ResponseDisposition,
    ) -> Option<u32> {
        if !self.cache_negative {
            return None;
        }

        disposition.negative_kind()?;

        let mut ttl = if let Some(soa_ttl) = negative_ttl_from_soa_for_key(response, key) {
            soa_ttl
        } else {
            self.negative_ttl_without_soa
        };

        if let Some(answer_ttl) = min_answer_ttl_for_key(response, key) {
            ttl = ttl.min(answer_ttl);
        }
        ttl = ttl.min(self.max_negative_ttl);

        if ttl == 0 { None } else { Some(ttl) }
    }

    #[inline]
    fn compute_cache_ttl_for_disposition(
        &self,
        response: &Message,
        key: &CacheKey,
        disposition: ResponseDisposition,
    ) -> CacheTtlDecision {
        match disposition {
            ResponseDisposition::CompletePositive => {
                self.compute_positive_ttl_for_disposition(response, disposition)
            }
            ResponseDisposition::DefinitiveNegative(_) => self
                .compute_negative_ttl_for_disposition(response, key, disposition)
                .map(CacheTtlDecision::Cache)
                .unwrap_or(CacheTtlDecision::Skip(CacheSkipReason::NoTtl)),
            ResponseDisposition::IncompleteAlias => {
                CacheTtlDecision::Skip(CacheSkipReason::IncompleteAnswer)
            }
            ResponseDisposition::Other => CacheTtlDecision::Skip(CacheSkipReason::NoTtl),
        }
    }

    #[cfg(test)]
    fn compute_negative_ttl(&self, response: &Message, key: &CacheKey) -> Option<u32> {
        let disposition = response_disposition_for_cache(response, key);
        self.compute_negative_ttl_for_disposition(response, key, disposition)
    }

    #[cfg(test)]
    fn compute_cache_ttl(&self, response: &Message, key: &CacheKey) -> CacheTtlDecision {
        let disposition = response_disposition_for_cache(response, key);
        self.compute_cache_ttl_for_disposition(response, key, disposition)
    }

    #[inline]
    #[hotpath::measure]
    fn update_cache_entry(
        &self,
        cache_map: &CacheMap,
        key: CacheKey,
        response: Message,
        ttl: u32,
        disposition: ResponseDisposition,
    ) {
        let now = AppClock::elapsed_millis();
        let fresh_until_ms = Self::compute_fresh_until_ms(now, ttl);
        let enable_lazy =
            self.config.lazy_cache_ttl.is_some() && disposition.is_complete_positive();
        let expire_time = self.compute_expire_time(now, ttl, enable_lazy);
        let item = CacheItem::new_validated(response, ttl, fresh_until_ms);
        debug!(
            "cached: domain={}, type={:?}, class={:?}, ttl={}",
            key.domain, key.record_type, key.dns_class, ttl
        );
        cache_map.insert_or_update(key, Arc::new(item), now, expire_time);
        self.updated_keys.fetch_add(1, Ordering::Relaxed);
        self.metrics.insert_total.fetch_add(1, Ordering::Relaxed);
        self.maybe_prune_after_insert(cache_map, now);
    }

    fn try_cache_hit_after_inflight(
        &self,
        context: &mut DnsContext,
        cache_map: &CacheMap,
        key: &CacheKey,
    ) -> bool {
        let now = AppClock::elapsed_millis();
        let touch_interval_ms = self.current_touch_interval_ms(cache_map, now);
        let Some(TtlCacheLookup::Hit(item)) =
            cache_map.get_retained_cloned_status(key, now, touch_interval_ms)
        else {
            return false;
        };
        if now >= item.value.fresh_until_ms {
            return false;
        }
        self.metrics.fresh_hit_total.fetch_add(1, Ordering::Relaxed);
        let remaining_ttl = item
            .value
            .fresh_until_ms
            .saturating_sub(now)
            .saturating_div(1000) as u32;
        let resp = Self::restore_cached_message(&item.value, context.request.id(), remaining_ttl);
        context.set_response(resp);
        true
    }

    fn try_start_lazy_refresh(
        &self,
        key: &CacheKey,
        refresh_entry: &CacheEntryIdentity,
        cache_map: &CacheMap,
        context: &DnsContext,
        next: Option<&ExecutorNext>,
    ) {
        let Some(next) = next.cloned() else {
            return;
        };

        {
            let mut inflight = self
                .lazy_refresh_inflight
                .lock()
                .expect("lazy_refresh_inflight poisoned");
            if !inflight.insert(key.clone()) {
                return;
            }
        }
        self.metrics
            .lazy_refresh_started_total
            .fetch_add(1, Ordering::Relaxed);

        let key = key.clone();
        let refresh_entry = refresh_entry.clone();
        let cache_map = cache_map.clone();
        let inflight = self.lazy_refresh_inflight.clone();
        let mut sub_ctx = context.copy_for_subquery();
        sub_ctx.clear_response();
        let lazy_cache_ttl = self.config.lazy_cache_ttl;
        let max_positive_ttl = self.config.max_positive_ttl;
        let min_positive_ttl = self.config.min_positive_ttl;
        let cache_negative = self.cache_negative;
        let max_negative_ttl = self.max_negative_ttl;
        let negative_ttl_without_soa = self.negative_ttl_without_soa;
        let updated_keys = self.updated_keys.clone();
        let metrics = self.metrics.clone();

        tokio::spawn(async move {
            let refresh = tokio::time::timeout(DEFAULT_LAZY_REFRESH_TIMEOUT, async {
                let _ = next.next(&mut sub_ctx).await?;
                Ok::<Option<Message>, DnsError>(sub_ctx.response().cloned())
            })
            .await;

            match refresh {
                Ok(Ok(Some(response))) if !response.truncated() => {
                    let (ttl, disposition) = compute_cache_ttl_with_policy(
                        &response,
                        &key,
                        max_positive_ttl,
                        min_positive_ttl,
                        cache_negative,
                        max_negative_ttl,
                        negative_ttl_without_soa,
                    );
                    if let CacheTtlDecision::Cache(ttl) = ttl {
                        let now = AppClock::elapsed_millis();
                        let fresh_until_ms = Cache::compute_fresh_until_ms(now, ttl);
                        let enable_lazy =
                            lazy_cache_ttl.is_some() && disposition.is_complete_positive();
                        let expire_at_ms = if enable_lazy {
                            now.saturating_add(
                                u64::from(ttl.max(lazy_cache_ttl.unwrap_or(ttl))) * 1000,
                            )
                        } else {
                            fresh_until_ms
                        };
                        cache_map.insert_or_update(
                            key.clone(),
                            Arc::new(CacheItem::new_validated(response, ttl, fresh_until_ms)),
                            now,
                            expire_at_ms,
                        );
                        updated_keys.fetch_add(1, Ordering::Relaxed);
                        metrics.insert_total.fetch_add(1, Ordering::Relaxed);
                        metrics
                            .lazy_refresh_success_total
                            .fetch_add(1, Ordering::Relaxed);
                    } else {
                        if let CacheTtlDecision::Skip(reason) = ttl {
                            if reason == CacheSkipReason::LowPositiveTtl
                                && cache_map.remove_if(&key, |existing| {
                                    existing.cache_time_ms == refresh_entry.cache_time_ms
                                        && existing.expire_at_ms == refresh_entry.expire_at_ms
                                        && Arc::ptr_eq(&existing.value, &refresh_entry.value)
                                })
                            {
                                updated_keys.fetch_add(1, Ordering::Relaxed);
                                debug!(
                                    "evicted stale lazy cache entry after low positive TTL refresh: domain={}, type={:?}, class={:?}",
                                    key.domain, key.record_type, key.dns_class
                                );
                            }
                            metrics.record_skip(reason);
                        }
                        metrics
                            .lazy_refresh_failed_total
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                Ok(Ok(_)) => {
                    metrics
                        .lazy_refresh_failed_total
                        .fetch_add(1, Ordering::Relaxed);
                }
                Ok(Err(err)) => {
                    metrics
                        .lazy_refresh_failed_total
                        .fetch_add(1, Ordering::Relaxed);
                    warn!("lazy cache refresh failed for {}: {}", key.domain, err);
                }
                Err(_) => {
                    metrics
                        .lazy_refresh_failed_total
                        .fetch_add(1, Ordering::Relaxed);
                    warn!("lazy cache refresh timed out for {}", key.domain);
                }
            }

            inflight
                .lock()
                .expect("lazy_refresh_inflight poisoned")
                .remove(&key);
        });
    }
}

#[async_trait]
impl Plugin for Cache {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
        let cache_map = CacheMap::with_capacity(Self::initial_cache_capacity(self.cache_size));

        let _ = self.cache_map.set(cache_map.clone());
        self.metrics.set_cache_map(cache_map.clone());

        #[cfg(feature = "api")]
        api::register(
            &self.tag,
            cache_map.clone(),
            self.ecs_in_key,
            self.cache_size,
        )?;
        register_metric_source(self.metrics.clone())?;

        if let Some(dump_file) = &self.config.dump_file {
            // Await asynchronous file I/O before exposing this cache. Restoring
            // in the background would allow old dump entries to overwrite new
            // DNS answers or refill a cache that the API had explicitly
            // flushed.
            self.persistence_writable = match load_cache_from_file(
                &cache_map,
                dump_file,
                self.ecs_in_key,
            )
            .await
            {
                Ok(_) => {
                    Self::prune_cache_after_load(
                        &cache_map,
                        self.cache_size,
                        AppClock::elapsed_millis(),
                    );
                    true
                }
                Err(error) => {
                    warn!(plugin = %self.tag, file = %dump_file, %error,
                        "Cache dump loading failed; automatic persistence disabled until reload or restart");
                    false
                }
            };
        }

        let cleanup_task_handle = match self.spawn_cleanup_task(cache_map, self.cache_size) {
            Ok(handle) => handle,
            Err(error) => {
                unregister_metric_source(&self.tag);
                return Err(error);
            }
        };
        *self
            .cleanup_task_handle
            .lock()
            .expect("cleanup_task_handle poisoned") = Some(cleanup_task_handle);
        Ok(())
    }

    fn on_ready(&self) {
        // Schedule writes only after the entire runtime has started. Keep a
        // separate startup bit for the final dump, even if optional periodic
        // task registration fails. Failed candidates never receive this hook.
        if self.persistence_ready.swap(true, Ordering::AcqRel) || !self.persistence_writable {
            return;
        }
        if let Some(dump_file) = &self.config.dump_file
            && let Some(cache_map) = self.cache_map.get()
        {
            let dump_interval = self.config.dump_interval.unwrap_or(DEFAULT_DUMP_INTERVAL);
            match self.spawn_dump_task(
                cache_map.clone(),
                dump_file.clone(),
                dump_interval,
                self.updated_keys.clone(),
            ) {
                Ok(handle) => {
                    *self
                        .dump_task_handle
                        .lock()
                        .expect("dump_task_handle poisoned") = Some(handle);
                }
                Err(error) => {
                    // Readiness cannot fail after the application has started.
                    // DNS service and a valid final shutdown dump remain
                    // usable.
                    warn!(plugin = %self.tag, %error, "Failed to start periodic cache dump task");
                }
            }
        }
    }

    async fn destroy(&self) -> Result<()> {
        unregister_metric_source(&self.tag);
        let dump_task_handle = self
            .dump_task_handle
            .lock()
            .expect("dump_task_handle poisoned")
            .take();
        let cleanup_task_handle = self
            .cleanup_task_handle
            .lock()
            .expect("cleanup_task_handle poisoned")
            .take();

        // Stop scheduled work before the final snapshot so this instance's
        // periodic writer cannot compete with the shutdown dump.
        if let Some(handle) = dump_task_handle {
            handle.stop().await;
        }
        if let Some(handle) = cleanup_task_handle {
            handle.stop().await;
        }
        // Loading is complete before init returns, so shutdown has no loader
        // to wait for. Unactivated candidates must not persist their tentative
        // size/ECS pruning; a failed load independently protects the old file.
        // A successfully activated cache may intentionally save zero entries.
        if self.persistence_ready.load(Ordering::Acquire)
            && self.persistence_writable
            && let Some(dump_file) = &self.config.dump_file
            && let Some(cache_map) = self.cache_map.get()
            && let Err(e) = dump_cache_to_file(cache_map, dump_file).await
        {
            warn!("Failed to dump cache to {}: {}", dump_file, e);
        }
        Ok(())
    }
}

#[async_trait]
impl Executor for Cache {
    fn with_next(&self) -> bool {
        true
    }

    #[hotpath::measure]
    async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
        self.execute_with_next(context, None).await
    }

    #[hotpath::measure]
    async fn execute_with_next(
        &self,
        context: &mut DnsContext,
        next: Option<ExecutorNext>,
    ) -> Result<ExecStep> {
        let Some(cache_map) = self.cache_map.get() else {
            return continue_next!(next, context);
        };

        let cache_lookup = self.try_cache_hit_with_metrics(context, cache_map, next.is_none());
        let cache_hit = cache_lookup
            .as_ref()
            .and_then(|lookup| lookup.hit_kind)
            .is_some();

        if let Some(lookup) = cache_lookup.as_ref()
            && lookup.hit_kind == Some(CacheHitKind::Stale)
            && let Some(refresh_entry) = lookup.refresh_entry.as_ref()
        {
            self.try_start_lazy_refresh(
                &lookup.key,
                refresh_entry,
                cache_map,
                context,
                next.as_ref(),
            );
        }

        if self.should_short_circuit(cache_hit) {
            return Ok(ExecStep::Stop);
        }

        // Cache hit without short-circuit keeps chain running but does not
        // rewrite cache in post stage. This avoids TTL drift on repeated hits.
        if cache_hit {
            return continue_next!(next, context);
        }

        let mut leader = None;
        if next.is_some()
            && let Some(lookup) = cache_lookup.as_ref()
            && lookup.hit_kind.is_none()
        {
            let owner = std::ptr::from_ref::<DnsContext>(context).addr();
            match self.cold_flights.acquire(&lookup.key, owner) {
                ColdFlight::Leader(guard) => leader = Some(guard),
                ColdFlight::Follower(ticket) => {
                    // Boxed so the rarely used wait state does not enlarge
                    // the request future that every lookup allocates.
                    let shared =
                        Box::pin(ticket.wait(&lookup.key, COLD_INFLIGHT_WAIT_TIMEOUT)).await;
                    let served = self.try_cache_hit_after_inflight(context, cache_map, &lookup.key)
                        || shared.is_some_and(|shared| {
                            // The leader's response was not cacheable: reuse
                            // it rather than repeating the same lookup.
                            self.record_miss_metric(lookup.miss_kind);
                            let mut response = Message::clone(&shared);
                            response.set_id(context.request.id());
                            context.set_response(response);
                            true
                        });
                    if served {
                        if self.should_short_circuit(true) {
                            return Ok(ExecStep::Stop);
                        }
                        return continue_next!(next, context);
                    }
                }
                ColdFlight::Bypass => {}
            }
            self.record_miss_metric(lookup.miss_kind);
        }

        let next_step = continue_next!(next, context)?;

        if let Some(key) = cache_lookup.and_then(|lookup| {
            if lookup.hit_kind.is_none() {
                Some(lookup.key)
            } else {
                None
            }
        }) {
            let Some(response) = context.response() else {
                return Ok(next_step);
            };

            if response.truncated() {
                self.metrics
                    .skip_truncated_total
                    .fetch_add(1, Ordering::Relaxed);
                return Ok(next_step);
            }

            let disposition = response_disposition_for_cache(response, &key);
            match self.compute_cache_ttl_for_disposition(response, &key, disposition) {
                CacheTtlDecision::Cache(ttl) => {
                    self.update_cache_entry(cache_map, key, response.clone(), ttl, disposition);
                }
                CacheTtlDecision::Skip(reason) => {
                    self.metrics.record_skip(reason);
                    if let Some(leader) = leader.as_ref() {
                        leader.share(&key, response);
                    }
                }
            }
        }
        drop(leader);
        Ok(next_step)
    }
}

fn compute_positive_ttl_with_policy(
    response: &Message,
    max_positive_ttl: Option<u32>,
    min_positive_ttl: Option<u32>,
) -> CacheTtlDecision {
    let Some(ttl) = response.min_answer_ttl() else {
        return CacheTtlDecision::Skip(CacheSkipReason::NoTtl);
    };
    let ttl = max_positive_ttl.map(|max| ttl.min(max)).unwrap_or(ttl);
    if ttl == 0 {
        return CacheTtlDecision::Skip(CacheSkipReason::NoTtl);
    }

    if let Some(min) = min_positive_ttl
        && ttl < min
    {
        return CacheTtlDecision::Skip(CacheSkipReason::LowPositiveTtl);
    }

    CacheTtlDecision::Cache(ttl)
}

fn compute_negative_ttl_with_policy(
    response: &Message,
    key: &CacheKey,
    cache_negative: bool,
    max_negative_ttl: u32,
    negative_ttl_without_soa: u32,
) -> Option<u32> {
    if !cache_negative {
        return None;
    }

    let mut ttl = negative_ttl_from_soa_for_key(response, key)
        .unwrap_or(negative_ttl_without_soa)
        .min(max_negative_ttl);
    if let Some(answer_ttl) = min_answer_ttl_for_key(response, key) {
        ttl = ttl.min(answer_ttl);
    }
    if ttl == 0 { None } else { Some(ttl) }
}

fn compute_cache_ttl_with_policy(
    response: &Message,
    key: &CacheKey,
    max_positive_ttl: Option<u32>,
    min_positive_ttl: Option<u32>,
    cache_negative: bool,
    max_negative_ttl: u32,
    negative_ttl_without_soa: u32,
) -> (CacheTtlDecision, ResponseDisposition) {
    let disposition = response_disposition_for_cache(response, key);
    let decision = match disposition {
        ResponseDisposition::CompletePositive => {
            compute_positive_ttl_with_policy(response, max_positive_ttl, min_positive_ttl)
        }
        ResponseDisposition::DefinitiveNegative(_) => {
            if let Some(ttl) = compute_negative_ttl_with_policy(
                response,
                key,
                cache_negative,
                max_negative_ttl,
                negative_ttl_without_soa,
            ) {
                CacheTtlDecision::Cache(ttl)
            } else {
                CacheTtlDecision::Skip(CacheSkipReason::NoTtl)
            }
        }
        ResponseDisposition::IncompleteAlias => {
            CacheTtlDecision::Skip(CacheSkipReason::IncompleteAnswer)
        }
        ResponseDisposition::Other => CacheTtlDecision::Skip(CacheSkipReason::NoTtl),
    };
    (decision, disposition)
}

#[inline]
fn response_disposition_for_cache(response: &Message, key: &CacheKey) -> ResponseDisposition {
    if let Some(question) = response.first_question() {
        if question.name().normalized() != key.domain
            || question.qtype() != key.record_type
            || question.qclass() != key.dns_class
        {
            return ResponseDisposition::Other;
        }
        return classify_response(response, Some(question));
    }

    let Some(question) = key.question() else {
        return ResponseDisposition::Other;
    };
    classify_response(response, Some(&question))
}

#[inline]
fn cache_skip_reason_for_disposition(disposition: ResponseDisposition) -> CacheSkipReason {
    match disposition {
        ResponseDisposition::IncompleteAlias => CacheSkipReason::IncompleteAnswer,
        _ => CacheSkipReason::NoTtl,
    }
}

#[inline]
fn is_cache_disposition_valid(disposition: ResponseDisposition) -> bool {
    matches!(
        disposition,
        ResponseDisposition::CompletePositive | ResponseDisposition::DefinitiveNegative(_)
    )
}

#[inline]
fn min_answer_ttl_for_key(response: &Message, key: &CacheKey) -> Option<u32> {
    response
        .answers()
        .iter()
        .filter(|record| record.class() == key.dns_class)
        .map(|record| record.ttl())
        .min()
}

#[inline]
fn negative_ttl_from_soa_for_key(response: &Message, key: &CacheKey) -> Option<u32> {
    response
        .authorities()
        .iter()
        .filter(|record| record.class() == key.dns_class)
        .filter_map(|record| match record.data() {
            RData::SOA(soa) => Some(record.ttl().min(soa.minimum())),
            _ => None,
        })
        .min()
}

fn clamp_persisted_cache_ttl(
    response: &Message,
    key: &CacheKey,
    disposition: ResponseDisposition,
    ttl: u32,
    remaining_ttl_ms: u64,
    cache_age_ms: u64,
) -> (u32, u64) {
    if !matches!(disposition, ResponseDisposition::DefinitiveNegative(_)) {
        return (ttl, remaining_ttl_ms);
    }

    let protocol_cap = [
        negative_ttl_from_soa_for_key(response, key),
        min_answer_ttl_for_key(response, key),
    ]
    .into_iter()
    .flatten()
    .min();
    let ttl = protocol_cap.map_or(ttl, |cap| ttl.min(cap));
    let remaining_ttl_ms = remaining_ttl_ms.min(
        u64::from(ttl)
            .saturating_mul(1000)
            .saturating_sub(cache_age_ms),
    );
    (ttl, remaining_ttl_ms)
}

fn parse_cache_config(args: Option<Value>) -> Result<CacheConfig> {
    if let Some(args) = args {
        return serde_yaml_ng::from_value::<CacheConfig>(args)
            .map_err(|e| DnsError::plugin(format!("failed to parse cache config: {}", e)));
    }

    Ok(CacheConfig {
        size: None,
        lazy_cache_ttl: None,
        dump_file: None,
        dump_interval: None,
        short_circuit: None,
        cache_negative: None,
        max_negative_ttl: None,
        negative_ttl_without_soa: None,
        max_positive_ttl: None,
        min_positive_ttl: None,
        ecs_in_key: None,
    })
}

fn validate_cache_config(config: &CacheConfig) -> Result<()> {
    if let Some(size) = config.size
        && size == 0
    {
        return Err(DnsError::plugin("cache size must be greater than 0"));
    }

    if config.dump_file.is_some()
        && let Some(interval) = config.dump_interval
        && interval == 0
    {
        return Err(DnsError::plugin(
            "cache dump_interval must be greater than 0 when dump_file is set",
        ));
    }

    if let Some(ttl) = config.lazy_cache_ttl
        && ttl == 0
    {
        return Err(DnsError::plugin(
            "cache lazy_cache_ttl must be greater than 0",
        ));
    }

    if let Some(ttl) = config.max_negative_ttl
        && ttl == 0
    {
        return Err(DnsError::plugin(
            "cache max_negative_ttl must be greater than 0",
        ));
    }

    if let Some(ttl) = config.max_positive_ttl
        && ttl == 0
    {
        return Err(DnsError::plugin(
            "cache max_positive_ttl must be greater than 0",
        ));
    }

    if let Some(ttl) = config.min_positive_ttl
        && ttl == 0
    {
        return Err(DnsError::plugin(
            "cache min_positive_ttl must be greater than 0",
        ));
    }

    if let (Some(min), Some(max)) = (config.min_positive_ttl, config.max_positive_ttl)
        && min > max
    {
        return Err(DnsError::plugin(
            "cache min_positive_ttl must be less than or equal to max_positive_ttl",
        ));
    }

    Ok(())
}

/// Factory for creating cache executor plugins.
#[derive(Debug)]
#[plugin_factory("cache")]
pub struct CacheFactory;

impl PluginFactory for CacheFactory {
    fn create(
        &self,
        plugin_config: &PluginConfig,
        _init_context: &crate::plugin::PluginInitContext<'_>,
    ) -> Result<UninitializedPlugin> {
        let cache_config = parse_cache_config(plugin_config.args.clone())?;
        validate_cache_config(&cache_config)?;
        self.build_cache(plugin_config.tag.clone(), cache_config)
    }

    fn quick_setup(&self, tag: &str, param: Option<String>) -> Result<UninitializedPlugin> {
        let cache_config = parse_cache_quick_setup(param.as_deref().unwrap_or_default())?;
        validate_cache_config(&cache_config)?;
        self.build_cache(tag.to_string(), cache_config)
    }
}

impl CacheFactory {
    fn build_cache(&self, tag: String, cache_config: CacheConfig) -> Result<UninitializedPlugin> {
        let metrics = Arc::new(CacheMetrics::new(tag.clone()));
        let cold_flights = ColdFlights::new(cache_config.size.unwrap_or(DEFAULT_CACHE_SIZE));
        Ok(UninitializedPlugin::Executor(Box::new(Cache {
            cache_map: OnceCell::new(),
            tag,
            cache_negative: cache_config.cache_negative.unwrap_or(true),
            max_negative_ttl: cache_config
                .max_negative_ttl
                .unwrap_or(DEFAULT_MAX_NEGATIVE_TTL),
            negative_ttl_without_soa: cache_config
                .negative_ttl_without_soa
                .unwrap_or(DEFAULT_NEGATIVE_TTL_WITHOUT_SOA),
            short_circuit: cache_config.short_circuit.unwrap_or(false),
            ecs_in_key: cache_config.ecs_in_key.unwrap_or(false),
            cache_size: cache_config.size.unwrap_or(DEFAULT_CACHE_SIZE),
            config: cache_config,
            updated_keys: Arc::new(AtomicU64::new(0)),
            metrics,
            dump_task_handle: Mutex::new(None),
            persistence_ready: AtomicBool::new(false),
            persistence_writable: false,
            cleanup_task_handle: Mutex::new(None),
            lazy_refresh_inflight: Arc::new(Mutex::new(AHashSet::new())),
            cold_flights,
            next_inline_maintenance_ms: AtomicU64::new(0),
            touch_interval_ms: AtomicU64::new(0),
            next_touch_interval_refresh_ms: AtomicU64::new(0),
        })))
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct CachePruneStats {
    before_len: usize,
    after_len: usize,
    expired_removed: usize,
    evicted: usize,
}

impl CachePruneStats {
    #[inline]
    fn total_removed(self) -> usize {
        self.expired_removed + self.evicted
    }
}

fn parse_cache_quick_setup(raw: &str) -> Result<CacheConfig> {
    let mut config = CacheConfig {
        size: None,
        lazy_cache_ttl: None,
        dump_file: None,
        dump_interval: None,
        short_circuit: None,
        cache_negative: None,
        max_negative_ttl: None,
        negative_ttl_without_soa: None,
        max_positive_ttl: None,
        min_positive_ttl: None,
        ecs_in_key: None,
    };

    for token in raw.split_whitespace() {
        if token == "short_circuit" {
            config.short_circuit = Some(true);
            continue;
        }

        let Some(value) = token.strip_prefix("short_circuit=") else {
            return Err(DnsError::plugin(format!(
                "unsupported cache quick setup token '{}'",
                token
            )));
        };

        config.short_circuit = Some(match value {
            "true" => true,
            "false" => false,
            _ => {
                return Err(DnsError::plugin(format!(
                    "invalid short_circuit value '{}', expected true or false",
                    value
                )));
            }
        });
    }

    Ok(config)
}

#[cfg(test)]
pub(crate) fn persistence_test_dump() -> Vec<u8> {
    use crate::proto::{DNSClass, Name, Question, RData, Record, RecordType};
    let map = CacheMap::with_capacity(4);
    let now = AppClock::elapsed_millis();
    for idx in 0..4 {
        let domain = format!("entry-{}.example", idx / 2);
        let mut resp = crate::proto::Message::new();
        resp.add_question(Question::new(
            Name::from_ascii(&domain).unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        resp.add_answer(Record::from_rdata(
            Name::from_ascii(&domain).unwrap(),
            3600,
            RData::A(crate::proto::rdata::A(std::net::Ipv4Addr::LOCALHOST)),
        ));
        let key = CacheKey {
            domain,
            record_type: RecordType::A,
            dns_class: DNSClass::IN,
            do_bit: false,
            cd_bit: false,
            ecs_scope: Some(key::EcsScopeDigest {
                family: 1,
                source_prefix: 24,
                scope_prefix: 24,
                network_len: 4,
                network: [idx, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            }),
        };
        map.insert_or_update_with_meta(
            key,
            Arc::new(CacheItem::new_validated(resp, 3600, now + 3_600_000)),
            now,
            now + 3_600_000,
            now,
        );
    }
    persistence::dump_cache_to_bytes(&map).unwrap()
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    use async_trait::async_trait;

    use super::*;
    use crate::plugin::executor::Executor;
    use crate::plugin::executor::sequence::chain::ChainProgram;
    use crate::proto::rdata::{CNAME, SOA};
    use crate::proto::{
        DNSClass, Edns, EdnsOption, Message, Name, Question, RData, Rcode, Record, RecordType,
    };

    async fn wait_until<F>(description: &str, condition: F)
    where
        F: Fn() -> bool,
    {
        tokio::time::timeout(Duration::from_secs(1), async {
            while !condition() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect(description);
    }

    fn test_cache(config: CacheConfig) -> Cache {
        let cache_negative = config.cache_negative.unwrap_or(true);
        let max_negative_ttl = config.max_negative_ttl.unwrap_or(DEFAULT_MAX_NEGATIVE_TTL);
        let negative_ttl_without_soa = config
            .negative_ttl_without_soa
            .unwrap_or(DEFAULT_NEGATIVE_TTL_WITHOUT_SOA);
        let cache_size = config.size.unwrap_or(DEFAULT_CACHE_SIZE);
        let ecs_in_key = config.ecs_in_key.unwrap_or(false);
        let short_circuit = config.short_circuit.unwrap_or(false);

        Cache {
            cache_map: OnceCell::new(),
            tag: "cache_test".to_string(),
            cache_negative,
            max_negative_ttl,
            negative_ttl_without_soa,
            short_circuit,
            ecs_in_key,
            config,
            updated_keys: Arc::new(AtomicU64::new(0)),
            metrics: Arc::new(CacheMetrics::new("cache_test".to_string())),
            cache_size,
            dump_task_handle: Mutex::new(None),
            persistence_ready: AtomicBool::new(false),
            persistence_writable: false,
            cleanup_task_handle: Mutex::new(None),
            lazy_refresh_inflight: Arc::new(Mutex::new(AHashSet::new())),
            cold_flights: ColdFlights::new(cache_size),
            next_inline_maintenance_ms: AtomicU64::new(0),
            touch_interval_ms: AtomicU64::new(0),
            next_touch_interval_refresh_ms: AtomicU64::new(0),
        }
    }

    fn default_test_config() -> CacheConfig {
        CacheConfig {
            size: Some(128),
            lazy_cache_ttl: None,
            dump_file: None,
            dump_interval: None,
            short_circuit: Some(false),
            cache_negative: Some(true),
            max_negative_ttl: Some(DEFAULT_MAX_NEGATIVE_TTL),
            negative_ttl_without_soa: Some(DEFAULT_NEGATIVE_TTL_WITHOUT_SOA),
            max_positive_ttl: None,
            min_positive_ttl: None,
            ecs_in_key: None,
        }
    }

    #[test]
    fn cache_skip_total_emits_the_expected_reason_labels() {
        #[derive(Default)]
        struct SkipReasons(Vec<String>);

        impl MetricSink for SkipReasons {
            fn emit(&mut self, sample: MetricSample<'_>) {
                if sample.name != "cache_skip_total" {
                    return;
                }
                for label in sample.labels {
                    if label.key == "reason" {
                        self.0.push(label.value.to_string());
                    }
                }
            }
        }

        let metrics = CacheMetrics::new("cache_test".to_string());
        let mut reasons = SkipReasons::default();
        metrics.collect(&mut reasons);

        let mut reasons = reasons.0.clone();
        reasons.sort();
        assert_eq!(
            reasons,
            vec![
                "incomplete_answer",
                "low_positive_ttl",
                "no_ttl",
                "truncated"
            ],
            "cache_skip_total reason labels changed; keep the WebUI label map in sync \
             (webui/lib/metrics.ts) and add the translation to webui/lib/i18n/locales/*/webui.ts",
        );
    }

    #[test]
    fn parse_cache_quick_setup_supports_short_circuit() {
        let cfg = parse_cache_quick_setup("short_circuit=true").expect("quick setup should parse");
        assert_eq!(cfg.short_circuit, Some(true));
    }

    #[test]
    fn initial_cache_capacity_is_bounded_for_large_limits() {
        assert_eq!(Cache::initial_cache_capacity(0), 1);
        assert_eq!(Cache::initial_cache_capacity(1024), 1024);
        assert_eq!(
            Cache::initial_cache_capacity(MAX_INITIAL_CACHE_CAPACITY * 10),
            MAX_INITIAL_CACHE_CAPACITY
        );
    }

    #[test]
    fn adaptive_touch_interval_tracks_occupancy_thresholds() {
        assert_eq!(Cache::adaptive_touch_interval_ms(49_000, 100_000), 0);
        assert_eq!(
            Cache::adaptive_touch_interval_ms(50_000, 100_000),
            TOUCH_MEDIUM_INTERVAL_MS
        );
        assert_eq!(
            Cache::adaptive_touch_interval_ms(75_000, 100_000),
            TOUCH_HIGH_INTERVAL_MS
        );
        assert_eq!(
            Cache::adaptive_touch_interval_ms(90_000, 100_000),
            TOUCH_CRITICAL_INTERVAL_MS
        );
    }

    #[test]
    fn adaptive_touch_interval_scales_for_small_caches() {
        assert_eq!(Cache::adaptive_touch_interval_ms(50, 100), 7_500);
        assert_eq!(Cache::adaptive_touch_interval_ms(75, 100), 1_250);
        assert_eq!(
            Cache::adaptive_touch_interval_ms(90, 100),
            TOUCH_CRITICAL_INTERVAL_MS
        );

        assert_eq!(Cache::adaptive_touch_interval_ms(5_000, 10_000), 15_000);
        assert_eq!(Cache::adaptive_touch_interval_ms(7_500, 10_000), 2_500);
        assert_eq!(
            Cache::adaptive_touch_interval_ms(9_000, 10_000),
            TOUCH_CRITICAL_INTERVAL_MS
        );
    }

    #[test]
    fn current_touch_interval_recomputes_at_most_once_per_refresh_window() {
        let mut cfg = default_test_config();
        cfg.size = Some(4);
        let cache = test_cache(cfg);
        let cache_map = CacheMap::with_capacity(4);
        for idx in 0..4 {
            insert_test_cache_entry(
                &cache_map,
                format!("live-{idx}.example"),
                100_000,
                idx as u64,
            );
        }

        assert_eq!(
            cache.current_touch_interval_ms(&cache_map, 10_000),
            TOUCH_CRITICAL_INTERVAL_MS
        );
        cache_map.remove(&cache_key_for_domain("live-0.example"));
        cache_map.remove(&cache_key_for_domain("live-1.example"));
        cache_map.remove(&cache_key_for_domain("live-2.example"));

        assert_eq!(
            cache.current_touch_interval_ms(&cache_map, 10_500),
            TOUCH_CRITICAL_INTERVAL_MS
        );
        assert_eq!(cache.current_touch_interval_ms(&cache_map, 11_000), 0);
    }

    fn make_context(request: Message) -> DnsContext {
        DnsContext::new("127.0.0.1:5300".parse::<SocketAddr>().unwrap(), request)
    }

    fn make_request_with_query(name: &str, do_bit: bool, cd_bit: bool) -> Message {
        make_request_with_qtype(name, RecordType::A, do_bit, cd_bit)
    }

    fn make_request_with_qtype(
        name: &str,
        qtype: RecordType,
        do_bit: bool,
        cd_bit: bool,
    ) -> Message {
        let mut request = Message::new();
        request.add_question(Question::new(
            Name::from_ascii(name).unwrap(),
            qtype,
            DNSClass::IN,
        ));
        request.set_checking_disabled(cd_bit);

        let mut edns = Edns::new();
        edns.flags_mut().dnssec_ok = do_bit;
        request.set_edns(edns);

        request
    }

    fn cache_key_for_domain(domain: impl Into<String>) -> CacheKey {
        cache_key_for_domain_and_type(domain, RecordType::A)
    }

    fn cache_key_for_domain_and_type(
        domain: impl Into<String>,
        record_type: RecordType,
    ) -> CacheKey {
        CacheKey {
            domain: domain.into(),
            record_type,
            dns_class: DNSClass::IN,
            do_bit: false,
            cd_bit: false,
            ecs_scope: None,
        }
    }

    fn insert_test_cache_entry(cache_map: &CacheMap, domain: String, expire_at: u64, last: u64) {
        cache_map.insert_or_update_with_meta(
            cache_key_for_domain(domain),
            Arc::new(CacheItem::new(Message::new(), 60, expire_at)),
            last,
            expire_at,
            last,
        );
    }

    fn cacheable_response_for_domain(domain: &str, ttl: u32) -> Message {
        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii(domain).unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii(domain).unwrap(),
            ttl,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));
        response
    }

    fn cname_only_response_for_domain(domain: &str, ttl: u32) -> Message {
        cname_only_response_for_domain_and_type(domain, ttl, RecordType::A)
    }

    fn cname_only_response_for_domain_and_type(
        domain: &str,
        ttl: u32,
        record_type: RecordType,
    ) -> Message {
        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii(domain).unwrap(),
            record_type,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii(domain).unwrap(),
            ttl,
            RData::CNAME(CNAME(Name::from_ascii("target.example.com.").unwrap())),
        ));
        response
    }

    fn cname_with_a_response_for_domain(domain: &str, cname_ttl: u32, a_ttl: u32) -> Message {
        let mut response = cname_only_response_for_domain(domain, cname_ttl);
        response.add_answer(Record::from_rdata(
            Name::from_ascii("target.example.com.").unwrap(),
            a_ttl,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));
        response
    }

    #[test]
    fn periodic_prune_removes_large_expired_backlog() {
        let cache_map = CacheMap::with_capacity(16);
        let now = 10_000u64;
        let expired_count = EXPIRED_SWEEP_MIN_LIMIT + 512;
        for idx in 0..expired_count {
            insert_test_cache_entry(
                &cache_map,
                format!("expired-{idx}.example"),
                now.saturating_sub(1),
                idx as u64,
            );
        }

        let stats = Cache::prune_cache_periodic(&cache_map, expired_count, now);

        assert_eq!(stats.expired_removed, expired_count);
        assert_eq!(stats.evicted, 0);
        assert!(cache_map.is_empty());
    }

    #[test]
    fn periodic_prune_trims_small_cache_to_low_watermark() {
        let cache_map = CacheMap::with_capacity(4);
        let now = 10_000u64;
        for idx in 0..32 {
            insert_test_cache_entry(
                &cache_map,
                format!("live-{idx}.example"),
                now.saturating_add(60_000),
                idx as u64,
            );
        }

        let stats = Cache::prune_cache_periodic(&cache_map, 8, now);

        assert_eq!(stats.expired_removed, 0);
        assert_eq!(stats.evicted, 26);
        assert_eq!(cache_map.len(), 6);
    }

    #[test]
    fn load_prune_trims_large_cache_to_configured_limit() {
        let cache_size = FULL_TRIM_CACHE_SIZE_LIMIT + 1;
        let excess = LARGE_CACHE_EVICTION_MAX_BATCH + 17;
        let live_count = cache_size + excess;
        let cache_map = CacheMap::with_capacity(Cache::initial_cache_capacity(cache_size));
        let now = 10_000u64;
        for idx in 0..live_count {
            insert_test_cache_entry(
                &cache_map,
                format!("live-{idx}.example"),
                now.saturating_add(60_000),
                idx as u64,
            );
        }

        let stats = Cache::prune_cache_after_load(&cache_map, cache_size, now);

        assert_eq!(stats.expired_removed, 0);
        assert_eq!(stats.evicted, excess);
        assert_eq!(cache_map.len(), cache_size);
    }

    fn add_ecs(request: &mut Message, subnet: &str) {
        let mut edns = request.edns().clone().unwrap_or_default();
        edns.insert(EdnsOption::Subnet(subnet.parse().unwrap()));
        request.set_edns(edns);
    }

    #[derive(Debug)]
    struct StubRefreshExecutor {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Plugin for StubRefreshExecutor {
        fn tag(&self) -> &str {
            "stub_refresh_executor"
        }

        async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
            Ok(())
        }

        async fn destroy(&self) -> Result<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl Executor for StubRefreshExecutor {
        fn with_next(&self) -> bool {
            true
        }

        async fn execute(&self, _context: &mut DnsContext) -> Result<ExecStep> {
            Ok(ExecStep::Next)
        }

        async fn execute_with_next(
            &self,
            context: &mut DnsContext,
            next: Option<ExecutorNext>,
        ) -> Result<ExecStep> {
            self.calls.fetch_add(1, AtomicOrdering::Relaxed);
            let mut response = Message::new();
            response.set_rcode(Rcode::NoError);
            response.add_question(Question::new(
                Name::from_ascii("example.com.").unwrap(),
                RecordType::A,
                DNSClass::IN,
            ));
            response.add_answer(Record::from_rdata(
                Name::from_ascii("example.com.").unwrap(),
                55,
                RData::A(crate::proto::rdata::A(Ipv4Addr::new(9, 9, 9, 9))),
            ));
            context.set_response(response);
            continue_next!(next, context)
        }
    }

    #[derive(Debug)]
    struct FailingRefreshExecutor;

    #[async_trait]
    impl Plugin for FailingRefreshExecutor {
        fn tag(&self) -> &str {
            "failing_refresh_executor"
        }
    }

    #[async_trait]
    impl Executor for FailingRefreshExecutor {
        async fn execute(&self, _context: &mut DnsContext) -> Result<ExecStep> {
            Err(DnsError::plugin("refresh failed"))
        }
    }

    #[derive(Debug)]
    struct LowTtlRefreshExecutor;

    #[async_trait]
    impl Plugin for LowTtlRefreshExecutor {
        fn tag(&self) -> &str {
            "low_ttl_refresh_executor"
        }
    }

    #[async_trait]
    impl Executor for LowTtlRefreshExecutor {
        async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
            let mut response = Message::new();
            response.set_rcode(Rcode::NoError);
            response.add_question(Question::new(
                Name::from_ascii("example.com.").unwrap(),
                RecordType::A,
                DNSClass::IN,
            ));
            response.add_answer(Record::from_rdata(
                Name::from_ascii("example.com.").unwrap(),
                3,
                RData::A(crate::proto::rdata::A(Ipv4Addr::new(9, 9, 9, 9))),
            ));
            context.set_response(response);
            Ok(ExecStep::Next)
        }
    }

    #[derive(Debug)]
    struct CnameOnlyRefreshExecutor;

    #[async_trait]
    impl Plugin for CnameOnlyRefreshExecutor {
        fn tag(&self) -> &str {
            "cname_only_refresh_executor"
        }
    }

    #[async_trait]
    impl Executor for CnameOnlyRefreshExecutor {
        async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
            context.set_response(cname_only_response_for_domain("example.com.", 60));
            Ok(ExecStep::Next)
        }
    }

    #[derive(Debug)]
    struct BlockingLowTtlRefreshExecutor {
        release: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl Plugin for BlockingLowTtlRefreshExecutor {
        fn tag(&self) -> &str {
            "blocking_low_ttl_refresh_executor"
        }
    }

    #[async_trait]
    impl Executor for BlockingLowTtlRefreshExecutor {
        async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
            self.release.notified().await;
            let mut response = Message::new();
            response.set_rcode(Rcode::NoError);
            response.add_question(Question::new(
                Name::from_ascii("example.com.").unwrap(),
                RecordType::A,
                DNSClass::IN,
            ));
            response.add_answer(Record::from_rdata(
                Name::from_ascii("example.com.").unwrap(),
                3,
                RData::A(crate::proto::rdata::A(Ipv4Addr::new(9, 9, 9, 9))),
            ));
            context.set_response(response);
            Ok(ExecStep::Next)
        }
    }

    #[test]
    fn cache_key_uses_normalized_domain_from_query_view() {
        let mut ctx_upper = make_context(make_request_with_query("Example.COM.", false, false));
        let mut ctx_lower = make_context(make_request_with_query("example.com", false, false));

        let key_upper = Cache::build_cache_key(&mut ctx_upper, true).unwrap();
        let key_lower = Cache::build_cache_key(&mut ctx_lower, true).unwrap();

        assert_eq!(key_upper.domain, "example.com");
        assert_eq!(key_upper, key_lower);
    }

    #[test]
    fn cache_key_separates_do_cd_and_ecs_when_enabled() {
        let mut req_base = make_request_with_query("example.com.", false, false);
        let req_do = make_request_with_query("example.com.", true, false);
        let req_cd = make_request_with_query("example.com.", false, true);

        add_ecs(&mut req_base, "192.0.2.0/24");
        let mut req_ecs_other = make_request_with_query("example.com.", false, false);
        add_ecs(&mut req_ecs_other, "192.0.3.0/24");

        let mut ctx_base = make_context(req_base);
        let mut ctx_do = make_context(req_do);
        let mut ctx_cd = make_context(req_cd);
        let mut ctx_ecs_other = make_context(req_ecs_other);

        let key_base = Cache::build_cache_key(&mut ctx_base, true).unwrap();
        let key_do = Cache::build_cache_key(&mut ctx_do, true).unwrap();
        let key_cd = Cache::build_cache_key(&mut ctx_cd, true).unwrap();
        let key_ecs_other = Cache::build_cache_key(&mut ctx_ecs_other, true).unwrap();

        assert_ne!(key_base, key_do);
        assert_ne!(key_base, key_cd);
        assert_ne!(key_base, key_ecs_other);
    }

    #[test]
    fn cache_key_ignores_ecs_when_disabled() {
        let mut req_ecs_a = make_request_with_query("example.com.", false, false);
        add_ecs(&mut req_ecs_a, "192.0.2.0/24");

        let mut req_ecs_b = make_request_with_query("example.com.", false, false);
        add_ecs(&mut req_ecs_b, "192.0.3.0/24");

        let mut ctx_ecs_a = make_context(req_ecs_a);
        let mut ctx_ecs_b = make_context(req_ecs_b);

        let key_ecs_a = Cache::build_cache_key(&mut ctx_ecs_a, false).unwrap();
        let key_ecs_b = Cache::build_cache_key(&mut ctx_ecs_b, false).unwrap();

        assert_eq!(key_ecs_a, key_ecs_b);
        assert!(key_ecs_a.ecs_scope.is_none());
        assert!(key_ecs_b.ecs_scope.is_none());
    }

    #[test]
    fn rewrite_response_ttls_skips_opt_record() {
        let mut response = Message::new();
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            300,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));
        let mut edns = Edns::new();
        edns.set_udp_payload_size(1232);
        edns.flags_mut().dnssec_ok = true;
        response.set_edns(edns);

        response.rewrite_record_ttls(|_| 42);

        assert_eq!(response.answers()[0].ttl(), 42);
        let edns = response.edns().as_ref().expect("edns should exist");
        assert_eq!(edns.udp_payload_size(), 1232);
        assert!(edns.flags().dnssec_ok);
    }

    #[tokio::test]
    async fn cache_hit_low_occupancy_does_not_update_last_access() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.size = Some(128);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let now = AppClock::elapsed_millis();
        let last_access_ms = now.saturating_sub(60_000);

        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key.clone(),
            Arc::new(CacheItem::new(
                cacheable_response_for_domain("example.com.", 120),
                120,
                now.saturating_add(120_000),
            )),
            now,
            now.saturating_add(120_000),
            last_access_ms,
        );

        let lookup = cache
            .try_cache_hit(&mut context, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");
        assert_eq!(lookup.hit_kind, Some(CacheHitKind::Fresh));

        let stored = cache
            .cache_map
            .get()
            .unwrap()
            .iter_entries_cloned()
            .into_iter()
            .find(|(stored_key, _)| stored_key == &key)
            .expect("entry should remain cached")
            .1;
        assert_eq!(stored.last_access_ms, last_access_ms);
    }

    #[test]
    fn negative_ttl_uses_soa_and_applies_max_cap() {
        let mut cfg = default_test_config();
        cfg.max_negative_ttl = Some(20);
        let cache = test_cache(cfg);

        let mut response = Message::new();
        response.set_rcode(Rcode::NXDomain);
        response.add_authority(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::SOA(SOA::new(
                Name::from_ascii("ns1.example.com.").unwrap(),
                Name::from_ascii("hostmaster.example.com.").unwrap(),
                1,
                3600,
                600,
                86400,
                30,
            )),
        ));

        assert_eq!(
            cache.compute_negative_ttl(&response, &cache_key_for_domain("example.com")),
            Some(20)
        );
    }

    #[test]
    fn negative_ttl_without_soa_uses_fallback() {
        let mut cfg = default_test_config();
        cfg.negative_ttl_without_soa = Some(45);
        let cache = test_cache(cfg);

        let mut response = Message::new();
        response.set_rcode(Rcode::NXDomain);

        assert_eq!(
            cache.compute_negative_ttl(&response, &cache_key_for_domain("example.com")),
            Some(45)
        );
    }

    #[test]
    fn negative_ttl_without_soa_zero_disables_negative_cache() {
        let mut cfg = default_test_config();
        cfg.negative_ttl_without_soa = Some(0);
        let cache = test_cache(cfg);

        let mut response = Message::new();
        response.set_rcode(Rcode::NXDomain);

        assert_eq!(
            cache.compute_negative_ttl(&response, &cache_key_for_domain("example.com")),
            None
        );
    }

    #[test]
    fn servfail_is_not_cacheable() {
        let cache = test_cache(default_test_config());

        let mut response = Message::new();
        response.set_rcode(Rcode::ServFail);

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Skip(CacheSkipReason::NoTtl)
        );
    }

    #[test]
    fn min_positive_ttl_skips_low_ttl_positive_response() {
        let mut cfg = default_test_config();
        cfg.min_positive_ttl = Some(4);
        let cache = test_cache(cfg);

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            3,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Skip(CacheSkipReason::LowPositiveTtl)
        );
    }

    #[test]
    fn min_positive_ttl_allows_equal_ttl_positive_response() {
        let mut cfg = default_test_config();
        cfg.min_positive_ttl = Some(4);
        let cache = test_cache(cfg);

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            4,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Cache(4)
        );
    }

    #[test]
    fn max_positive_ttl_cap_is_checked_before_min_positive_ttl() {
        let mut cfg = default_test_config();
        cfg.max_positive_ttl = Some(10);
        cfg.min_positive_ttl = Some(20);
        let cache = test_cache(cfg);

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            30,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Skip(CacheSkipReason::LowPositiveTtl)
        );
    }

    #[test]
    fn cname_only_response_is_not_positive_cacheable_for_address_key() {
        let cache = test_cache(default_test_config());
        let response = cname_only_response_for_domain("example.com.", 60);

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Skip(CacheSkipReason::IncompleteAnswer)
        );
        assert_eq!(
            cache.compute_negative_ttl(&response, &cache_key_for_domain("example.com")),
            None
        );
    }

    #[test]
    fn cname_chain_with_requested_answer_is_positive_cacheable() {
        let cache = test_cache(default_test_config());
        let response = cname_with_a_response_for_domain("example.com.", 30, 120);

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Cache(30)
        );
    }

    #[test]
    fn cname_with_soa_is_negative_cacheable_for_address_key() {
        let cache = test_cache(default_test_config());
        let mut response = cname_only_response_for_domain("example.com.", 60);
        response.add_authority(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::SOA(SOA::new(
                Name::from_ascii("ns1.example.com.").unwrap(),
                Name::from_ascii("hostmaster.example.com.").unwrap(),
                1,
                3600,
                600,
                86400,
                30,
            )),
        ));

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Cache(30)
        );
    }

    #[test]
    fn cname_nodata_ttl_does_not_exceed_cname_ttl() {
        let cache = test_cache(default_test_config());
        let mut response = cname_only_response_for_domain("example.com.", 5);
        response.add_authority(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::SOA(SOA::new(
                Name::from_ascii("ns1.example.com.").unwrap(),
                Name::from_ascii("hostmaster.example.com.").unwrap(),
                1,
                3600,
                600,
                86400,
                30,
            )),
        ));

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Cache(5)
        );
    }

    #[test]
    fn cache_rejects_response_question_mismatched_with_key() {
        let cache = test_cache(default_test_config());
        let response = cacheable_response_for_domain("other.example.com.", 60);

        assert_eq!(
            cache.compute_cache_ttl(&response, &cache_key_for_domain("example.com")),
            CacheTtlDecision::Skip(CacheSkipReason::NoTtl)
        );
    }

    #[test]
    fn any_query_allows_non_empty_cname_answer() {
        let cache = test_cache(default_test_config());
        let response = cname_only_response_for_domain_and_type("example.com.", 60, RecordType::ANY);

        assert_eq!(
            cache.compute_cache_ttl(
                &response,
                &cache_key_for_domain_and_type("example.com", RecordType::ANY),
            ),
            CacheTtlDecision::Cache(60)
        );
    }

    #[test]
    fn empty_noerror_remains_nodata_but_cname_only_does_not() {
        let cache = test_cache(default_test_config());
        let mut nodata = Message::new();
        nodata.set_rcode(Rcode::NoError);
        let cname_only = cname_only_response_for_domain("example.com.", 60);

        let key = cache_key_for_domain("example.com");
        assert_eq!(cache.compute_negative_ttl(&nodata, &key), Some(60));
        assert_eq!(cache.compute_negative_ttl(&cname_only, &key), None);
    }

    #[tokio::test]
    async fn truncated_response_is_not_cached() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.set_truncated(true);
        context.set_response(response);

        cache.execute_with_next(&mut context, None).await.unwrap();

        let cache_map = cache.cache_map.get().unwrap();
        assert_eq!(cache_map.len(), 0);
        assert_eq!(
            cache
                .metrics
                .skip_truncated_total
                .load(AtomicOrdering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn cname_only_response_is_not_cached_under_address_key() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        context.set_response(cname_only_response_for_domain("example.com.", 60));

        cache.execute_with_next(&mut context, None).await.unwrap();

        assert_eq!(cache.cache_map.get().unwrap().len(), 0);
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(
            cache
                .metrics
                .skip_incomplete_answer_total
                .load(AtomicOrdering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn restored_cname_only_address_entry_is_evicted_before_cache_hit() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key,
            Arc::new(CacheItem::new(
                cname_only_response_for_domain("example.com.", 60),
                60,
                now.saturating_add(60_000),
            )),
            now,
            now.saturating_add(60_000),
            now,
        );

        let lookup = cache
            .try_cache_hit(&mut context, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");

        assert_eq!(lookup.hit_kind, None);
        assert!(context.response().is_none());
        assert_eq!(cache.cache_map.get().unwrap().len(), 0);
        assert_eq!(cache.metrics.miss_total.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            cache
                .metrics
                .skip_incomplete_answer_total
                .load(AtomicOrdering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn restored_cname_only_address_entry_is_not_served_as_lazy_stale_hit() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key,
            Arc::new(CacheItem::new(
                cname_only_response_for_domain("example.com.", 60),
                60,
                now.saturating_sub(1_000),
            )),
            now.saturating_sub(61_000),
            now.saturating_add(30_000),
            now,
        );

        let lookup = cache
            .try_cache_hit(&mut context, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");

        assert_eq!(lookup.hit_kind, None);
        assert!(context.response().is_none());
        assert_eq!(cache.cache_map.get().unwrap().len(), 0);
        assert_eq!(cache.metrics.miss_total.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            cache.metrics.stale_hit_total.load(AtomicOrdering::Relaxed),
            0
        );
        assert_eq!(
            cache
                .metrics
                .skip_incomplete_answer_total
                .load(AtomicOrdering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn any_query_caches_non_empty_cname_answer() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_qtype(
            "example.com.",
            RecordType::ANY,
            false,
            false,
        ));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        context.set_response(cname_only_response_for_domain_and_type(
            "example.com.",
            60,
            RecordType::ANY,
        ));

        cache.execute_with_next(&mut context, None).await.unwrap();

        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 1);
        assert!(
            cache
                .cache_map
                .get()
                .unwrap()
                .get_retained_cloned(&key, AppClock::elapsed_millis(), 0)
                .is_some()
        );
    }

    #[tokio::test]
    async fn cache_hit_sets_outbound_message_response() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut request = make_request_with_query("example.com.", false, false);
        request.set_id(7);
        let mut context = make_context(request.clone());
        let key = Cache::build_cache_key(&mut context, false).unwrap();

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let disposition = response_disposition_for_cache(&response, &key);
        cache.update_cache_entry(
            cache.cache_map.get().unwrap(),
            key,
            response,
            120,
            disposition,
        );

        let lookup = cache
            .try_cache_hit(&mut context, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");
        assert_eq!(lookup.hit_kind, Some(CacheHitKind::Fresh));
        assert!(context.response().is_some_and(|response| {
            response.has_answer_ip(|ip| ip == std::net::IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)))
        }));
        let response = context.response().expect("cache hit should set response");
        assert_eq!(response.id(), 7);
        assert_eq!(response.answers().len(), 1);
        assert!(
            (119..=120).contains(&response.answers()[0].ttl()),
            "fresh cache hit should preserve the original TTL or decrement by at most one second"
        );
        assert_eq!(cache.metrics.lookup_total.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            cache.metrics.fresh_hit_total.load(AtomicOrdering::Relaxed),
            1
        );
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 1);
    }

    #[tokio::test]
    async fn lazy_cache_hit_returns_stale_response_with_lazy_ttl() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let mut request = make_request_with_query("example.com.", false, false);
        request.set_id(9);
        let mut context = make_context(request);
        let key = Cache::build_cache_key(&mut context, false).unwrap();

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key,
            Arc::new(CacheItem::new(response, 120, now.saturating_sub(1_000))),
            now.saturating_sub(121_000),
            now.saturating_add(10_000),
            now.saturating_sub(100),
        );

        let lookup = cache
            .try_cache_hit(&mut context, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");
        assert_eq!(lookup.hit_kind, Some(CacheHitKind::Stale));
        let response = context
            .response()
            .expect("stale cache hit should populate response");
        assert_eq!(response.id(), 9);
        assert_eq!(response.answers()[0].ttl(), 30);
        assert_eq!(cache.metrics.lookup_total.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            cache.metrics.stale_hit_total.load(AtomicOrdering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn cache_metrics_distinguish_miss_and_expired_lookup() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut miss = make_context(make_request_with_query("missing.example.", false, false));
        let miss_lookup = cache
            .try_cache_hit(&mut miss, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");
        assert_eq!(miss_lookup.hit_kind, None);

        let mut expired = make_context(make_request_with_query("expired.example.", false, false));
        let key = Cache::build_cache_key(&mut expired, false).unwrap();
        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_answer(Record::from_rdata(
            Name::from_ascii("expired.example.").unwrap(),
            1,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key,
            Arc::new(CacheItem::new(response, 1, AppClock::elapsed_millis())),
            0,
            AppClock::elapsed_millis(),
            0,
        );

        let expired_lookup = cache
            .try_cache_hit(&mut expired, cache.cache_map.get().unwrap())
            .expect("cache lookup should exist");
        assert_eq!(expired_lookup.hit_kind, None);

        assert_eq!(cache.metrics.lookup_total.load(AtomicOrdering::Relaxed), 2);
        assert_eq!(cache.metrics.miss_total.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(cache.metrics.expired_total.load(AtomicOrdering::Relaxed), 1);
    }

    #[tokio::test]
    async fn cache_metrics_record_no_ttl_skip() {
        AppClock::start();
        let mut cache = test_cache(default_test_config());
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("servfail.example.", false, false));
        context.set_response({
            let mut response = Message::new();
            response.set_rcode(Rcode::ServFail);
            response
        });

        cache.execute_with_next(&mut context, None).await.unwrap();

        assert_eq!(
            cache
                .metrics
                .skip_no_ttl_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 0);
    }

    #[tokio::test]
    async fn cache_metrics_record_low_positive_ttl_skip() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.min_positive_ttl = Some(4);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        context.set_response({
            let mut response = Message::new();
            response.set_rcode(Rcode::NoError);
            response.add_answer(Record::from_rdata(
                Name::from_ascii("example.com.").unwrap(),
                3,
                RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
            ));
            response
        });

        cache.execute_with_next(&mut context, None).await.unwrap();

        assert_eq!(cache.cache_map.get().unwrap().len(), 0);
        assert_eq!(
            cache
                .metrics
                .skip_low_positive_ttl_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 0);
    }

    #[tokio::test]
    async fn lazy_cache_ttl_does_not_shorten_fresh_window() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let mut context = make_context(make_request_with_query("example.com.", false, false));

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let disposition = response_disposition_for_cache(&response, &key);
        cache.update_cache_entry(
            cache.cache_map.get().unwrap(),
            key.clone(),
            response,
            120,
            disposition,
        );

        let stored = cache
            .cache_map
            .get()
            .unwrap()
            .get_retained_cloned(&key, AppClock::elapsed_millis(), 0)
            .expect("entry should be present");
        assert_eq!(
            stored
                .expire_at_ms
                .saturating_sub(stored.value.fresh_until_ms)
                / 1000,
            0
        );
        assert_eq!(
            stored
                .value
                .fresh_until_ms
                .saturating_sub(stored.cache_time_ms)
                / 1000,
            120
        );
    }

    #[tokio::test]
    async fn stale_hit_triggers_only_one_background_refresh() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let calls = Arc::new(AtomicUsize::new(0));
        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(StubRefreshExecutor {
                calls: calls.clone(),
            }));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut context_a = make_context(make_request_with_query("example.com.", false, false));
        let mut context_b = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context_a, false).unwrap();

        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key.clone(),
            Arc::new(CacheItem::new(response, 120, now.saturating_sub(1_000))),
            now.saturating_sub(121_000),
            now.saturating_add(10_000),
            now.saturating_sub(100),
        );

        let _ = cache
            .execute_with_next(&mut context_a, Some(next.clone()))
            .await
            .unwrap();
        let _ = cache
            .execute_with_next(&mut context_b, Some(next))
            .await
            .unwrap();

        wait_until("lazy refresh should complete", || {
            cache
                .metrics
                .lazy_refresh_success_total
                .load(AtomicOrdering::Relaxed)
                == 1
        })
        .await;

        assert_eq!(calls.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            cache
                .metrics
                .lazy_refresh_started_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        assert_eq!(
            cache
                .metrics
                .lazy_refresh_success_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 1);
        let stored = cache
            .cache_map
            .get()
            .unwrap()
            .get_retained_cloned(&key, AppClock::elapsed_millis(), 0)
            .expect("entry should exist");
        assert!(
            stored
                .value
                .resp
                .has_answer_ip(|ip| ip == std::net::IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)))
        );
    }

    #[tokio::test]
    async fn lazy_refresh_does_not_update_address_key_with_cname_only_response() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(CnameOnlyRefreshExecutor));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let old_response = cacheable_response_for_domain("example.com.", 120);
        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key.clone(),
            Arc::new(CacheItem::new(old_response, 120, now.saturating_sub(1_000))),
            now.saturating_sub(121_000),
            now.saturating_add(10_000),
            now.saturating_sub(100),
        );

        let _ = cache
            .execute_with_next(&mut context, Some(next))
            .await
            .unwrap();
        wait_until("lazy refresh CNAME-only skip should be recorded", || {
            cache
                .metrics
                .lazy_refresh_failed_total
                .load(AtomicOrdering::Relaxed)
                == 1
        })
        .await;

        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 0);
        assert_eq!(
            cache
                .metrics
                .skip_incomplete_answer_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        let stored = cache
            .cache_map
            .get()
            .unwrap()
            .get_retained_cloned(&key, AppClock::elapsed_millis(), 0)
            .expect("old stale entry should remain present");
        assert!(
            stored
                .value
                .resp
                .has_answer_ip(|ip| ip == std::net::IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)))
        );
    }

    #[tokio::test]
    async fn lazy_refresh_metrics_record_failed_refresh() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(FailingRefreshExecutor));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key,
            Arc::new(CacheItem::new(response, 120, now.saturating_sub(1_000))),
            now.saturating_sub(121_000),
            now.saturating_add(10_000),
            now.saturating_sub(100),
        );

        let _ = cache
            .execute_with_next(&mut context, Some(next))
            .await
            .unwrap();
        wait_until("lazy refresh failure should be recorded", || {
            cache
                .metrics
                .lazy_refresh_failed_total
                .load(AtomicOrdering::Relaxed)
                == 1
        })
        .await;

        assert_eq!(
            cache
                .metrics
                .lazy_refresh_started_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        assert_eq!(
            cache
                .metrics
                .lazy_refresh_failed_total
                .load(AtomicOrdering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn lazy_refresh_skips_low_positive_ttl_response() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        cfg.min_positive_ttl = Some(4);
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(LowTtlRefreshExecutor));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let mut response = Message::new();
        response.set_rcode(Rcode::NoError);
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key.clone(),
            Arc::new(CacheItem::new(response, 120, now.saturating_sub(1_000))),
            now.saturating_sub(121_000),
            now.saturating_add(10_000),
            now.saturating_sub(100),
        );

        let _ = cache
            .execute_with_next(&mut context, Some(next))
            .await
            .unwrap();
        wait_until("lazy refresh low ttl skip should be recorded", || {
            cache
                .metrics
                .skip_low_positive_ttl_total
                .load(AtomicOrdering::Relaxed)
                == 1
        })
        .await;

        assert_eq!(
            cache
                .metrics
                .lazy_refresh_failed_total
                .load(AtomicOrdering::Relaxed),
            1
        );
        assert!(
            cache
                .cache_map
                .get()
                .unwrap()
                .get_retained_cloned(&key, AppClock::elapsed_millis(), 0)
                .is_none(),
            "low TTL refresh should evict the old stale cache entry"
        );
    }

    #[tokio::test]
    async fn lazy_refresh_low_ttl_skip_does_not_remove_newer_cache_entry() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.lazy_cache_ttl = Some(30);
        cfg.min_positive_ttl = Some(4);
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;

        let release = Arc::new(tokio::sync::Notify::new());
        let program = ChainProgram::single_with_next_executor_for_test(Arc::new(
            BlockingLowTtlRefreshExecutor {
                release: release.clone(),
            },
        ));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut context = make_context(make_request_with_query("example.com.", false, false));
        let key = Cache::build_cache_key(&mut context, false).unwrap();
        let mut stale_response = Message::new();
        stale_response.set_rcode(Rcode::NoError);
        stale_response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        stale_response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            120,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(1, 1, 1, 1))),
        ));

        let now = AppClock::elapsed_millis();
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key.clone(),
            Arc::new(CacheItem::new(
                stale_response,
                120,
                now.saturating_sub(1_000),
            )),
            now.saturating_sub(121_000),
            now.saturating_add(10_000),
            now.saturating_sub(100),
        );

        let _ = cache
            .execute_with_next(&mut context, Some(next))
            .await
            .unwrap();
        wait_until("lazy refresh should be waiting", || {
            cache
                .metrics
                .lazy_refresh_started_total
                .load(AtomicOrdering::Relaxed)
                == 1
        })
        .await;

        let mut newer_response = Message::new();
        newer_response.set_rcode(Rcode::NoError);
        newer_response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        newer_response.add_answer(Record::from_rdata(
            Name::from_ascii("example.com.").unwrap(),
            90,
            RData::A(crate::proto::rdata::A(Ipv4Addr::new(2, 2, 2, 2))),
        ));
        cache.cache_map.get().unwrap().insert_or_update_with_meta(
            key.clone(),
            Arc::new(CacheItem::new(
                newer_response,
                90,
                now.saturating_add(90_000),
            )),
            now.saturating_add(1),
            now.saturating_add(90_000),
            now.saturating_add(1),
        );

        release.notify_one();
        wait_until("lazy refresh low ttl skip should be recorded", || {
            cache
                .metrics
                .skip_low_positive_ttl_total
                .load(AtomicOrdering::Relaxed)
                == 1
        })
        .await;

        let stored = cache
            .cache_map
            .get()
            .unwrap()
            .get_retained_cloned(&key, AppClock::elapsed_millis(), 0)
            .expect("newer cache entry should remain present");
        assert!(
            stored
                .value
                .resp
                .has_answer_ip(|ip| ip == std::net::IpAddr::V4(Ipv4Addr::new(2, 2, 2, 2)))
        );
    }

    #[test]
    fn validate_config_rejects_zero_dump_interval_when_dump_file_is_set() {
        let cfg = CacheConfig {
            size: Some(128),
            lazy_cache_ttl: None,
            dump_file: Some("cache.dump".to_string()),
            dump_interval: Some(0),
            short_circuit: Some(false),
            cache_negative: Some(true),
            max_negative_ttl: Some(60),
            negative_ttl_without_soa: Some(60),
            max_positive_ttl: None,
            min_positive_ttl: None,
            ecs_in_key: None,
        };

        assert!(validate_cache_config(&cfg).is_err());
    }

    #[test]
    fn validate_config_rejects_zero_min_positive_ttl() {
        let mut cfg = default_test_config();
        cfg.min_positive_ttl = Some(0);

        assert!(validate_cache_config(&cfg).is_err());
    }

    #[test]
    fn validate_config_rejects_min_positive_ttl_above_max_positive_ttl() {
        let mut cfg = default_test_config();
        cfg.min_positive_ttl = Some(11);
        cfg.max_positive_ttl = Some(10);

        assert!(validate_cache_config(&cfg).is_err());
    }
    #[tokio::test]
    async fn persistence_readiness_and_load_failure_protection() {
        #[cfg(feature = "api")]
        let _guard = crate::api::global_api_test_guard().await;
        AppClock::start();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cache.dump");
        let baseline = super::persistence_test_dump();
        std::fs::write(&file, &baseline).unwrap();
        let mut cfg = default_test_config();
        cfg.dump_file = Some(file.to_string_lossy().into_owned());
        cfg.ecs_in_key = Some(true);

        // A fully restored candidate still cannot save pruned/merged data
        // until the owning startup operation finishes successfully.
        for (size, ecs, expected) in [(1, true, 1), (128, false, 2)] {
            let mut candidate_cfg = cfg.clone();
            candidate_cfg.size = Some(size);
            candidate_cfg.ecs_in_key = Some(ecs);
            let mut cache = test_cache(candidate_cfg);
            cache.init_for_test().await.unwrap();
            assert_eq!(cache.cache_map.get().unwrap().len(), expected);
            assert!(cache.dump_task_handle.lock().unwrap().is_none());
            cache.destroy().await.unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), baseline);
        }

        // Readiness after restoration creates the first periodic writer.
        let mut cache = test_cache(cfg.clone());
        cache.init_for_test().await.unwrap();
        assert_eq!(cache.cache_map.get().unwrap().len(), 4);
        assert!(cache.dump_task_handle.lock().unwrap().is_none());
        cache.on_ready();
        cache.on_ready(); // Repeated notifications must not spawn another task.
        cache.cache_map.get().unwrap().clear();
        cache
            .updated_keys
            .store(MINIMUM_CHANGES_TO_DUMP, Ordering::Relaxed);
        let handle = cache.dump_task_handle.lock().unwrap().clone().unwrap();
        handle.trigger().await;
        wait_until("ready periodic dump should write an empty cache", || {
            std::fs::read(&file).ok().is_some_and(|bytes| {
                bytes == persistence::dump_cache_to_bytes(cache.cache_map.get().unwrap()).unwrap()
            })
        })
        .await;
        cache.destroy().await.unwrap();
        let empty_dump = std::fs::read(&file).unwrap();
        assert_ne!(empty_dump, baseline);

        // File load failure must block both periodic and final saves, even if
        // startup succeeds and new in-memory updates reach the dump threshold.
        for bytes in [Vec::new(), b"invalid dump".to_vec()] {
            std::fs::write(&file, &bytes).unwrap();
            let mut cache = test_cache(cfg.clone());
            cache.init_for_test().await.unwrap();
            assert!(!cache.persistence_writable);
            assert!(cache.dump_task_handle.lock().unwrap().is_none());
            cache.on_ready();
            cache
                .updated_keys
                .store(MINIMUM_CHANGES_TO_DUMP, Ordering::Relaxed);
            assert!(cache.dump_task_handle.lock().unwrap().is_none());
            cache.destroy().await.unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), bytes);
        }

        // A missing dump and a valid serialized empty cache are writable.
        std::fs::remove_file(&file).unwrap();
        for _ in 0..2 {
            let mut cache = test_cache(cfg.clone());
            cache.init_for_test().await.unwrap();
            cache.on_ready();
            cache.destroy().await.unwrap();
            assert!(cache.persistence_writable);
            assert_eq!(std::fs::read(&file).unwrap(), empty_dump);
        }

        // A periodic-registration failure is best effort after readiness; a
        // valid final shutdown snapshot must remain possible.
        let mut unschedulable = cfg.clone();
        unschedulable.dump_interval = Some(u64::MAX);
        let mut cache = test_cache(unschedulable);
        cache.init_for_test().await.unwrap();
        cache.on_ready();
        assert!(cache.dump_task_handle.lock().unwrap().is_none());
        cache.destroy().await.unwrap();
        assert!(cache.persistence_writable);
        assert_eq!(std::fs::read(&file).unwrap(), empty_dump);

        // A directory deterministically exercises read failure on all
        // platforms.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let mut cache = test_cache(cfg);
        cache.init_for_test().await.unwrap();
        cache.on_ready();
        cache.destroy().await.unwrap();
        assert!(!cache.persistence_writable);
        assert!(file.is_dir());
    }

    #[test]
    fn persistence_init_waits_for_restore_or_io_timeout() {
        AppClock::start();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("slow.dump");
        let baseline = super::persistence_test_dump();
        for timed_out in [false, true] {
            std::fs::write(&file, &baseline).unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(timed_out)
                .max_blocking_threads(1)
                .build()
                .unwrap();
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            // Hold the only blocking worker to control metadata/read
            // completion. Channel disconnection releases it if the assertions
            // unwind.
            let blocker = runtime.spawn_blocking(move || {
                started_tx.send(()).unwrap();
                let _ = release_rx.recv();
            });
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            runtime.block_on(async {
                #[cfg(feature = "api")]
                let _guard = crate::api::global_api_test_guard().await;
                let mut cfg = default_test_config();
                cfg.dump_file = Some(file.to_string_lossy().into_owned());
                cfg.ecs_in_key = Some(true);
                let mut cache = test_cache(cfg);
                let mut init = Box::pin(cache.init_for_test());
                assert!(futures::poll!(init.as_mut()).is_pending());
                if timed_out {
                    tokio::time::advance(persistence::LOAD_IO_TIMEOUT + Duration::from_secs(1))
                        .await;
                    init.await.unwrap();
                    assert!(!cache.persistence_writable);
                    assert_eq!(cache.cache_map.get().unwrap().len(), 0);
                    cache.on_ready();
                    assert!(cache.dump_task_handle.lock().unwrap().is_none());
                    cache.destroy().await.unwrap();
                    assert_eq!(std::fs::read(&file).unwrap(), baseline);
                    release_tx.send(()).unwrap();
                } else {
                    release_tx.send(()).unwrap();
                    tokio::time::timeout(Duration::from_secs(5), init)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(cache.persistence_writable);
                    assert_eq!(cache.cache_map.get().unwrap().len(), 4);
                    cache.on_ready();
                    cache.destroy().await.unwrap();
                }
                blocker.await.unwrap();
            });
        }
    }

    #[tokio::test]
    async fn cold_start_single_flight_coalesces_concurrent_misses() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;
        let cache = Arc::new(cache);

        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());

        #[derive(Debug)]
        struct BarrierUpstream {
            calls: Arc<AtomicUsize>,
            release: Arc<tokio::sync::Notify>,
        }

        #[async_trait]
        impl Plugin for BarrierUpstream {
            fn tag(&self) -> &str {
                "barrier_upstream"
            }
        }

        #[async_trait]
        impl Executor for BarrierUpstream {
            async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
                self.calls.fetch_add(1, AtomicOrdering::SeqCst);
                self.release.notified().await;
                let mut resp = cacheable_response_for_domain("coalesce.example.", 60);
                resp.set_id(context.request.id());
                context.set_response(resp);
                Ok(ExecStep::Stop)
            }
        }

        let program = ChainProgram::single_with_next_executor_for_test(Arc::new(BarrierUpstream {
            calls: calls.clone(),
            release: release.clone(),
        }));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut handles = Vec::new();
        for id in 0..32u16 {
            let cache = cache.clone();
            let next = next.clone();
            handles.push(tokio::spawn(async move {
                let mut req = make_request_with_query("coalesce.example.", false, false);
                req.set_id(100 + id);
                let mut ctx = make_context(req);
                cache
                    .execute_with_next(&mut ctx, Some(next))
                    .await
                    .expect("query should succeed");
                let resp = ctx.response().expect("response must be populated");
                assert_eq!(resp.id(), 100 + id);
                assert_eq!(resp.answers().len(), 1);
            }));
        }

        wait_until("leader should reach upstream", || {
            calls.load(AtomicOrdering::SeqCst) == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);

        release.notify_waiters();
        for handle in handles {
            tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .expect("follower must not deadlock")
                .unwrap();
        }
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
        assert!(cache.cold_flights.is_idle());
        assert_eq!(cache.metrics.lookup_total.load(AtomicOrdering::Relaxed), 32);
        assert_eq!(cache.metrics.miss_total.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(
            cache.metrics.fresh_hit_total.load(AtomicOrdering::Relaxed),
            31
        );
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 1);
    }

    #[tokio::test]
    async fn cold_start_single_flight_shares_uncacheable_leader_response() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;
        let cache = Arc::new(cache);

        let calls = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(tokio::sync::Notify::new());

        #[derive(Debug)]
        struct ServfailUpstream {
            calls: Arc<AtomicUsize>,
            release: Arc<tokio::sync::Notify>,
        }

        #[async_trait]
        impl Plugin for ServfailUpstream {
            fn tag(&self) -> &str {
                "servfail_upstream"
            }
        }

        #[async_trait]
        impl Executor for ServfailUpstream {
            async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
                self.calls.fetch_add(1, AtomicOrdering::SeqCst);
                self.release.notified().await;
                let mut resp = Message::new();
                resp.set_id(context.request.id());
                resp.set_rcode(Rcode::ServFail);
                context.set_response(resp);
                Ok(ExecStep::Stop)
            }
        }

        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(ServfailUpstream {
                calls: calls.clone(),
                release: release.clone(),
            }));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut handles = Vec::new();
        for id in 0..16u16 {
            let cache = cache.clone();
            let next = next.clone();
            handles.push(tokio::spawn(async move {
                let mut req = make_request_with_query("servfail.example.", false, false);
                req.set_id(500 + id);
                let mut ctx = make_context(req);
                cache
                    .execute_with_next(&mut ctx, Some(next))
                    .await
                    .expect("query should complete");
                let resp = ctx.response().expect("response must be populated");
                assert_eq!(resp.id(), 500 + id);
                assert_eq!(resp.rcode(), Rcode::ServFail);
            }));
        }

        wait_until("leader should reach upstream", || {
            calls.load(AtomicOrdering::SeqCst) == 1
        })
        .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        release.notify_waiters();
        for handle in handles {
            tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .expect("followers must reuse the leader response")
                .unwrap();
        }
        // One upstream lookup for all 16 requests even though SERVFAIL is not
        // cached.
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
        assert!(cache.cold_flights.is_idle());
        assert_eq!(cache.metrics.lookup_total.load(AtomicOrdering::Relaxed), 16);
        assert_eq!(cache.metrics.miss_total.load(AtomicOrdering::Relaxed), 16);
        assert_eq!(cache.metrics.insert_total.load(AtomicOrdering::Relaxed), 0);
    }

    #[tokio::test]
    async fn cold_start_single_flight_wakes_followers_on_leader_error() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;
        let cache = Arc::new(cache);

        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(FailingRefreshExecutor));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let mut handles = Vec::new();
        for _ in 0..8 {
            let cache = cache.clone();
            let next = next.clone();
            handles.push(tokio::spawn(async move {
                let mut ctx = make_context(make_request_with_query("fail.example.", false, false));
                cache.execute_with_next(&mut ctx, Some(next)).await
            }));
        }
        for handle in handles {
            let res = tokio::time::timeout(Duration::from_secs(2), handle)
                .await
                .expect("follower must wake after leader error")
                .unwrap();
            assert!(res.is_err());
        }
        assert!(cache.cold_flights.is_idle());
        assert_eq!(cache.metrics.lookup_total.load(AtomicOrdering::Relaxed), 8);
        assert_eq!(cache.metrics.miss_total.load(AtomicOrdering::Relaxed), 8);
        assert_eq!(
            cache.metrics.fresh_hit_total.load(AtomicOrdering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn cold_start_single_flight_wakes_followers_when_leader_is_cancelled() {
        AppClock::start();
        let mut cfg = default_test_config();
        cfg.short_circuit = Some(true);
        let mut cache = test_cache(cfg);
        let _ = cache.init_for_test().await;
        let cache = Arc::new(cache);

        let calls = Arc::new(AtomicUsize::new(0));
        let first_entered = Arc::new(tokio::sync::Notify::new());

        #[derive(Debug)]
        struct CancelFirstUpstream {
            calls: Arc<AtomicUsize>,
            first_entered: Arc<tokio::sync::Notify>,
        }

        #[async_trait]
        impl Plugin for CancelFirstUpstream {
            fn tag(&self) -> &str {
                "cancel_first_upstream"
            }
        }

        #[async_trait]
        impl Executor for CancelFirstUpstream {
            async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
                let call = self.calls.fetch_add(1, AtomicOrdering::SeqCst);
                if call == 0 {
                    self.first_entered.notify_waiters();
                    std::future::pending::<()>().await;
                }
                let mut resp = cacheable_response_for_domain("cancel.example.", 60);
                resp.set_id(context.request.id());
                context.set_response(resp);
                Ok(ExecStep::Stop)
            }
        }

        let program =
            ChainProgram::single_with_next_executor_for_test(Arc::new(CancelFirstUpstream {
                calls: calls.clone(),
                first_entered: first_entered.clone(),
            }));
        let next = ExecutorNext::from_program_for_test(program, 0);

        let entered = first_entered.notified();
        tokio::pin!(entered);
        entered.as_mut().enable();

        let leader = {
            let cache = cache.clone();
            let next = next.clone();
            tokio::spawn(async move {
                let mut ctx =
                    make_context(make_request_with_query("cancel.example.", false, false));
                let _ = cache.execute_with_next(&mut ctx, Some(next)).await;
            })
        };
        entered.await;

        let follower = {
            let cache = cache.clone();
            let next = next.clone();
            tokio::spawn(async move {
                let mut req = make_request_with_query("cancel.example.", false, false);
                req.set_id(42);
                let mut ctx = make_context(req);
                cache
                    .execute_with_next(&mut ctx, Some(next))
                    .await
                    .expect("follower should succeed after leader cancellation");
                assert_eq!(ctx.response().expect("response expected").id(), 42);
            })
        };

        tokio::time::sleep(Duration::from_millis(15)).await;
        leader.abort();
        let _ = leader.await;

        tokio::time::timeout(Duration::from_secs(2), follower)
            .await
            .expect("follower must wake when leader is aborted")
            .unwrap();
        assert!(cache.cold_flights.is_idle());
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 2);
    }
}
