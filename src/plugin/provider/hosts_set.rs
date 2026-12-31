// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! `hosts_set` provider plugin.
//!
//! Loads files in hosts format as a domain set, so that public blocklists
//! published only as hosts files can be used without conversion. The address
//! of a line is checked and ignored; static answers are the `hosts` executor's
//! job.

use std::any::Any;
use std::fmt::Display;
use std::net::IpAddr;
use std::sync::Arc;

use arc_swap::ArcSwap;
use async_trait::async_trait;
use serde::Deserialize;
use tracing::info;

use crate::config::types::PluginConfig;
use crate::core::rule_matcher::{DomainRuleKind, DomainRuleMatcher};
use crate::infra::clock::AppClock;
use crate::infra::error::{DnsError, Result as DnsResult};
use crate::infra::io::{LineClassifier, TextSource};
use crate::infra::task::spawn_isolated_build;
use crate::plugin::domain_rules::{DomainRuleDiagnostics, InvalidDomainRule};
use crate::plugin::provider::Provider;
use crate::plugin::{Plugin, PluginFactory, UninitializedPlugin};
use crate::plugin_factory;
use crate::proto::{Name, Question};

/// What a hostname in the files matches.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MatchMode {
    /// Only itself, as in a hosts file.
    #[default]
    Exact,
    /// Itself and its subdomains.
    Suffix,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostsSetArgs {
    /// Files with `<IP> <hostname> [aliases...]` lines.
    files: Vec<String>,
    #[serde(default)]
    mode: MatchMode,
}

#[derive(Debug)]
pub struct HostsSet {
    tag: String,
    args: Arc<HostsSetArgs>,
    matcher: ArcSwap<DomainRuleMatcher>,
}

impl HostsSet {
    /// Returns the matcher and the number of skipped entries.
    fn build_matcher(tag: &str, args: &HostsSetArgs) -> DnsResult<(DomainRuleMatcher, usize)> {
        let start_ms = AppClock::elapsed_millis();
        let kind = match args.mode {
            MatchMode::Exact => DomainRuleKind::Full,
            MatchMode::Suffix => DomainRuleKind::Domain,
        };
        let mut matcher = DomainRuleMatcher::default();
        let mut diagnostics = DomainRuleDiagnostics::default();
        let mut hostnames = 0usize;
        TextSource::new("args", &[], &args.files)
            .scan(&LineClassifier::new(&["#"]), |line| -> DnsResult<()> {
                if line.annotations().blank || line.annotations().leading_comment.is_some() {
                    return Ok(());
                }
                hostnames += add_hosts_line(
                    &mut matcher,
                    &mut diagnostics,
                    kind,
                    line.trimmed(),
                    line.location(),
                );
                Ok(())
            })
            .map_err(|error| DnsError::plugin(format!("failed to load hosts files: {error}")))?;
        diagnostics.log(tag, "hosts_set");
        matcher.finalize().map_err(DnsError::plugin)?;

        info!(
            tag = %tag,
            hostnames,
            skipped = diagnostics.skipped(),
            mode = ?args.mode,
            elapsed_ms = AppClock::elapsed_millis().saturating_sub(start_ms),
            "hosts_set snapshot built"
        );
        Ok((matcher, diagnostics.skipped()))
    }
}

/// Adds the hostnames of one line and returns how many were added.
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
impl Plugin for HostsSet {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> DnsResult<()> {
        self.reload().await
    }

    async fn destroy(&self) -> DnsResult<()> {
        Ok(())
    }
}

#[async_trait]
impl Provider for HostsSet {
    fn as_any(&self) -> &dyn Any {
        self
    }

    #[inline]
    #[hotpath::measure]
    fn contains_name(&self, name: &Name) -> bool {
        self.matcher.load().is_match_name(name)
    }

    #[inline]
    #[hotpath::measure]
    fn contains_question(&self, question: &Question) -> bool {
        self.contains_name(question.name())
    }

    #[hotpath::measure]
    async fn reload(&self) -> DnsResult<()> {
        let tag = self.tag.clone();
        let args = self.args.clone();
        let (matcher, skipped) = spawn_isolated_build("hosts_set snapshot build", move || {
            Self::build_matcher(&tag, &args)
        })
        .await?;
        if skipped > 0 && !matcher.has_rules() && self.matcher.load().has_rules() {
            return Err(DnsError::plugin(format!(
                "hosts_set '{}' reload skipped all {skipped} invalid entries; keeping previous snapshot",
                self.tag
            )));
        }
        self.matcher.store(Arc::new(matcher));
        Ok(())
    }

    fn supports_domain_matching(&self) -> bool {
        true
    }
}

#[derive(Debug, Clone)]
#[plugin_factory("hosts_set")]
pub struct HostsSetFactory;

impl PluginFactory for HostsSetFactory {
    fn create(
        &self,
        plugin_config: &PluginConfig,
        _init_context: &crate::plugin::PluginInitContext<'_>,
    ) -> DnsResult<UninitializedPlugin> {
        let args = plugin_config
            .args
            .clone()
            .ok_or_else(|| DnsError::plugin("hosts_set provider requires args"))?;
        let args = serde_yaml_ng::from_value::<HostsSetArgs>(args)
            .map_err(|e| DnsError::plugin(format!("failed to parse hosts_set config: {}", e)))?;
        if args.files.is_empty() {
            return Err(DnsError::plugin(format!(
                "plugin '{}' hosts_set args.files must not be empty",
                plugin_config.tag
            )));
        }

        Ok(UninitializedPlugin::Provider(Box::new(HostsSet {
            tag: plugin_config.tag.clone(),
            args: Arc::new(args),
            matcher: ArcSwap::from_pointee(DomainRuleMatcher::default()),
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `hosts_set` over one file in a folder of its own.
    fn provider(mode: MatchMode) -> (HostsSet, std::path::PathBuf, tempfile::TempDir) {
        AppClock::start();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts");
        let args = HostsSetArgs {
            files: vec![path.display().to_string()],
            mode,
        };
        let set = HostsSet {
            tag: "test".into(),
            args: Arc::new(args),
            matcher: ArcSwap::from_pointee(DomainRuleMatcher::default()),
        };
        (set, path, dir)
    }

    fn matches(set: &HostsSet, name: &str) -> bool {
        set.contains_name(&Name::from_ascii(name).unwrap())
    }

    #[tokio::test]
    async fn test_hostnames_match_and_local_entries_are_ignored() {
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
        for (mode, suffix) in [(MatchMode::Exact, false), (MatchMode::Suffix, true)] {
            let (set, path, _dir) = provider(mode);
            std::fs::write(&path, hosts).unwrap();
            assert_eq!(HostsSet::build_matcher("test", &set.args).unwrap().1, 0);
            set.reload().await.unwrap();
            for name in [
                "ads.example.com",
                "tracker.example.net",
                "alias.example.org",
                "v6.example.com",
            ] {
                assert!(matches(&set, name), "{mode:?}: {name}");
            }
            assert_eq!(matches(&set, "sub.ads.example.com"), suffix, "{mode:?}");
            for name in ["example.com", "localhost", "printer.local", "note"] {
                assert!(!matches(&set, name), "{mode:?}: {name}");
            }
        }
    }

    #[tokio::test]
    async fn test_invalid_lines_are_skipped_and_never_empty_a_loaded_set() {
        let (set, path, _dir) = provider(MatchMode::Exact);
        std::fs::write(
            &path,
            "ads.example.com\nfull:b.example.com\n0.0.0.0 bad..example ok.example\n",
        )
        .unwrap();
        assert_eq!(HostsSet::build_matcher("test", &set.args).unwrap().1, 3);
        set.reload().await.unwrap();
        assert!(matches(&set, "ok.example"));
        assert!(!matches(&set, "ads.example.com"));

        // A list of another format in its place, such as an error page.
        std::fs::write(&path, "<html>\nads.example.com\n").unwrap();
        assert!(set.reload().await.is_err());
        assert!(matches(&set, "ok.example"));
        // An empty list is what the file says.
        std::fs::write(&path, "# empty\n").unwrap();
        set.reload().await.unwrap();
        assert!(!matches(&set, "ok.example"));
    }

    #[test]
    fn test_args() {
        let parse = serde_yaml_ng::from_str::<HostsSetArgs>;
        assert!(matches!(
            parse("files: [a]").unwrap().mode,
            MatchMode::Exact
        ));
        assert!(parse("mode: suffix").is_err(), "files are required");
        assert!(parse("files: [a]\nmode: keyword").is_err());
    }
}
