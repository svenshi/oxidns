// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Lease bookkeeping for injected host routes.
//!
//! BGP paths never expire on their own, so leases are reference-counted by the
//! domain that reported each address. A refreshed answer extends the lease; an
//! answer that stops reporting an address simply lets its lease expire.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::IpAddr;

use super::config::TtlPolicy;
use crate::plugin::executor::gobgp::observe::Observation;
use crate::plugin::executor::gobgp::path::is_announceable;

/// One injected prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Lease {
    /// Epoch seconds at which the lease expires; `None` means "never".
    pub(super) expires_at: Option<u64>,
    /// Domains currently reporting this address.
    pub(super) domains: HashSet<String>,
}

/// Work produced by applying one observation.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ApplyOutcome {
    /// Newly tracked prefixes that must be injected.
    pub(super) add: Vec<IpAddr>,
}

#[derive(Debug, Default)]
pub(super) struct LeaseTable {
    leases: BTreeMap<IpAddr, Lease>,
}

impl LeaseTable {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Prefixes that should currently be present in the RIB.
    pub(super) fn desired(&self) -> BTreeSet<IpAddr> {
        self.leases.keys().copied().collect()
    }

    /// Apply one answer set. `now` is epoch seconds.
    pub(super) fn apply(
        &mut self,
        observation: &Observation,
        policy: TtlPolicy,
        now: u64,
    ) -> ApplyOutcome {
        let mut outcome = ApplyOutcome::default();

        // A refresh only extends leases. An address that drops out of the
        // answer is left alone until its own TTL expires: rotating CDN answers
        // would otherwise withdraw a prefix that clients still hold from cache,
        // and their traffic would fall back to the physical path.
        for observed_addr in &observation.addrs {
            if !is_announceable(observed_addr.addr) {
                continue;
            }
            let expires_at = policy
                .lease_secs(observed_addr.ttl)
                .map(|secs| now.saturating_add(u64::from(secs)));
            match self.leases.get_mut(&observed_addr.addr) {
                Some(lease) => {
                    lease.domains.insert(observation.domain.clone());
                    lease.expires_at = expires_at;
                }
                None => {
                    self.leases.insert(
                        observed_addr.addr,
                        Lease {
                            expires_at,
                            domains: HashSet::from([observation.domain.clone()]),
                        },
                    );
                    outcome.add.push(observed_addr.addr);
                }
            }
        }

        outcome
    }

    /// Remove and return every lease expired at `now`.
    pub(super) fn expire(&mut self, now: u64) -> Vec<IpAddr> {
        let expired: Vec<IpAddr> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.expires_at.is_some_and(|at| at <= now))
            .map(|(address, _)| *address)
            .collect();
        for address in &expired {
            self.leases.remove(address);
        }
        expired
    }

    /// Drop reporting domains that no longer satisfy `keep`.
    ///
    /// Returns addresses whose lease lost every reporting domain. A lease is
    /// kept while at least one of its domains survives, so an address shared by
    /// several domains outlives the removal of one. Leases with no recorded
    /// domain (configured persistent routes and snapshot entries that never
    /// carried one) are left untouched, because no domain can justify or revoke
    /// them.
    pub(super) fn prune_domains(&mut self, keep: impl Fn(&str) -> bool) -> Vec<IpAddr> {
        let mut dropped = Vec::new();
        self.leases.retain(|address, lease| {
            if lease.domains.is_empty() {
                return true;
            }
            lease.domains.retain(|domain| keep(domain));
            if lease.domains.is_empty() {
                dropped.push(*address);
                return false;
            }
            true
        });
        dropped
    }

    /// Insert a lease without treating it as newly observed (snapshot restore).
    pub(super) fn seed(&mut self, address: IpAddr, expires_at: Option<u64>, domains: Vec<String>) {
        // A snapshot written by an older build can still hold sinkhole or
        // private addresses; never resurrect those.
        if !is_announceable(address) {
            return;
        }
        self.leases.insert(
            address,
            Lease {
                expires_at,
                domains: domains.into_iter().collect(),
            },
        );
    }

    /// Insert a never-expiring lease (configured persistent route).
    pub(super) fn seed_persistent(&mut self, address: IpAddr) {
        let entry = self.leases.entry(address).or_insert_with(|| Lease {
            expires_at: None,
            domains: HashSet::new(),
        });
        entry.expires_at = None;
    }

    /// Drop everything and return the prefixes that were held.
    pub(super) fn drain(&mut self) -> Vec<IpAddr> {
        let addresses: Vec<IpAddr> = self.leases.keys().copied().collect();
        self.leases.clear();
        addresses
    }

    pub(super) fn snapshot(&self) -> Vec<(IpAddr, Option<u64>, Vec<String>)> {
        self.leases
            .iter()
            .map(|(address, lease)| {
                let mut domains: Vec<String> = lease.domains.iter().cloned().collect();
                domains.sort();
                (*address, lease.expires_at, domains)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::executor::gobgp::observe::ObservedAddr;

    fn addr(raw: &str) -> IpAddr {
        raw.parse().expect("ip")
    }

    fn observation(domain: &str, addrs: &[(&str, u32)]) -> Observation {
        Observation {
            domain: domain.to_string(),
            addrs: addrs
                .iter()
                .map(|(raw, ttl)| ObservedAddr {
                    addr: addr(raw),
                    ttl: *ttl,
                })
                .collect(),
        }
    }

    fn answer() -> TtlPolicy {
        TtlPolicy::Answer {
            default: 300,
            min: 60,
            max: 3600,
        }
    }

    #[test]
    fn non_announceable_answers_are_ignored() {
        let mut table = LeaseTable::new();
        let outcome = table.apply(
            &observation(
                "ads.example",
                &[("0.0.0.0", 120), ("127.0.0.1", 120), ("203.0.113.5", 120)],
            ),
            answer(),
            1000,
        );
        assert_eq!(outcome.add, vec![addr("203.0.113.5")]);
        assert_eq!(table.desired().len(), 1);
    }

    #[test]
    fn snapshot_does_not_resurrect_sinkholes() {
        let mut table = LeaseTable::new();
        table.seed(
            addr("0.0.0.0"),
            Some(9_999_999_999),
            vec!["ads.example".into()],
        );
        table.seed(
            addr("203.0.113.6"),
            Some(9_999_999_999),
            vec!["ok.example".into()],
        );
        assert_eq!(table.desired(), BTreeSet::from([addr("203.0.113.6")]));
    }

    #[test]
    fn first_answer_adds_every_address() {
        let mut table = LeaseTable::new();
        let outcome = table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );
        assert_eq!(outcome.add, vec![addr("203.0.113.1")]);
        assert_eq!(table.desired().len(), 1);
    }

    #[test]
    fn repeat_answer_refreshes_without_readding() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );
        let outcome = table.apply(
            &observation("a.example", &[("203.0.113.1", 600)]),
            answer(),
            1100,
        );
        assert!(outcome.add.is_empty());
    }

    /// A rotating answer must not withdraw the previous address: clients may
    /// still hold it from cache, and losing its route sends them to the
    /// physical path.
    #[test]
    fn changed_answer_keeps_the_old_address_until_expiry() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );
        let outcome = table.apply(
            &observation("a.example", &[("203.0.113.2", 120)]),
            answer(),
            1060,
        );
        assert_eq!(outcome.add, vec![addr("203.0.113.2")]);
        assert_eq!(table.desired().len(), 2, "old lease survives");

        // Expiry still retires it 120s after its last observation.
        assert_eq!(table.expire(1120), vec![addr("203.0.113.1")]);
    }

    #[test]
    fn address_shared_by_two_domains_survives_one_change() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );
        table.apply(
            &observation("b.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );

        let outcome = table.apply(
            &observation("a.example", &[("203.0.113.9", 120)]),
            answer(),
            1100,
        );
        assert_eq!(outcome.add, vec![addr("203.0.113.9")]);
        assert!(table.desired().contains(&addr("203.0.113.1")));
    }

    #[test]
    fn lease_expires_after_its_ttl() {
        let mut table = LeaseTable::new();
        // min clamp raises a tiny TTL to 60.
        table.apply(
            &observation("a.example", &[("203.0.113.1", 5)]),
            answer(),
            1000,
        );
        assert!(table.expire(1059).is_empty());
        assert_eq!(table.expire(1060), vec![addr("203.0.113.1")]);
    }

    #[test]
    fn persist_policy_never_expires() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 5)]),
            TtlPolicy::Persist,
            1000,
        );
        assert!(table.expire(u64::MAX / 2).is_empty());
    }

    #[test]
    fn persistent_route_is_not_expired() {
        let mut table = LeaseTable::new();
        table.seed_persistent(addr("203.0.113.1"));
        assert!(table.expire(u64::MAX / 2).is_empty());
        assert_eq!(table.desired().len(), 1);
    }

    #[test]
    fn prune_drops_domains_missing_from_the_set() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );

        let dropped = table.prune_domains(|domain| domain == "b.example");

        assert_eq!(dropped, vec![addr("203.0.113.1")]);
        assert!(table.desired().is_empty());
    }

    #[test]
    fn prune_keeps_leases_whose_domain_stays_in_the_set() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );

        let dropped = table.prune_domains(|domain| domain == "a.example");

        assert!(dropped.is_empty());
        assert_eq!(table.desired(), BTreeSet::from([addr("203.0.113.1")]));
    }

    #[test]
    fn shared_address_survives_while_one_domain_remains() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );
        table.apply(
            &observation("b.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );

        let dropped = table.prune_domains(|domain| domain == "b.example");

        assert!(dropped.is_empty());
        assert_eq!(table.desired(), BTreeSet::from([addr("203.0.113.1")]));
        // Only the removed domain leaves the reporting set.
        let snapshot = table.snapshot();
        assert_eq!(snapshot[0].2, vec!["b.example".to_string()]);
    }

    #[test]
    fn persistent_route_survives_domain_prune() {
        let mut table = LeaseTable::new();
        table.seed_persistent(addr("203.0.113.1"));

        let dropped = table.prune_domains(|_| false);

        assert!(dropped.is_empty());
        assert_eq!(table.desired(), BTreeSet::from([addr("203.0.113.1")]));
    }

    #[test]
    fn prune_drops_domains_restored_from_snapshot() {
        let mut table = LeaseTable::new();
        table.seed(
            addr("203.0.113.1"),
            Some(9_999_999_999),
            vec!["gone.example".into()],
        );

        let dropped = table.prune_domains(|_| false);

        assert_eq!(dropped, vec![addr("203.0.113.1")]);
        assert!(table.desired().is_empty());
    }

    #[test]
    fn snapshot_round_trip_keeps_domains() {
        let mut table = LeaseTable::new();
        table.apply(
            &observation("a.example", &[("203.0.113.1", 120)]),
            answer(),
            1000,
        );
        let snapshot = table.snapshot();
        let mut restored = LeaseTable::new();
        for (address, expires_at, domains) in snapshot {
            restored.seed(address, expires_at, domains);
        }
        assert_eq!(restored.desired(), table.desired());
    }
}
