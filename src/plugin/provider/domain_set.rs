// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! High-performance domain expression set provider.
//!
//! Responsibilities:
//! - load domain expressions from inline config and files.
//! - resolve referenced domain-capable providers declared in `sets`.
//! - provide hot-path membership checks for matcher plugins.
//!
//! Performance model:
//! - local expressions are compiled once per init/reload.
//! - runtime lookup uses pre-normalized input and optional pre-split labels.
//! - runtime lookup checks the local matcher first, then referenced providers
//!   through stable handles so child reloads become visible immediately.

use std::any::Any;
use std::fmt::{Debug, Display};
use std::net::IpAddr;
use std::sync::Arc;

use arc_swap::ArcSwap;
use async_trait::async_trait;
use serde::Deserialize;
use tracing::{debug, info};

use crate::config::types::PluginConfig;
use crate::core::rule_matcher::{DomainRuleKind, DomainRuleMatcher};
use crate::infra::clock::AppClock;
use crate::infra::error::{DnsError, Result as DnsResult};
use crate::infra::io::{LineClassifier, TextLocation, TextSource};
use crate::infra::task::spawn_isolated_build;
use crate::plugin::dependency::DependencySpec;
use crate::plugin::domain_rules::{DomainRuleDiagnostics, InvalidDomainRule};
use crate::plugin::provider::Provider;
use crate::plugin::{Plugin, PluginFactory, UninitializedPlugin};
use crate::plugin_factory;
use crate::proto::{Name, Question};

/// How the lines of `files` are read. Inline `exps` are always expressions.
#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum DomainFileFormat {
    /// One domain expression per line.
    #[default]
    Rules,
    /// Standard hosts lines; each hostname matches itself.
    Hosts,
    /// Standard hosts lines; each hostname matches itself and its subdomains.
    HostsSuffix,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct DomainSetArgs {
    /// Inline domain expressions.
    #[serde(default)]
    exps: Vec<String>,
    /// Referenced domain_set plugin tags.
    #[serde(default)]
    sets: Vec<String>,
    /// Text files containing one expression per line.
    #[serde(default)]
    files: Vec<String>,
    /// Format of the files.
    #[serde(default)]
    file_format: DomainFileFormat,
}

#[derive(Debug, Default)]
struct DomainSetSnapshot {
    matcher: DomainRuleMatcher,
}

#[derive(Debug)]
pub struct DomainSet {
    tag: String,
    args: Arc<DomainSetArgs>,
    referenced_sets: Vec<Arc<dyn Provider>>,
    snapshot: ArcSwap<DomainSetSnapshot>,
}

impl DomainSet {
    fn build_local_snapshot(
        tag: &str,
        args: &DomainSetArgs,
    ) -> DnsResult<(DomainSetSnapshot, usize)> {
        let start_ms = AppClock::elapsed_millis();
        let mut matcher = DomainRuleMatcher::default();
        let mut local_rules = 0usize;
        let mut diagnostics = DomainRuleDiagnostics::default();
        TextSource::new("args.exps", &args.exps, &args.files)
            .scan(&LineClassifier::new(&["#"]), |line| -> DnsResult<()> {
                if line.annotations().blank || line.annotations().leading_comment.is_some() {
                    return Ok(());
                }
                let hosts_kind = match (line.location(), args.file_format) {
                    (TextLocation::Inline { .. }, _) | (_, DomainFileFormat::Rules) => None,
                    (_, DomainFileFormat::Hosts) => Some(DomainRuleKind::Full),
                    (_, DomainFileFormat::HostsSuffix) => Some(DomainRuleKind::Domain),
                };
                if let Some(kind) = hosts_kind {
                    local_rules += add_hosts_line(
                        &mut matcher,
                        &mut diagnostics,
                        kind,
                        line.trimmed(),
                        line.location(),
                    );
                    return Ok(());
                }
                local_rules += usize::from(diagnostics.add_expression(
                    &mut matcher,
                    line.trimmed(),
                    line.location(),
                ));
                Ok(())
            })
            .map_err(|error| DnsError::plugin(format!("failed to load domain rules: {error}")))?;
        diagnostics.log(tag, "domain_set");
        matcher.finalize().map_err(DnsError::plugin)?;

        let has_domain_rules = matcher.has_rules();
        let total_full_rules = matcher.full_rule_count();
        let total_domain_rules = matcher.trie_rule_count();
        let total_keyword_rules = matcher.keyword_rule_count();
        let total_regex_rules = matcher.regexp_rule_count();
        let elapsed_ms = AppClock::elapsed_millis().saturating_sub(start_ms);
        info!(
            tag = %tag,
            local_rules,
            skipped_rules = diagnostics.skipped(),
            referenced_sets = args.sets.len(),
            full_rules = total_full_rules,
            domain_rules = total_domain_rules,
            keyword_rules = total_keyword_rules,
            regex_rules = total_regex_rules,
            has_domain_rules,
            elapsed_ms,
            "domain_set snapshot built"
        );

        Ok((DomainSetSnapshot { matcher }, diagnostics.skipped()))
    }
}

/// Adds the hostnames of a `<IP> <hostname> [aliases...]` line and returns how
/// many were added. The address is only checked.
fn add_hosts_line(
    matcher: &mut DomainRuleMatcher,
    diagnostics: &mut DomainRuleDiagnostics,
    kind: DomainRuleKind,
    line: &str,
    source: impl Display + Copy,
) -> usize {
    let mut fields = line
        .split('#')
        .next()
        .unwrap_or_default()
        .split_whitespace();
    // An IPv6 address may carry a zone, as in `fe80::1%lo0 localhost`.
    let address = fields.next().unwrap_or_default();
    if address
        .split('%')
        .next()
        .unwrap_or_default()
        .parse::<IpAddr>()
        .is_err()
    {
        let error = InvalidDomainRule::new(
            "invalid_hosts_line",
            "a hosts line starts with an IP address",
        );
        diagnostics.invalid(source, line, &error);
        return 0;
    }
    fields
        // Blocklists keep entries of the local machine: `localhost`, `local`,
        // `broadcasthost`, `0.0.0.0 0.0.0.0`. They are not domains to match.
        .filter(|name| name.trim_end_matches('.').contains('.') && name.parse::<IpAddr>().is_err())
        .filter(|name| diagnostics.add_rule(matcher, kind, name, line, source))
        .count()
}

#[async_trait]
impl Plugin for DomainSet {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, context: &crate::plugin::PluginInitContext<'_>) -> DnsResult<()> {
        let mut providers = Vec::with_capacity(self.args.sets.len());
        for (set_idx, set_tag) in self.args.sets.iter().enumerate() {
            let field = format!("args.sets[{}]", set_idx);
            debug!(
                tag = %self.tag,
                referenced_set = %set_tag,
                "resolving referenced domain provider"
            );
            let provider = context.provider(&field, set_tag.as_str())?;
            if !provider.supports_domain_matching() {
                return Err(DnsError::plugin(format!(
                    "plugin '{}' field '{}' expects provider '{}' to support domain matching",
                    self.tag, field, set_tag
                )));
            }
            providers.push(provider);
        }
        self.referenced_sets = providers;
        self.reload().await
    }

    async fn destroy(&self) -> DnsResult<()> {
        Ok(())
    }
}

#[async_trait]
impl Provider for DomainSet {
    fn as_any(&self) -> &dyn Any {
        self
    }

    #[inline]
    #[hotpath::measure]
    fn contains_name(&self, name: &Name) -> bool {
        let snapshot = self.snapshot.load();
        snapshot.matcher.is_match_name(name)
            || self
                .referenced_sets
                .iter()
                .any(|set| set.contains_name(name))
    }

    #[inline]
    #[hotpath::measure]
    fn contains_question(&self, question: &Question) -> bool {
        let snapshot = self.snapshot.load();
        snapshot.matcher.is_match_name(question.name())
            || self
                .referenced_sets
                .iter()
                .any(|set| set.contains_question(question) || set.contains_name(question.name()))
    }

    #[hotpath::measure]
    async fn reload(&self) -> DnsResult<()> {
        let tag = self.tag.clone();
        let args = self.args.clone();
        let (snapshot, skipped) = spawn_isolated_build("domain_set snapshot build", move || {
            Self::build_local_snapshot(&tag, &args)
        })
        .await?;
        if skipped > 0 && !snapshot.matcher.has_rules() && self.snapshot.load().matcher.has_rules()
        {
            return Err(DnsError::plugin(format!(
                "domain_set '{}' reload skipped all {skipped} invalid rules; keeping previous snapshot",
                self.tag
            )));
        }
        self.snapshot.store(Arc::new(snapshot));
        Ok(())
    }

    fn supports_domain_matching(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
#[plugin_factory("domain_set")]
pub struct DomainSetFactory {}

impl PluginFactory for DomainSetFactory {
    fn get_dependency_specs(&self, plugin_config: &PluginConfig) -> Vec<DependencySpec> {
        plugin_config
            .args
            .clone()
            .and_then(|args| serde_yaml_ng::from_value::<DomainSetArgs>(args).ok())
            .map(|args| {
                args.sets
                    .into_iter()
                    .enumerate()
                    .map(|(idx, tag)| DependencySpec::provider(format!("args.sets[{}]", idx), tag))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn create(
        &self,
        plugin_config: &PluginConfig,
        _init_context: &crate::plugin::PluginInitContext<'_>,
    ) -> DnsResult<UninitializedPlugin> {
        let args = plugin_config
            .args
            .clone()
            .map(serde_yaml_ng::from_value::<DomainSetArgs>)
            .transpose()
            .map_err(|e| DnsError::plugin(format!("failed to parse domain_set config: {}", e)))?
            .unwrap_or_default();
        info!(
            tag = %plugin_config.tag,
            exps = args.exps.len(),
            files = args.files.len(),
            file_format = ?args.file_format,
            sets = args.sets.len(),
            "domain_set configured"
        );

        Ok(UninitializedPlugin::Provider(Box::new(DomainSet {
            tag: plugin_config.tag.clone(),
            args: Arc::new(args),
            referenced_sets: Vec::new(),
            snapshot: ArcSwap::from_pointee(DomainSetSnapshot::default()),
        })))
    }
}

#[cfg(test)]
fn add_domain_rule(matcher: &mut DomainRuleMatcher, exp: &str, source: &str) -> DnsResult<()> {
    matcher
        .add_expression(exp, source)
        .map_err(DnsError::plugin)
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;
    use crate::proto::Name;

    #[test]
    fn test_domain_match_priority() {
        let mut m = DomainRuleMatcher::default();
        add_domain_rule(&mut m, "full:exact.com", "test").unwrap();
        add_domain_rule(&mut m, "domain:example.com", "test").unwrap();
        add_domain_rule(&mut m, "keyword:abc", "test").unwrap();
        add_domain_rule(&mut m, "regexp:^re.+\\.com$", "test").unwrap();
        m.finalize().unwrap();

        assert!(m.is_match_name(&Name::from_ascii("exact.com.").unwrap()));
        assert!(m.is_match_name(&Name::from_ascii("www.example.com").unwrap()));
        assert!(m.is_match_name(&Name::from_ascii("re123.com").unwrap()));
        assert!(m.is_match_name(&Name::from_ascii("xabcx.org").unwrap()));
        assert!(!m.is_match_name(&Name::from_ascii("none.org").unwrap()));
    }

    #[test]
    fn test_default_rule_is_domain() {
        let mut m = DomainRuleMatcher::default();
        add_domain_rule(&mut m, "google.com", "test").unwrap();
        m.finalize().unwrap();

        assert!(m.is_match_name(&Name::from_ascii("google.com").unwrap()));
        assert!(m.is_match_name(&Name::from_ascii("www.google.com").unwrap()));
        assert!(!m.is_match_name(&Name::from_ascii("google").unwrap()));
        assert!(!m.is_match_name(&Name::from_ascii("google.cn").unwrap()));
    }

    #[test]
    fn test_invalid_rules_do_not_poison_snapshot() {
        AppClock::start();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("domains.txt");
        std::fs::write(&path, "google.com\nregexp:[bad\ndomain:bad..example\n").unwrap();
        let args = DomainSetArgs {
            files: vec![path.display().to_string()],
            exps: vec!["domain:inlined.example # note".into()],
            ..Default::default()
        };
        let (snapshot, skipped) = DomainSet::build_local_snapshot("test", &args).unwrap();
        assert_eq!(skipped, 3);
        assert!(
            snapshot
                .matcher
                .is_match_name(&Name::from_ascii("google.com").unwrap())
        );
        assert!(
            !snapshot
                .matcher
                .is_match_name(&Name::from_ascii("bad.example").unwrap())
        );
        assert!(
            !snapshot
                .matcher
                .is_match_name(&Name::from_ascii("inlined.example").unwrap())
        );
    }

    fn hosts_snapshot(format: &str, hosts: &str) -> (DomainSetSnapshot, usize) {
        AppClock::start();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts");
        std::fs::write(&path, hosts).unwrap();
        let mut args: DomainSetArgs =
            serde_yaml_ng::from_str(&format!("file_format: {format}")).unwrap();
        args.files = vec![path.display().to_string()];
        args.exps = vec!["domain:inline.example".into()];
        DomainSet::build_local_snapshot("test", &args).unwrap()
    }

    #[test]
    fn test_hosts_files_match_hostnames_and_ignore_local_entries() {
        let hosts = "\
# Title: list
127.0.0.1 localhost localhost.localdomain
255.255.255.255 broadcasthost
fe80::1%lo0 localhost
127.0.0.1 local
0.0.0.0 0.0.0.0

0.0.0.0 ads.example.com # inline note
127.0.0.1\tTracker.example.net\talias.example.org.
:: v6.example.com
";
        for (format, suffix) in [("hosts", false), ("hosts_suffix", true)] {
            let (snapshot, skipped) = hosts_snapshot(format, hosts);
            let matches = |name| {
                snapshot
                    .matcher
                    .is_match_name(&Name::from_ascii(name).unwrap())
            };
            assert_eq!(skipped, 0);
            for name in [
                "ads.example.com",
                "tracker.example.net",
                "alias.example.org",
                "v6.example.com",
                "sub.inline.example",
            ] {
                assert!(matches(name), "{format}: {name}");
            }
            assert_eq!(matches("sub.ads.example.com"), suffix, "{format}");
            for name in ["example.com", "localhost", "printer.local", "note"] {
                assert!(!matches(name), "{format}: {name}");
            }
        }
    }

    #[test]
    fn test_hosts_files_skip_lines_without_an_address() {
        let (snapshot, skipped) = hosts_snapshot(
            "hosts",
            "ads.example.com\nfull:b.example.com\n0.0.0.0 bad..example ok.example\n",
        );
        assert_eq!(skipped, 3);
        assert!(
            snapshot
                .matcher
                .is_match_name(&Name::from_ascii("ok.example").unwrap())
        );
        assert!(
            !snapshot
                .matcher
                .is_match_name(&Name::from_ascii("ads.example.com").unwrap())
        );
        assert!(serde_yaml_ng::from_str::<DomainSetArgs>("file_format: dnsmasq").is_err());
    }

    #[tokio::test]
    async fn test_reload_all_invalid_keeps_snapshot_but_empty_file_clears() {
        AppClock::start();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("domains.txt");
        std::fs::write(&path, "valid.example\n").unwrap();
        let provider = DomainSet {
            tag: "test".into(),
            args: Arc::new(DomainSetArgs {
                files: vec![path.display().to_string()],
                ..Default::default()
            }),
            referenced_sets: Vec::new(),
            snapshot: ArcSwap::from_pointee(DomainSetSnapshot::default()),
        };
        provider.reload().await.unwrap();
        let name = Name::from_ascii("valid.example").unwrap();
        std::fs::write(&path, "domain:.bad\nregexp:[\n").unwrap();
        assert!(provider.reload().await.is_err());
        assert!(provider.contains_name(&name));
        std::fs::write(&path, "# empty\n").unwrap();
        provider.reload().await.unwrap();
        assert!(!provider.contains_name(&name));
    }

    #[test]
    fn test_case_insensitive_and_trailing_dot() {
        let mut m = DomainRuleMatcher::default();
        add_domain_rule(&mut m, "full:Google.Com", "test").unwrap();
        m.finalize().unwrap();
        assert!(m.is_match_name(&Name::from_ascii("google.com.").unwrap()));
        assert!(m.is_match_name(&Name::from_ascii("GOOGLE.COM").unwrap()));
    }

    #[derive(Debug)]
    struct StaticDomainProvider {
        domain: String,
    }

    #[async_trait]
    impl Plugin for StaticDomainProvider {
        fn tag(&self) -> &str {
            "static-provider"
        }

        async fn init(
            &mut self,
            _context: &crate::plugin::PluginInitContext<'_>,
        ) -> crate::infra::error::Result<()> {
            Ok(())
        }

        async fn destroy(&self) -> crate::infra::error::Result<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl Provider for StaticDomainProvider {
        fn as_any(&self) -> &dyn Any {
            self
        }

        async fn reload(&self) -> DnsResult<()> {
            Ok(())
        }

        fn contains_name(&self, name: &Name) -> bool {
            name.as_str().eq_ignore_ascii_case(&self.domain)
        }

        fn contains_ip(&self, _ip: IpAddr) -> bool {
            false
        }
    }

    #[test]
    fn test_contains_with_shared_set() {
        let mut local = DomainRuleMatcher::default();
        add_domain_rule(&mut local, "local.example", "test").unwrap();
        local.finalize().unwrap();

        let shared = Arc::new(StaticDomainProvider {
            domain: "shared.example".to_string(),
        }) as Arc<dyn Provider>;

        let ds = DomainSet {
            tag: "test".to_string(),
            args: Arc::new(DomainSetArgs::default()),
            referenced_sets: vec![shared.clone()],
            snapshot: ArcSwap::from_pointee(DomainSetSnapshot { matcher: local }),
        };
        assert!(ds.contains_name(&Name::from_ascii("local.example").unwrap()));
        assert!(!ds.contains_name(&Name::from_ascii("none.example").unwrap()));
        assert!(shared.contains_name(&Name::from_ascii("shared.example").unwrap()));
        assert!(ds.contains_name(&Name::from_ascii("shared.example").unwrap()));
    }
}
