// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Validation and bounded diagnostics for native domain rule inputs.
//! Called only while loading or staging rule data, never from a matcher lookup.

use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};

use tracing::warn;

use crate::core::rule_matcher::{
    DomainRuleKind, DomainRuleMatcher, normalize_domain_cow, split_domain_rule_expression,
};
use crate::proto::Name;

const MAX_SAMPLES: usize = 5;
const MAX_SAMPLE_CHARS: usize = 160;

#[derive(Debug)]
pub(crate) struct InvalidDomainRule {
    pub(crate) reason: &'static str,
    detail: String,
}

impl InvalidDomainRule {
    pub(crate) fn new(reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

impl Display for InvalidDomainRule {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// Check the original payload before matcher normalization can hide an error.
/// Regex syntax is checked by the existing regex compiler at insertion time.
pub(crate) fn validate_domain_rule(
    kind: DomainRuleKind,
    value: &str,
) -> Result<Option<&'static str>, InvalidDomainRule> {
    let value = value.trim();
    if kind == DomainRuleKind::Regexp {
        return if value.is_empty() {
            Err(InvalidDomainRule::new(
                "empty_expression",
                "empty regexp expression",
            ))
        } else {
            Ok(None)
        };
    }

    let normalized = normalize_domain_cow(value);
    if normalized.is_empty() {
        return Err(InvalidDomainRule::new(
            "empty_expression",
            "empty domain expression",
        ));
    }
    if has_unescaped_whitespace(value) {
        return Err(InvalidDomainRule::new(
            "unescaped_whitespace",
            "unescaped whitespace in a domain rule; write comments on separate lines",
        ));
    }
    if !value.is_ascii() || value.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(InvalidDomainRule::new(
            "non_ascii_presentation",
            "use ASCII DNS presentation, such as Punycode for internationalized names",
        ));
    }
    // Keywords are substrings of the canonical presentation, not DNS names.
    if kind == DomainRuleKind::Keyword {
        return Ok(None);
    }

    let name = Name::from_ascii(value)
        .map_err(|error| InvalidDomainRule::new("invalid_dns_name", error.to_string()))?;
    if name.is_root() {
        return Err(InvalidDomainRule::new(
            "empty_expression",
            "root name is not a domain rule",
        ));
    }
    if name.normalized() != normalized.as_ref() {
        return Err(InvalidDomainRule::new(
            "noncanonical_name",
            format!("use the canonical DNS name '{}'", name.normalized()),
        ));
    }
    // The suffix trie splits textual labels on dots. An escaped dot belongs to
    // a label and cannot be represented by that insertion path today.
    if kind == DomainRuleKind::Domain && name.iter_labels_rev().any(|label| label.contains('.')) {
        return Err(InvalidDomainRule::new(
            "unsupported_suffix_label",
            "suffix rules cannot currently match a label containing an escaped dot",
        ));
    }

    let warning = if normalized.starts_with("*.") {
        Some("literal_wildcard")
    } else if normalized.starts_with("http://") || normalized.starts_with("https://") {
        Some("looks_like_url")
    } else if ["full:", "domain:", "keyword:", "regexp:", "regex:"]
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
    {
        Some("looks_like_rule_prefix")
    } else {
        None
    };
    Ok(warning)
}

fn has_unescaped_whitespace(value: &str) -> bool {
    let mut escaped = false;
    for byte in value.bytes() {
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte.is_ascii_whitespace() {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct DiagnosticGroup {
    count: usize,
    samples: Vec<String>,
}

#[derive(Default)]
pub(crate) struct DomainRuleDiagnostics {
    skipped: usize,
    groups: BTreeMap<(&'static str, &'static str), DiagnosticGroup>,
}

impl DomainRuleDiagnostics {
    pub(crate) fn skipped(&self) -> usize {
        self.skipped
    }

    pub(crate) fn invalid(&mut self, source: impl Display, raw: &str, error: &InvalidDomainRule) {
        self.skipped += 1;
        self.record("skipped", error.reason, source, raw, error);
    }

    pub(crate) fn suspicious(&mut self, source: impl Display, raw: &str, reason: &'static str) {
        self.record("retained", reason, source, raw, "suspicious but valid rule");
    }

    fn record(
        &mut self,
        action: &'static str,
        reason: &'static str,
        source: impl Display,
        raw: &str,
        detail: impl Display,
    ) {
        let group = self.groups.entry((action, reason)).or_default();
        group.count += 1;
        if group.samples.len() < MAX_SAMPLES {
            let sample: String = raw.chars().take(MAX_SAMPLE_CHARS).collect();
            let detail: String = detail.to_string().chars().take(MAX_SAMPLE_CHARS).collect();
            group
                .samples
                .push(format!("{source}: {sample:?}: {detail}"));
        }
    }

    pub(crate) fn log(&self, tag: &str, plugin_type: &str) {
        for ((action, reason), group) in &self.groups {
            warn!(tag, plugin_type, action, reason, count = group.count,
                samples = ?group.samples, "domain rule diagnostics");
        }
    }

    pub(crate) fn add_expression(
        &mut self,
        matcher: &mut DomainRuleMatcher,
        raw: &str,
        source: impl Display + Copy,
    ) -> bool {
        let (kind, value) = split_domain_rule_expression(raw);
        self.add_rule(matcher, kind, value, raw, source)
    }

    /// Add one rule of a known kind; `raw` is what a diagnostic quotes.
    pub(crate) fn add_rule(
        &mut self,
        matcher: &mut DomainRuleMatcher,
        kind: DomainRuleKind,
        value: &str,
        raw: &str,
        source: impl Display + Copy,
    ) -> bool {
        let result = validate_domain_rule(kind, value).and_then(|warning| {
            matcher.add_rule(kind, value, "").map_err(|error| {
                let reason = if kind == DomainRuleKind::Regexp {
                    "invalid_regexp"
                } else {
                    "rule_compilation"
                };
                InvalidDomainRule::new(reason, error)
            })?;
            Ok(warning)
        });
        match result {
            Ok(warning) => {
                if let Some(reason) = warning {
                    self.suspicious(source, raw, reason);
                }
                true
            }
            Err(error) => {
                self.invalid(source, raw, &error);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_rules_preserve_hash_and_reject_malformed_names() {
        let mut matcher = DomainRuleMatcher::default();
        let mut diagnostics = DomainRuleDiagnostics::default();
        for raw in [
            "domain:foo#bar.example",
            "full:_srv.example.",
            "keyword:edge",
            "regexp:^[^#]+$",
        ] {
            assert!(diagnostics.add_expression(&mut matcher, raw, "test"));
        }
        for raw in [
            "domain:example..com",
            "domain:.com",
            "full:example.com..",
            "domain:example.com # note",
            "regexp:[",
            "keyword:",
        ] {
            assert!(!diagnostics.add_expression(&mut matcher, raw, "test"));
        }
        matcher.finalize().unwrap();
        assert_eq!(diagnostics.skipped(), 6);
        assert!(matcher.is_match_name(&Name::from_ascii("foo#bar.example").unwrap()));
        assert!(!matcher.is_match_name(&Name::from_ascii("bad#name.com").unwrap()));
    }

    #[test]
    fn diagnostic_samples_are_bounded() {
        use crate::infra::io::TextLocation;

        let mut diagnostics = DomainRuleDiagnostics::default();
        let error = InvalidDomainRule::new("bad", "bad rule");
        for line in 1..=20 {
            diagnostics.invalid(
                TextLocation::File {
                    path: "domains.txt",
                    line,
                },
                "invalid rule",
                &error,
            );
        }
        assert_eq!(diagnostics.skipped(), 20);
        assert_eq!(
            diagnostics.groups.values().next().unwrap().samples.len(),
            MAX_SAMPLES
        );
        assert!(
            diagnostics.groups.values().next().unwrap().samples[0]
                .contains("file 'domains.txt', line 1")
        );
    }
}
