// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Extraction of injectable addresses from a finished DNS exchange.
//!
//! The executor is a continuation stage: it runs after the rest of the chain
//! produced a response and only observes the final answer set. It never alters
//! the request, the response, or control flow.

use std::collections::HashMap;
use std::net::IpAddr;

use crate::core::context::DnsContext;
use crate::proto::RecordType;

/// One address from the answer section, with the TTL that came with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ObservedAddr {
    pub(crate) addr: IpAddr,
    pub(crate) ttl: u32,
}

/// Addresses observed for a single query name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observation {
    pub(crate) domain: String,
    pub(crate) addrs: Vec<ObservedAddr>,
}

/// Collect the A/AAAA answer addresses for the current query.
///
/// Returns `None` when the exchange cannot be trusted or carries nothing
/// routable: no question, a non-address qtype, no response, a mismatched
/// response question, or an empty answer set.
pub(crate) fn extract(context: &DnsContext) -> Option<Observation> {
    let question = context.request.first_question()?;
    match question.qtype() {
        RecordType::A | RecordType::AAAA => {}
        _ => return None,
    }

    let response = context.response()?;
    if let Some(response_question) = response.first_question() {
        if response_question != question {
            return None;
        }
    }

    let domain = question
        .name()
        .to_string()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() {
        return None;
    }

    // Duplicate addresses keep the largest TTL so a re-answer never shortens an
    // existing lease.
    let mut addrs: HashMap<IpAddr, u32> = HashMap::new();
    for answer in response.answers() {
        let Some(addr) = answer.ip_addr() else {
            continue;
        };
        let ttl = answer.ttl();
        addrs
            .entry(addr)
            .and_modify(|current| *current = (*current).max(ttl))
            .or_insert(ttl);
    }

    if addrs.is_empty() {
        return None;
    }

    Some(Observation {
        domain,
        addrs: addrs
            .into_iter()
            .map(|(addr, ttl)| ObservedAddr { addr, ttl })
            .collect(),
    })
}
