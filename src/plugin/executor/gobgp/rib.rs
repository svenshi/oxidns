// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Diff between desired prefixes and the live RIB.
//!
//! Prefixes are classified by the ownership identifier carried on each path, so
//! several instances can share one table: paths tagged with any *recognized*
//! identifier are left alone, while paths from unknown writers are evicted for
//! the prefixes we want to announce.

use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;

use super::path::parse_prefix;
use super::proto::Destination;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Desired but not announced by any recognized identifier.
    pub(crate) missing: Vec<IpAddr>,
    /// Ours, but no longer desired.
    pub(crate) orphans: Vec<IpAddr>,
    /// Desired prefixes currently held by an unrecognized identifier, paired
    /// with that identifier so the exact path can be withdrawn.
    pub(crate) foreign: Vec<(IpAddr, u32)>,
}

impl Plan {
    pub(crate) fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.orphans.is_empty() && self.foreign.is_empty()
    }
}

fn prefix_of(destination: &Destination) -> Option<IpAddr> {
    parse_prefix(&destination.prefix).or_else(|| {
        destination
            .paths
            .iter()
            .find_map(|path| path.prefix_string().and_then(|p| parse_prefix(&p)))
    })
}

/// Compare the desired set against the RIB for one address family.
pub(crate) fn plan(
    desired: &BTreeSet<IpAddr>,
    actual: &[Destination],
    own: u32,
    recognized: &HashSet<u32>,
) -> Plan {
    let mut plan = Plan::default();
    let mut announced = BTreeSet::new();

    for destination in actual {
        let Some(address) = prefix_of(destination) else {
            continue;
        };
        let identifiers: Vec<u32> = destination
            .paths
            .iter()
            .map(|path| path.identifier)
            .collect();

        let known = identifiers
            .iter()
            .any(|identifier| recognized.contains(identifier));

        if known {
            announced.insert(address);
            // Only our own paths are ours to retire; siblings clean up theirs.
            if !desired.contains(&address) && identifiers.contains(&own) {
                plan.orphans.push(address);
            }
            continue;
        }

        // Unknown writer on a prefix we want: evict it, then announce ours.
        if desired.contains(&address) {
            for identifier in identifiers {
                if !recognized.contains(&identifier) {
                    plan.foreign.push((address, identifier));
                }
            }
        }
    }

    plan.missing = desired.difference(&announced).copied().collect();
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::executor::gobgp::path::host_route;

    const OWN: u32 = 1001;
    const SIBLING: u32 = 1002;

    fn recognized() -> HashSet<u32> {
        HashSet::from([OWN, SIBLING])
    }

    fn destination(prefix: &str, identifier: u32) -> Destination {
        let address: IpAddr = prefix
            .split('/')
            .next()
            .expect("address")
            .parse()
            .expect("ip");
        let mut path = host_route(address, "192.0.2.254", None, identifier);
        path.pattrs.clear();
        Destination {
            prefix: prefix.to_string(),
            paths: vec![path],
        }
    }

    fn addr(raw: &str) -> IpAddr {
        raw.parse().expect("ip")
    }

    fn desired(raw: &[&str]) -> BTreeSet<IpAddr> {
        raw.iter().map(|item| addr(item)).collect()
    }

    #[test]
    fn reports_missing_and_orphans() {
        let actual = vec![
            destination("203.0.113.1/32", OWN),
            destination("203.0.113.2/32", OWN),
        ];
        let plan = plan(
            &desired(&["203.0.113.1", "203.0.113.9"]),
            &actual,
            OWN,
            &recognized(),
        );
        assert_eq!(plan.missing, vec![addr("203.0.113.9")]);
        assert_eq!(plan.orphans, vec![addr("203.0.113.2")]);
        assert!(plan.foreign.is_empty());
    }

    #[test]
    fn sibling_prefix_is_recognized_and_untouched() {
        let actual = vec![destination("203.0.113.1/32", SIBLING)];
        let plan = plan(&desired(&["203.0.113.1"]), &actual, OWN, &recognized());
        assert!(plan.is_empty(), "sibling path must not ping-pong: {plan:?}");
    }

    #[test]
    fn sibling_prefix_is_not_retired_by_us() {
        let actual = vec![destination("203.0.113.1/32", SIBLING)];
        let plan = plan(&desired(&[]), &actual, OWN, &recognized());
        assert!(plan.orphans.is_empty());
    }

    #[test]
    fn unknown_writer_is_evicted_for_desired_prefixes() {
        let actual = vec![destination("203.0.113.1/32", 999)];
        let plan = plan(&desired(&["203.0.113.1"]), &actual, OWN, &recognized());
        assert_eq!(plan.foreign, vec![(addr("203.0.113.1"), 999)]);
        assert_eq!(plan.missing, vec![addr("203.0.113.1")]);
    }

    #[test]
    fn unknown_writer_on_unwanted_prefix_is_left_alone() {
        let actual = vec![destination("203.0.113.1/32", 999)];
        let plan = plan(&desired(&[]), &actual, OWN, &recognized());
        assert!(plan.is_empty());
    }

    #[test]
    fn empty_rib_means_everything_is_missing() {
        let plan = plan(
            &desired(&["203.0.113.1", "203.0.113.2"]),
            &[],
            OWN,
            &recognized(),
        );
        assert_eq!(plan.missing.len(), 2);
        assert!(plan.orphans.is_empty());
        assert!(plan.foreign.is_empty());
    }
}
