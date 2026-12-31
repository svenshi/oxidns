// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use serde_yaml_ng::{Number, Value};

use crate::infra::error::{DnsError, Result as DnsResult};
use crate::plugin::domain_rules::{DomainRuleDiagnostics, InvalidDomainRule};

#[derive(Default)]
pub(crate) struct DomainRuleInputs {
    pub(crate) rules: Vec<String>,
    pub(crate) diagnostics: DomainRuleDiagnostics,
    pub(crate) has_input: bool,
}

impl DomainRuleInputs {
    fn add_value(&mut self, source: &str, raw: &str) {
        for (index, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.has_input = true;
            if trimmed.starts_with('#') {
                continue;
            }
            let location = format!("{source}, line {}", index + 1);
            // Validate before splitting. Otherwise words following a quoted '#'
            // could become independent, unintended domain rules or provider
            // tags.
            if rule_tokens(line).any(|token| token.starts_with('#')) {
                self.diagnostics.invalid(
                    &location,
                    line,
                    &InvalidDomainRule::new("inline_comment", "comments must be on separate lines"),
                );
                continue;
            }
            for token in rule_tokens(line) {
                if token == "$" || token == "&" {
                    self.diagnostics.invalid(
                        &location,
                        token,
                        &InvalidDomainRule::new(
                            "empty_reference",
                            "empty provider or file reference",
                        ),
                    );
                } else {
                    self.rules.push(token.to_owned());
                }
            }
        }
    }
}

pub(crate) fn parse_domain_rules_from_value(args: Option<Value>) -> DnsResult<DomainRuleInputs> {
    let args = args.ok_or_else(|| DnsError::plugin("matcher requires args"))?;
    let mut input = DomainRuleInputs::default();
    visit_rule_strings("matcher args", &args, |index, raw| {
        let source = index.map_or_else(|| "args".into(), |i| format!("args[{i}]"));
        input.add_value(&source, raw);
        Ok(())
    })?;
    Ok(input)
}

pub(crate) fn parse_domain_quick_setup_rules(param: Option<String>) -> DnsResult<DomainRuleInputs> {
    let raw = param.ok_or_else(|| DnsError::plugin("quick setup requires matcher parameter"))?;
    let mut input = DomainRuleInputs::default();
    input.add_value("quick setup", &raw);
    if !input.has_input {
        return Err(DnsError::plugin(
            "quick setup requires non-empty matcher parameter",
        ));
    }
    Ok(input)
}

pub(crate) fn parse_rules_from_value(args: Option<Value>) -> DnsResult<Vec<String>> {
    let args = args.ok_or_else(|| DnsError::plugin("matcher requires args"))?;
    parse_rule_list("matcher args", args)
}

/// Split a rule-list field into raw rule tokens.
///
/// `field` names the offending configuration field in error messages.
fn parse_rule_list(field: &str, value: Value) -> DnsResult<Vec<String>> {
    let mut rules = Vec::new();
    visit_rule_list(field, &value, |_, token| {
        rules.push(token.to_owned());
        Ok(())
    })?;
    Ok(rules)
}

/// Visit each token with the index of its original YAML list item, if any.
pub(crate) fn visit_rule_list(
    field: &str,
    value: &Value,
    mut visit: impl FnMut(Option<usize>, &str) -> DnsResult<()>,
) -> DnsResult<()> {
    visit_rule_strings(field, value, |index, raw| {
        rule_tokens(raw).try_for_each(|token| visit(index, token))
    })
}

fn visit_rule_strings(
    field: &str,
    value: &Value,
    mut visit: impl FnMut(Option<usize>, &str) -> DnsResult<()>,
) -> DnsResult<()> {
    match value {
        Value::String(value) => visit(None, value)?,
        Value::Sequence(sequence) => {
            for (idx, item) in sequence.iter().enumerate() {
                match item {
                    Value::String(value) => {
                        visit(Some(idx), value)?;
                    }
                    other => {
                        return Err(DnsError::plugin(format!(
                            "{}[{}] must be a string, got {:?}",
                            field, idx, other
                        )));
                    }
                }
            }
        }
        other => {
            return Err(DnsError::plugin(format!(
                "{} must be a string or string array, got {:?}",
                field, other
            )));
        }
    }
    Ok(())
}

pub(crate) fn parse_enum_rules_from_value(
    field: &str,
    args: Option<Value>,
) -> DnsResult<Vec<String>> {
    let args = args.ok_or_else(|| DnsError::plugin(format!("{field} matcher requires args")))?;
    parse_enum_rule_list_value(field, args)
}

pub(crate) fn parse_quick_setup_rules(param: Option<String>) -> DnsResult<Vec<String>> {
    let raw = param.ok_or_else(|| DnsError::plugin("quick setup requires matcher parameter"))?;
    let rules = split_rule_tokens(&raw);
    if rules.is_empty() {
        return Err(DnsError::plugin(
            "quick setup requires non-empty matcher parameter",
        ));
    }
    Ok(rules)
}

pub(crate) fn validate_non_empty_rules(field: &str, rules: &[String]) -> DnsResult<()> {
    if rules.is_empty() {
        return Err(DnsError::plugin(format!(
            "{} matcher requires at least one rule",
            field
        )));
    }
    Ok(())
}

fn parse_enum_rule_list_value(field: &str, value: Value) -> DnsResult<Vec<String>> {
    match value {
        Value::String(value) => Ok(split_rule_tokens(&value)),
        Value::Number(number) => Ok(vec![parse_u16_number_rule(field, &number)?]),
        Value::Sequence(sequence) => {
            let mut rules = Vec::with_capacity(sequence.len());
            for (idx, item) in sequence.into_iter().enumerate() {
                match item {
                    Value::String(value) => rules.extend(split_rule_tokens(&value)),
                    Value::Number(number) => rules.push(parse_u16_number_rule(field, &number)?),
                    other => {
                        return Err(DnsError::plugin(format!(
                            "{} matcher args[{}] must be a string or unsigned integer, got {:?}",
                            field, idx, other
                        )));
                    }
                }
            }
            Ok(rules)
        }
        other => Err(DnsError::plugin(format!(
            "{} matcher args must be a string, unsigned integer, or list of strings/unsigned integers, got {:?}",
            field, other
        ))),
    }
}

fn parse_u16_number_rule(field: &str, number: &Number) -> DnsResult<String> {
    if let Some(value) = number.as_u64() {
        let value = u16::try_from(value).map_err(|_| {
            DnsError::plugin(format!(
                "invalid {} value {}: numeric value must be between 0 and 65535",
                field, value
            ))
        })?;
        return Ok(value.to_string());
    }
    if let Some(value) = number.as_i64() {
        return Err(DnsError::plugin(format!(
            "invalid {} value {}: numeric value must be between 0 and 65535",
            field, value
        )));
    }
    Err(DnsError::plugin(format!(
        "invalid {} value {}: numeric value must be an integer between 0 and 65535",
        field, number
    )))
}

fn split_rule_tokens(raw: &str) -> Vec<String> {
    rule_tokens(raw).map(str::to_owned).collect()
}

fn rule_tokens(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(|character: char| character == ',' || character.is_ascii_whitespace())
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_inline_comment_cannot_create_independent_rules() {
        let input = parse_domain_rules_from_value(Some(Value::Sequence(vec![
            Value::String("domain:wrong.example # com $not_a_provider".into()),
            Value::String("full:hash#tag.example domain:good.example".into()),
        ])))
        .unwrap();
        assert_eq!(
            input.rules,
            ["full:hash#tag.example", "domain:good.example"]
        );
        assert_eq!(input.diagnostics.skipped(), 1);

        let input = parse_domain_rules_from_value(Some(Value::String(
            "# separate comment\nfull:first.example\ndomain:wrong.example # com\nfull:second.example &".into(),
        )))
        .unwrap();
        assert_eq!(input.rules, ["full:first.example", "full:second.example"]);
        assert_eq!(input.diagnostics.skipped(), 2);
    }

    #[test]
    fn quick_setup_rules_are_validated_and_split() {
        assert!(parse_quick_setup_rules(None).is_err());
        assert!(parse_quick_setup_rules(Some("   ".to_string())).is_err());
        assert_eq!(
            parse_quick_setup_rules(Some("a, b c".to_string())).expect("rules should parse"),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn enum_rules_accept_strings_and_numbers() {
        let value = serde_yaml_ng::from_str::<Value>("- 1\n- A,AAAA\n- ServFail\n")
            .expect("yaml should parse");
        assert_eq!(
            parse_enum_rules_from_value("qtype", Some(value)).expect("rules should parse"),
            vec!["1", "A", "AAAA", "ServFail"]
        );
    }

    #[test]
    fn enum_rules_reject_invalid_values() {
        for (raw, expected) in [
            ("-1", "between 0 and 65535"),
            ("256.0", "must be an integer"),
            ("70000", "between 0 and 65535"),
            ("true", "must be a string"),
        ] {
            let value = serde_yaml_ng::from_str::<Value>(raw).expect("yaml should parse");
            let err = parse_enum_rules_from_value("qtype", Some(value))
                .expect_err("invalid value should be rejected");
            assert!(err.to_string().contains(expected));
        }
    }
}
