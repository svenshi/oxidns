// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Upstream answer filtering for bogus_answer_ips.
//!
//! Filtering runs before response classification and selection. A matching
//! A or AAAA answer address causes the upstream response to be discarded.

use std::net::IpAddr;

use serde_yaml_ng::Value;

use crate::core::rule_matcher::IpPrefixMatcher;
use crate::infra::error::{DnsError, Result};
use crate::plugin::matcher::rules::{compile_ip_rules, visit_rule_list};
use crate::proto::Message;

const BOGUS_ANSWER_IPS_FIELD: &str = "bogus_answer_ips";
const FIELD_PATH: &str = "args.bogus_answer_ips";

#[derive(Debug, Default)]
pub(super) struct BogusAnswerFilter {
    ip_rules: Option<IpPrefixMatcher>,
}

impl BogusAnswerFilter {
    /// Compile inline rules and load rule files at startup.
    pub(super) fn from_value(value: Option<&Value>, tag: &str) -> Result<Self> {
        let Some(value) = value else {
            return Ok(Self::default());
        };

        let rules = ConfiguredRules::parse(value, tag)?;
        let ip_rules = compile_ip_rules(&rules.inline, &rules.files, BOGUS_ANSWER_IPS_FIELD)?;
        if !ip_rules.has_v4_rules() && !ip_rules.has_v6_rules() {
            return Err(empty_rules_error(tag));
        }

        Ok(Self {
            ip_rules: Some(ip_rules),
        })
    }

    /// Return the first matching address in the answer section, if any.
    pub(super) fn bogus_answer_ip(&self, response: &Message) -> Option<IpAddr> {
        let ip_rules = self.ip_rules.as_ref()?;
        response
            .answers()
            .iter()
            .filter_map(|record| record.ip_addr())
            .find(|ip| ip_rules.contains_ip(*ip))
    }

    #[cfg(test)]
    pub(super) fn is_bogus(&self, response: &Message) -> bool {
        self.bogus_answer_ip(response).is_some()
    }
}

#[derive(Default)]
struct ConfiguredRules {
    inline: Vec<String>,
    files: Vec<String>,
}

impl ConfiguredRules {
    fn parse(value: &Value, tag: &str) -> Result<Self> {
        let mut rules = Self::default();
        visit_rule_list(FIELD_PATH, value, |index, token| {
            let error = |detail: &str| {
                let field = match index {
                    Some(index) => format!("{FIELD_PATH}[{index}]"),
                    None => FIELD_PATH.to_owned(),
                };
                DnsError::plugin(format!("forward plugin '{tag}' field '{field}': {detail}"))
            };
            if token.starts_with('$') {
                return Err(error(
                    "provider references are unsupported; use IP/CIDR rules or an '&file'",
                ));
            }
            if let Some(path) = token.strip_prefix('&') {
                let path = path.trim();
                if path.is_empty() {
                    return Err(error("missing rule file path after '&'"));
                }
                rules.files.push(path.to_owned());
            } else if !token.starts_with('#') {
                IpPrefixMatcher::classify_rule(token)
                    .map_err(|cause| error(&format!("invalid IP rule '{token}': {cause}")))?;
                rules.inline.push(token.to_owned());
            }
            Ok(())
        })?;
        if rules.inline.is_empty() && rules.files.is_empty() {
            return Err(empty_rules_error(tag));
        }
        Ok(rules)
    }
}

fn empty_rules_error(tag: &str) -> DnsError {
    DnsError::plugin(format!(
        "forward plugin '{tag}' field '{BOGUS_ANSWER_IPS_FIELD}' requires at least one IP rule"
    ))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::*;
    use crate::proto::rdata::{A, AAAA};
    use crate::proto::{DNSClass, Message, Name, Question, RData, Record, RecordType};

    fn filter(raw: &str) -> BogusAnswerFilter {
        let value =
            serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw).expect("yaml should parse");
        BogusAnswerFilter::from_value(Some(&value), "forward-test").expect("filter should build")
    }

    fn response_with_ips(ips: &[IpAddr]) -> Message {
        let mut response = Message::new();
        response.add_question(Question::new(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));
        for ip in ips {
            let rdata = match ip {
                IpAddr::V4(ip) => RData::A(A(*ip)),
                IpAddr::V6(ip) => RData::AAAA(AAAA(*ip)),
            };
            response.add_answer(Record::from_rdata(
                Name::from_ascii("example.com.").unwrap(),
                60,
                rdata,
            ));
        }
        response
    }

    #[test]
    fn default_filter_is_disabled_and_matches_nothing() {
        let filter = BogusAnswerFilter::default();
        assert!(!filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv4Addr::UNSPECIFIED)])));
    }

    #[test]
    fn string_value_splits_on_commas_and_whitespace() {
        let filter = filter("\"0.0.0.0/8, 127.0.0.0/8  ::1/128\"");
        assert!(filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv4Addr::UNSPECIFIED)])));
        assert!(
            filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv4Addr::new(
                127, 0, 0, 5
            ))]))
        );
        assert!(filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv6Addr::LOCALHOST)])));
        assert!(
            !filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv4Addr::new(
                192, 0, 2, 1
            ))]))
        );
    }

    #[test]
    fn list_value_is_supported() {
        let filter = filter("- 0.0.0.0/8\n- ::/128\n");
        assert!(filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv4Addr::UNSPECIFIED)])));
        assert!(filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv6Addr::UNSPECIFIED)])));
    }

    #[test]
    fn only_answer_section_is_inspected() {
        let filter = filter("0.0.0.0/8");
        let mut response = Message::new();
        response.add_additional(Record::from_rdata(
            Name::from_ascii("ns.example.com.").unwrap(),
            60,
            RData::A(A(Ipv4Addr::UNSPECIFIED)),
        ));
        assert!(!filter.is_bogus(&response));
    }

    #[test]
    fn any_matching_answer_address_discards_the_response() {
        let filter = filter("0.0.0.0/8");
        assert!(filter.is_bogus(&response_with_ips(&[
            IpAddr::from(Ipv4Addr::new(192, 0, 2, 1)),
            IpAddr::from(Ipv4Addr::UNSPECIFIED),
        ])));
    }

    #[test]
    fn bogus_answer_ip_returns_the_matching_address() {
        let filter = filter("0.0.0.0/8");
        let bogus = IpAddr::from(Ipv4Addr::UNSPECIFIED);
        assert_eq!(
            filter.bogus_answer_ip(&response_with_ips(&[
                IpAddr::from(Ipv4Addr::new(192, 0, 2, 1)),
                bogus,
            ])),
            Some(bogus)
        );
        assert_eq!(
            filter.bogus_answer_ip(&response_with_ips(&[IpAddr::from(Ipv4Addr::new(
                192, 0, 2, 1
            ))])),
            None
        );
    }

    #[test]
    fn rule_file_sources_are_loaded() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("bogus.txt");
        std::fs::write(&path, "# comment\n\n0.0.0.0/8\n127.0.0.0/8\n").expect("write rules");

        let raw = format!("\"&{}\"", path.display().to_string().replace('\\', "/"));
        let filter = filter(&raw);
        assert!(filter.is_bogus(&response_with_ips(&[IpAddr::from(Ipv4Addr::UNSPECIFIED)])));
    }

    #[test]
    fn provider_reference_is_rejected_even_with_a_valid_rule() {
        let value: Value = serde_yaml_ng::from_str("[0.0.0.0/8, '$reserved_ips']").unwrap();
        let err = BogusAnswerFilter::from_value(Some(&value), "forward-test").unwrap_err();
        assert!(err.to_string().contains("args.bogus_answer_ips[1]"));
        assert!(
            err.to_string()
                .contains("provider references are unsupported")
        );
    }

    #[test]
    fn invalid_rule_reports_field_name() {
        let value = serde_yaml_ng::Value::String("999.0.0.0/8".to_string());
        let err = BogusAnswerFilter::from_value(Some(&value), "forward-test")
            .expect_err("invalid CIDR must be rejected");
        assert!(err.to_string().contains(BOGUS_ANSWER_IPS_FIELD));
    }

    #[test]
    fn empty_rule_list_is_rejected() {
        let value = serde_yaml_ng::Value::String(" , ".to_string());
        let err = BogusAnswerFilter::from_value(Some(&value), "forward-test")
            .expect_err("empty rule list must be rejected");
        assert!(err.to_string().contains("requires at least one IP rule"));
        assert!(
            err.to_string()
                .contains("forward plugin 'forward-test' field 'bogus_answer_ips'")
        );
    }

    #[test]
    fn non_string_sequence_item_is_rejected() {
        let value = serde_yaml_ng::from_str::<serde_yaml_ng::Value>("- 1").expect("yaml");
        let err = BogusAnswerFilter::from_value(Some(&value), "forward-test")
            .expect_err("numeric rule must be rejected");
        assert!(err.to_string().contains("bogus_answer_ips[0]"));
    }
}
