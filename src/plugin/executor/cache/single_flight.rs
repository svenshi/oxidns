// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bounded single-flight table that coalesces concurrent cold cache misses.
//!
//! The table is a fixed array of slots allocated when the cache is created,
//! so an uncontended miss only hashes the key and performs a few atomic
//! operations: no allocation, no map lock, and no wake-up when nobody waits.
//! Followers of an in-flight lookup wait for the leader, then either read the
//! entry it cached or, when the response was not cacheable, the response the
//! leader shared for them. Contended state (shared response and its key) is
//! only allocated while followers are actually waiting.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ahash::RandomState;
use tokio::sync::Notify;

use super::key::CacheKey;
use crate::proto::Message;

/// Consecutive slots probed for one key before giving up on coalescing.
const PROBE_SLOTS: usize = 4;
const MIN_SLOTS: usize = 64;
const MAX_SLOTS: usize = 512;

const FREE: u64 = 0;
const CLAIMING: u64 = u64::MAX;

/// Response a leader published for the followers of one flight.
type SharedResponse = (u64, CacheKey, Arc<Message>);

#[derive(Default)]
struct Slot {
    /// `FREE`, `CLAIMING`, or the normalized hash of the in-flight key.
    key_hash: AtomicU64,
    /// Identity of the leader's request context (detects re-entrant lookups).
    owner: AtomicUsize,
    /// Incremented on every claim; ties shared responses to one flight.
    generation: AtomicU64,
    /// Followers currently registered on this slot.
    waiters: AtomicU32,
    shared: Mutex<Option<SharedResponse>>,
    notify: Notify,
}

impl Slot {
    fn is_current(&self, key_hash: u64, generation: u64) -> bool {
        self.key_hash.load(Ordering::SeqCst) == key_hash
            && self.generation.load(Ordering::SeqCst) == generation
    }
}

pub(super) struct ColdFlights {
    hasher: RandomState,
    mask: usize,
    slots: Box<[Slot]>,
}

impl std::fmt::Debug for ColdFlights {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColdFlights")
            .field("slots", &self.slots.len())
            .finish()
    }
}

/// Outcome of joining the single-flight table for one cache miss.
pub(super) enum ColdFlight<'a> {
    /// This request performs the lookup; dropping the guard releases waiters.
    Leader(LeaderGuard<'a>),
    /// Another request is already resolving the same key.
    Follower(FollowerTicket<'a>),
    /// No coalescing: the probed slots are busy, or the request re-entered
    /// the cache while it is itself the leader for this key.
    Bypass,
}

impl ColdFlights {
    /// Size the table from the configured cache size.
    pub(super) fn new(cache_size: usize) -> Self {
        let len = (cache_size / 16)
            .max(1)
            .next_power_of_two()
            .clamp(MIN_SLOTS, MAX_SLOTS);
        Self {
            hasher: RandomState::new(),
            mask: len - 1,
            slots: (0..len).map(|_| Slot::default()).collect(),
        }
    }

    /// Join the flight for `key`. `owner` identifies the calling request so a
    /// re-entrant lookup never waits for itself.
    pub(super) fn acquire(&self, key: &CacheKey, owner: usize) -> ColdFlight<'_> {
        let key_hash = self.hasher.hash_one(key).clamp(FREE + 1, CLAIMING - 1);
        let start = key_hash as usize;

        for i in 0..PROBE_SLOTS {
            let slot = &self.slots[start.wrapping_add(i) & self.mask];
            if slot.key_hash.load(Ordering::Acquire) != key_hash {
                continue;
            }
            if slot.owner.load(Ordering::Acquire) == owner {
                return ColdFlight::Bypass;
            }
            let generation = slot.generation.load(Ordering::Acquire);
            // Re-check so `generation` belongs to a flight for this key.
            if slot.key_hash.load(Ordering::Acquire) == key_hash {
                return ColdFlight::Follower(FollowerTicket {
                    slot,
                    key_hash,
                    generation,
                });
            }
        }

        for i in 0..PROBE_SLOTS {
            let slot = &self.slots[start.wrapping_add(i) & self.mask];
            if slot
                .key_hash
                .compare_exchange(FREE, CLAIMING, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                let generation = slot.generation.load(Ordering::Relaxed).wrapping_add(1);
                slot.generation.store(generation, Ordering::Relaxed);
                slot.owner.store(owner, Ordering::Relaxed);
                // Publishing the key releases `generation` and `owner`.
                slot.key_hash.store(key_hash, Ordering::SeqCst);
                return ColdFlight::Leader(LeaderGuard { slot, generation });
            }
        }
        ColdFlight::Bypass
    }

    #[cfg(test)]
    pub(super) fn is_idle(&self) -> bool {
        self.slots.iter().all(|slot| {
            slot.key_hash.load(Ordering::SeqCst) == FREE
                && slot.waiters.load(Ordering::SeqCst) == 0
                && slot.shared.lock().map(|s| s.is_none()).unwrap_or(false)
        })
    }
}

pub(super) struct LeaderGuard<'a> {
    slot: &'a Slot,
    generation: u64,
}

impl LeaderGuard<'_> {
    /// Hand an uncached response to the followers waiting on this flight.
    /// Does nothing when no follower is registered.
    pub(super) fn share(&self, key: &CacheKey, response: &Message) {
        if self.slot.waiters.load(Ordering::SeqCst) == 0 {
            return;
        }
        if let Ok(mut shared) = self.slot.shared.lock() {
            *shared = Some((self.generation, key.clone(), Arc::new(response.clone())));
        }
    }
}

impl Drop for LeaderGuard<'_> {
    fn drop(&mut self) {
        self.slot.owner.store(0, Ordering::Relaxed);
        self.slot.key_hash.store(FREE, Ordering::SeqCst);
        // Pairs with the follower's SeqCst registration: either the follower
        // sees the slot released, or this load sees the follower.
        if self.slot.waiters.load(Ordering::SeqCst) > 0 {
            self.slot.notify.notify_waiters();
        }
    }
}

pub(super) struct FollowerTicket<'a> {
    slot: &'a Slot,
    key_hash: u64,
    generation: u64,
}

impl FollowerTicket<'_> {
    /// Wait for the leader (at most `limit`) and return the response it
    /// shared for `key`, if any.
    pub(super) async fn wait(self, key: &CacheKey, limit: Duration) -> Option<Arc<Message>> {
        let registration = Registration::new(self.slot, self.generation);
        let notified = self.slot.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.slot.is_current(self.key_hash, self.generation) {
            let _ = tokio::time::timeout(limit, notified).await;
        }
        registration.shared_for(key)
    }
}

/// Follower registration; the last follower to leave frees the shared
/// response, including when the waiting task is cancelled.
struct Registration<'a> {
    slot: &'a Slot,
    generation: u64,
}

impl<'a> Registration<'a> {
    fn new(slot: &'a Slot, generation: u64) -> Self {
        slot.waiters.fetch_add(1, Ordering::SeqCst);
        Self { slot, generation }
    }

    fn shared_for(&self, key: &CacheKey) -> Option<Arc<Message>> {
        let shared = self.slot.shared.lock().ok()?;
        match shared.as_ref() {
            Some((generation, shared_key, response))
                if *generation == self.generation && shared_key == key =>
            {
                Some(response.clone())
            }
            _ => None,
        }
    }
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if self.slot.waiters.fetch_sub(1, Ordering::SeqCst) == 1
            && let Ok(mut shared) = self.slot.shared.lock()
            && shared
                .as_ref()
                .is_some_and(|(generation, _, _)| *generation == self.generation)
        {
            *shared = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{DNSClass, RecordType};

    fn key(domain: &str) -> CacheKey {
        CacheKey {
            domain: domain.to_string(),
            record_type: RecordType::A,
            dns_class: DNSClass::IN,
            do_bit: false,
            cd_bit: false,
            ecs_scope: None,
        }
    }

    #[test]
    fn table_size_scales_with_cache_size() {
        assert_eq!(ColdFlights::new(0).slots.len(), MIN_SLOTS);
        assert_eq!(ColdFlights::new(4096).slots.len(), 256);
        assert_eq!(ColdFlights::new(1_000_000).slots.len(), MAX_SLOTS);
    }

    #[test]
    fn same_owner_bypasses_its_own_flight() {
        let flights = ColdFlights::new(1024);
        let k = key("reentrant.example.");
        let ColdFlight::Leader(leader) = flights.acquire(&k, 7) else {
            panic!("first lookup must lead");
        };
        assert!(matches!(flights.acquire(&k, 7), ColdFlight::Bypass));
        assert!(matches!(flights.acquire(&k, 8), ColdFlight::Follower(_)));
        drop(leader);
        assert!(flights.is_idle());
    }

    #[tokio::test]
    async fn follower_receives_shared_response_and_frees_it() {
        let flights = Arc::new(ColdFlights::new(1024));
        let k = key("shared.example.");
        let ColdFlight::Leader(leader) = flights.acquire(&k, 1) else {
            panic!("first lookup must lead");
        };
        let ColdFlight::Follower(ticket) = flights.acquire(&k, 2) else {
            panic!("second lookup must follow");
        };
        let waiter = ticket.wait(&k, Duration::from_secs(2));
        tokio::pin!(waiter);
        // Poll once so the follower registers before the leader shares.
        assert!(futures::poll!(waiter.as_mut()).is_pending());

        let mut response = Message::new();
        response.set_id(99);
        leader.share(&k, &response);
        drop(leader);

        let shared = waiter.await.expect("follower must get the shared response");
        assert_eq!(shared.id(), 99);
        assert!(flights.is_idle());
    }

    #[tokio::test]
    async fn shared_response_is_not_returned_for_another_key() {
        let flights = ColdFlights::new(1024);
        let k = key("a.example.");
        let ColdFlight::Leader(leader) = flights.acquire(&k, 1) else {
            panic!("first lookup must lead");
        };
        let ColdFlight::Follower(ticket) = flights.acquire(&k, 2) else {
            panic!("second lookup must follow");
        };
        let other = key("b.example.");
        let waiter = ticket.wait(&other, Duration::from_secs(2));
        tokio::pin!(waiter);
        assert!(futures::poll!(waiter.as_mut()).is_pending());
        leader.share(&k, &Message::new());
        drop(leader);
        assert!(waiter.await.is_none());
        assert!(flights.is_idle());
    }

    #[test]
    fn uncontended_share_does_not_allocate_state() {
        let flights = ColdFlights::new(1024);
        let k = key("alone.example.");
        let ColdFlight::Leader(leader) = flights.acquire(&k, 1) else {
            panic!("first lookup must lead");
        };
        leader.share(&k, &Message::new());
        drop(leader);
        assert!(flights.is_idle());
    }
}
