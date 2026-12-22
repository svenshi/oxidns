// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;
use std::fmt::Display;

use regex::RegexBuilder;
use serde::{Deserialize, Serialize};

use crate::core::rule_matcher::{
    DomainRuleKind, normalize_domain_cow, split_domain_rule_expression,
};
use crate::infra::error::{DnsError, Result as DnsResult};
use crate::plugin::domain_rules::{DomainRuleDiagnostics, InvalidDomainRule, validate_domain_rule};

/// Rule kind used when the caller supplies a bare domain instead of an
/// explicit `full:` or `domain:` expression.
///
/// Learned rules default to `Full` so the automatic path does not unexpectedly
/// widen a single successful query into a whole suffix rule. File bootstrap and
/// manual file loading use `Domain`, matching the long-standing `domain_set`
/// convention for bare domains.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DynamicDomainRuleKind {
    #[default]
    Full,
    Domain,
}

impl DynamicDomainRuleKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Domain => "domain",
        }
    }
}

/// Summary returned to synchronous callers and API responses after a mutation.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct DynamicDomainMutation {
    pub(crate) added: usize,
    pub(crate) removed: usize,
    pub(crate) total: usize,
}

pub(crate) fn learned_rule_for_domain(
    domain: &str,
    kind: DynamicDomainRuleKind,
) -> DnsResult<String> {
    // Centralize learned rule formatting so executor-side behavior and API-side
    // canonicalization stay aligned when new rule kinds are added later.
    let normalized = normalize_plain_domain(domain, "learned domain")?;
    Ok(format!("{}:{}", kind.prefix(), normalized))
}

pub(super) fn canonicalize_rules(
    raw_rules: Vec<String>,
    default_kind: DynamicDomainRuleKind,
    source: &str,
    tag: &str,
    policy: InvalidRulePolicy,
) -> DnsResult<Vec<String>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut diagnostics = DomainRuleDiagnostics::default();
    for (idx, raw) in raw_rules.into_iter().enumerate() {
        let location = format!("{source}[{idx}]");
        let (rule, warning) = match canonicalize_rule(&raw, default_kind) {
            Ok(result) => result,
            Err(error) if policy == InvalidRulePolicy::Skip => {
                diagnostics.invalid(&location, &raw, &error);
                continue;
            }
            Err(error) => return Err(DnsError::InvalidRule(format!("{location}: {error}"))),
        };
        if let Some(reason) = warning {
            diagnostics.suspicious(&location, &raw, reason);
        }
        // Collapse duplicates within one request/file while preserving the
        // first occurrence order for list output and rewritten files.
        if seen.insert(rule.clone()) {
            out.push(rule);
        }
    }
    diagnostics.log(tag, "dynamic_domain_set");
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InvalidRulePolicy {
    Skip,
    Reject,
}

pub(super) fn canonicalize_rule(
    raw: &str,
    default_kind: DynamicDomainRuleKind,
) -> Result<(String, Option<&'static str>), InvalidDomainRule> {
    if raw.contains(['\r', '\n']) {
        return Err(InvalidDomainRule::new(
            "multiline_rule",
            "dynamic rules must fit on one line",
        ));
    }
    let trimmed = raw.trim();
    let (kind, value) = split_domain_rule_expression(trimmed);
    let kind = if value.len() == trimmed.len() {
        match default_kind {
            DynamicDomainRuleKind::Full => DomainRuleKind::Full,
            DynamicDomainRuleKind::Domain => DomainRuleKind::Domain,
        }
    } else {
        kind
    };
    let warning = validate_domain_rule(kind, value)?;

    // Store every non-regex domain expression in one canonical spelling. That
    // makes duplicate suppression independent of case and trailing dots.
    let rule = match kind {
        DomainRuleKind::Full => format!("full:{}", normalize_domain_cow(value.trim())),
        DomainRuleKind::Domain => format!("domain:{}", normalize_domain_cow(value.trim())),
        DomainRuleKind::Keyword => format!("keyword:{}", normalize_domain_cow(value.trim())),
        DomainRuleKind::Regexp => {
            let value = value.trim();
            RegexBuilder::new(value)
                .case_insensitive(true)
                .build()
                .map_err(|err| {
                    InvalidDomainRule::new(
                        "invalid_regexp",
                        format!("invalid regexp expression '{value}': {err}"),
                    )
                })?;
            format!("regexp:{value}")
        }
    };
    Ok((rule, warning))
}

fn normalize_plain_domain(raw: &str, source: impl Display) -> DnsResult<String> {
    let normalized = normalize_domain_cow(raw);
    if normalized.is_empty() {
        return Err(DnsError::plugin(format!(
            "dynamic_domain_set {source} has empty domain expression"
        )));
    }
    Ok(normalized.into_owned())
}
