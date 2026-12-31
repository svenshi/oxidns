// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! `download` executor plugin.
//!
//! Downloads one or more remote `http/https` files into local directories and
//! overwrites the target files after the new content is fully written.
//!
//! Execution semantics:
//! - each configured download runs sequentially in declaration order;
//! - an item that fails in a way that may not repeat, or times out, is tried
//!   again up to `retries` times, with a growing delay;
//! - an item that still fails logs a warning and does not stop later items;
//! - the executor always returns [`ExecStep::Next`]; and
//! - the DNS request/response itself is never mutated.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_yaml_ng::Value;
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use tracing::{info, warn};
use url::Url;

use crate::config::types::PluginConfig;
use crate::core::context::DnsContext;
use crate::infra::error::{DnsError, Result};
use crate::infra::network::http_client::{HttpClient, HttpClientOptions, HttpRequestOptions};
#[cfg(test)]
use crate::infra::network::proxy::{Socks5Opt, parse_optional_socks5};
use crate::infra::observability::metrics::{
    MetricLabel, MetricSample, MetricSink, MetricSource, register_metric_source,
    unregister_metric_source,
};
use crate::infra::system::deserialize_duration_option;
use crate::plugin::executor::{ExecStep, Executor};
use crate::plugin::{Plugin, PluginFactory, UninitializedPlugin};
use crate::plugin_factory;

#[cfg(feature = "api")]
mod api;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRIES: u32 = 10;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct DownloadConfig {
    #[serde(default, deserialize_with = "deserialize_duration_option")]
    timeout: Option<Duration>,
    retries: Option<u32>,
    insecure_skip_verify: Option<bool>,
    outbound: Option<String>,
    socks5: Option<String>,
    startup_if_missing: Option<bool>,
    downloads: Vec<DownloadItemConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct DownloadItemConfig {
    url: String,
    dir: String,
    filename: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DownloadTarget {
    url: String,
    dir: PathBuf,
    filename: String,
    path: PathBuf,
}

#[derive(Debug)]
struct DownloadMetrics {
    tag: String,
    success_total: AtomicU64,
    failure_total: AtomicU64,
    timeout_total: AtomicU64,
    retry_total: AtomicU64,
}

impl DownloadMetrics {
    fn new(tag: String) -> Self {
        Self {
            tag,
            success_total: AtomicU64::new(0),
            failure_total: AtomicU64::new(0),
            timeout_total: AtomicU64::new(0),
            retry_total: AtomicU64::new(0),
        }
    }
}

impl MetricSource for DownloadMetrics {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn plugin_type(&self) -> &'static str {
        "download"
    }

    fn collect(&self, sink: &mut dyn MetricSink) {
        let labels = [MetricLabel::new("plugin_tag", self.tag.as_str())];
        sink.emit(MetricSample::counter(
            "download_success_total",
            "Total successful file downloads.",
            &labels,
            self.success_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "download_failure_total",
            "Total failed file downloads (excluding timeouts).",
            &labels,
            self.failure_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "download_timeout_total",
            "Total file downloads that timed out.",
            &labels,
            self.timeout_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "download_retry_total",
            "Total retry attempts of file downloads, whatever their outcome.",
            &labels,
            self.retry_total.load(Ordering::Relaxed),
        ));
    }
}

#[derive(Debug)]
struct DownloadExecutor {
    runtime: Arc<DownloadRuntime>,
}

#[derive(Debug)]
struct DownloadRuntime {
    tag: String,
    client: HttpClient,
    timeout: Duration,
    retries: u32,
    downloads: Vec<DownloadTarget>,
    insecure_skip_verify: bool,
    socks5: Option<String>,
    metrics: Arc<DownloadMetrics>,
    run_lock: Mutex<()>,
}

#[async_trait]
impl Plugin for DownloadExecutor {
    fn tag(&self) -> &str {
        &self.runtime.tag
    }

    async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
        #[cfg(feature = "api")]
        api::register(self.runtime.clone())?;
        register_metric_source(self.runtime.metrics.clone())
    }

    async fn destroy(&self) -> Result<()> {
        unregister_metric_source(&self.runtime.tag);
        Ok(())
    }
}

#[async_trait]
impl Executor for DownloadExecutor {
    #[hotpath::measure]
    async fn execute(&self, _context: &mut DnsContext) -> Result<ExecStep> {
        let _run = self.runtime.run_lock.lock().await;
        self.runtime.download_batch(&self.runtime.downloads).await;
        Ok(ExecStep::Next)
    }
}

#[derive(Debug)]
enum DownloadFailure {
    Failed(DnsError),
    TimedOut,
}

impl std::fmt::Display for DownloadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(err) => err.fmt(f),
            Self::TimedOut => f.write_str("timed out"),
        }
    }
}

impl DownloadFailure {
    /// Whether another attempt could succeed. A missing file, a refused
    /// certificate or a full disk would only fail again.
    fn may_not_repeat(&self) -> bool {
        matches!(self, Self::TimedOut | Self::Failed(DnsError::Transient(_)))
    }
}

/// Delay before the given retry, counted from 1: 1s, 2s, 4s and so on.
fn retry_delay(retry: u32) -> Duration {
    Duration::from_secs(1 << (retry - 1).min(5)).min(MAX_RETRY_DELAY)
}

impl DownloadRuntime {
    async fn download_batch(&self, downloads: &[DownloadTarget]) -> (usize, usize) {
        let mut success_count = 0usize;
        let mut failure_count = 0usize;

        for item in downloads {
            match self.download_with_retries(item).await {
                Ok(()) => {
                    success_count += 1;
                    self.metrics.success_total.fetch_add(1, Ordering::Relaxed);
                    info!(
                        plugin = %self.tag,
                        url = %item.url,
                        target = %item.path.display(),
                        timeout_ms = self.timeout.as_millis(),
                        insecure_skip_verify = self.insecure_skip_verify,
                        socks5 = self.socks5.as_deref().unwrap_or(""),
                        "download completed"
                    );
                }
                Err(DownloadFailure::Failed(err)) => {
                    failure_count += 1;
                    self.metrics.failure_total.fetch_add(1, Ordering::Relaxed);
                    warn!(
                        plugin = %self.tag,
                        url = %item.url,
                        target = %item.path.display(),
                        error = %err,
                        "download failed; continuing with remaining items"
                    );
                }
                Err(DownloadFailure::TimedOut) => {
                    failure_count += 1;
                    self.metrics.timeout_total.fetch_add(1, Ordering::Relaxed);
                    warn!(
                        plugin = %self.tag,
                        url = %item.url,
                        target = %item.path.display(),
                        timeout_ms = self.timeout.as_millis(),
                        "download timed out; continuing with remaining items"
                    );
                }
            }
        }

        info!(
            plugin = %self.tag,
            successes = success_count,
            failures = failure_count,
            total = downloads.len(),
            "download batch finished"
        );

        (success_count, failure_count)
    }

    /// Downloads one item, trying again up to `retries` times after a failure
    /// that may not repeat. Every attempt has the whole `timeout`; the outcome
    /// is that of the last one.
    async fn download_with_retries(
        &self,
        item: &DownloadTarget,
    ) -> std::result::Result<(), DownloadFailure> {
        let mut retry = 0;
        loop {
            let failure = match timeout(self.timeout, self.download_one(item)).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(err)) => DownloadFailure::Failed(err),
                Err(_) => DownloadFailure::TimedOut,
            };
            if retry >= self.retries || !failure.may_not_repeat() {
                return Err(failure);
            }
            retry += 1;
            let delay = retry_delay(retry);
            warn!(
                plugin = %self.tag,
                url = %item.url,
                target = %item.path.display(),
                error = %failure,
                retry,
                retries = self.retries,
                delay_ms = delay.as_millis(),
                "download attempt failed; trying again"
            );
            sleep(delay).await;
            self.metrics.retry_total.fetch_add(1, Ordering::Relaxed);
        }
    }

    async fn download_one(&self, item: &DownloadTarget) -> Result<()> {
        self.client
            .download(
                HttpRequestOptions::from_url(item.url.as_str()),
                item.path.as_path(),
            )
            .await
    }
}

#[derive(Debug, Clone)]
#[plugin_factory("download")]
pub struct DownloadFactory;

impl PluginFactory for DownloadFactory {
    fn validate_config(&self, plugin_config: &PluginConfig) -> Result<()> {
        let cfg = download_config(plugin_config)?;
        checked_retries(&plugin_config.tag, cfg.retries)?;
        resolve_download_targets(&plugin_config.tag, cfg.downloads).map(|_| ())
    }

    fn prepare_startup<'a>(
        &'a self,
        plugin_config: &'a PluginConfig,
        _context: &'a crate::plugin::PluginBuildSession,
    ) -> BoxFuture<'a, Result<()>> {
        let plugin_tag = plugin_config.tag.clone();
        Box::pin(async move {
            let runtime = build_download_runtime_config(plugin_config)?;
            if !runtime.startup_if_missing {
                return Ok(());
            }

            let missing_targets = runtime
                .downloads
                .iter()
                .filter(|item| !item.path.exists())
                .collect::<Vec<_>>();

            if missing_targets.is_empty() {
                info!(
                    plugin = %plugin_tag,
                    total = runtime.downloads.len(),
                    "startup download skipped; all target files already exist"
                );
                return Ok(());
            }

            let executor = DownloadRuntime {
                tag: plugin_tag.clone(),
                client: HttpClient::new(runtime.http_options.clone()),
                timeout: runtime.timeout,
                retries: runtime.retries,
                downloads: runtime.downloads.clone(),
                insecure_skip_verify: runtime.insecure_skip_verify,
                socks5: runtime.raw_socks5,
                metrics: Arc::new(DownloadMetrics::new(plugin_tag.clone())),
                run_lock: Mutex::new(()),
            };

            info!(
                plugin = %plugin_tag,
                missing = missing_targets.len(),
                total = runtime.downloads.len(),
                timeout_ms = runtime.timeout.as_millis(),
                "startup download began for missing target files"
            );

            for item in missing_targets {
                match executor.download_with_retries(item).await {
                    Ok(()) => {
                        info!(
                            plugin = %executor.tag,
                            url = %item.url,
                            target = %item.path.display(),
                            "startup download completed for missing target"
                        );
                    }
                    Err(DownloadFailure::Failed(err)) => {
                        return Err(DnsError::plugin(format!(
                            "startup download failed for '{}' -> '{}': {}",
                            item.url,
                            item.path.display(),
                            err
                        )));
                    }
                    Err(DownloadFailure::TimedOut) => {
                        return Err(DnsError::plugin(format!(
                            "startup download timed out for '{}' -> '{}'",
                            item.url,
                            item.path.display()
                        )));
                    }
                }
            }

            Ok(())
        })
    }

    fn create(
        &self,
        plugin_config: &PluginConfig,
        _init_context: &crate::plugin::PluginInitContext<'_>,
    ) -> Result<UninitializedPlugin> {
        let runtime = build_download_runtime_config(plugin_config)?;

        Ok(UninitializedPlugin::Executor(Box::new(DownloadExecutor {
            runtime: Arc::new(DownloadRuntime {
                tag: plugin_config.tag.clone(),
                client: HttpClient::new(runtime.http_options),
                timeout: runtime.timeout,
                retries: runtime.retries,
                downloads: runtime.downloads,
                insecure_skip_verify: runtime.insecure_skip_verify,
                socks5: runtime.raw_socks5,
                metrics: Arc::new(DownloadMetrics::new(plugin_config.tag.clone())),
                run_lock: Mutex::new(()),
            }),
        })))
    }

    fn quick_setup(&self, tag: &str, param: Option<String>) -> Result<UninitializedPlugin> {
        let raw = param.ok_or_else(|| {
            DnsError::plugin("download quick setup requires '<url> <dir>' arguments")
        })?;
        let (url, dir) = parse_quick_setup(raw.as_str())?;
        let downloads = resolve_download_targets(
            tag,
            vec![DownloadItemConfig {
                url,
                dir,
                filename: None,
            }],
        )?;

        Ok(UninitializedPlugin::Executor(Box::new(DownloadExecutor {
            runtime: Arc::new(DownloadRuntime {
                tag: tag.to_string(),
                client: HttpClient::new(HttpClientOptions::from_outbound(
                    false,
                    None,
                    None,
                    |raw| DnsError::plugin(format!("invalid download socks5 proxy '{}'", raw)),
                )?),
                timeout: DEFAULT_TIMEOUT,
                retries: 0,
                downloads,
                insecure_skip_verify: false,
                socks5: None,
                metrics: Arc::new(DownloadMetrics::new(tag.to_string())),
                run_lock: Mutex::new(()),
            }),
        })))
    }
}

struct DownloadRuntimeConfig {
    timeout: Duration,
    retries: u32,
    downloads: Vec<DownloadTarget>,
    insecure_skip_verify: bool,
    startup_if_missing: bool,
    raw_socks5: Option<String>,
    http_options: HttpClientOptions,
}

fn build_download_runtime_config(plugin_config: &PluginConfig) -> Result<DownloadRuntimeConfig> {
    let cfg = download_config(plugin_config)?;

    let insecure_skip_verify = cfg.insecure_skip_verify.unwrap_or(false);
    let http_options = HttpClientOptions::from_outbound(
        insecure_skip_verify,
        cfg.outbound.as_deref(),
        cfg.socks5.as_deref(),
        |raw| DnsError::plugin(format!("invalid download socks5 proxy '{}'", raw)),
    )?;

    Ok(DownloadRuntimeConfig {
        timeout: cfg.timeout.unwrap_or(DEFAULT_TIMEOUT),
        retries: checked_retries(&plugin_config.tag, cfg.retries)?,
        downloads: resolve_download_targets(&plugin_config.tag, cfg.downloads)?,
        insecure_skip_verify,
        startup_if_missing: cfg.startup_if_missing.unwrap_or(true),
        raw_socks5: cfg.socks5,
        http_options,
    })
}

/// The configured `retries`, none by default.
fn checked_retries(plugin_tag: &str, retries: Option<u32>) -> Result<u32> {
    match retries.unwrap_or(0) {
        retries @ 0..=MAX_RETRIES => Ok(retries),
        _ => Err(DnsError::plugin(format!(
            "plugin '{}' field 'args.retries' must be at most {}",
            plugin_tag, MAX_RETRIES
        ))),
    }
}

fn download_config(plugin_config: &PluginConfig) -> Result<DownloadConfig> {
    plugin_config
        .args
        .clone()
        .ok_or_else(|| DnsError::plugin("download requires configuration arguments"))
        .and_then(parse_download_config)
}

fn parse_download_config(args: Value) -> Result<DownloadConfig> {
    serde_yaml_ng::from_value::<DownloadConfig>(args)
        .map_err(|e| DnsError::plugin(format!("failed to parse download config: {}", e)))
}

fn parse_quick_setup(raw: &str) -> Result<(String, String)> {
    let mut parts = raw.trim().splitn(2, char::is_whitespace);
    let url = parts
        .next()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .ok_or_else(|| DnsError::plugin("download quick setup requires a non-empty URL"))?;
    let dir = parts
        .next()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .ok_or_else(|| DnsError::plugin("download quick setup requires a non-empty directory"))?;
    Ok((url.to_string(), dir.to_string()))
}

fn resolve_download_targets(
    plugin_tag: &str,
    downloads: Vec<DownloadItemConfig>,
) -> Result<Vec<DownloadTarget>> {
    if downloads.is_empty() {
        return Err(DnsError::plugin(format!(
            "plugin '{}' download args.downloads must not be empty",
            plugin_tag
        )));
    }

    let mut targets = Vec::with_capacity(downloads.len());
    let mut seen_paths = HashSet::new();

    for (idx, item) in downloads.into_iter().enumerate() {
        let url = parse_download_url(plugin_tag, idx, item.url.as_str())?;
        let dir = item.dir.trim();
        if dir.is_empty() {
            return Err(DnsError::plugin(format!(
                "plugin '{}' field 'args.downloads[{}].dir' must not be empty",
                plugin_tag, idx
            )));
        }

        let filename = item
            .filename
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| filename_from_url(&url).unwrap_or_default());
        if filename.is_empty() {
            return Err(DnsError::plugin(format!(
                "plugin '{}' field 'args.downloads[{}]' could not derive filename from url '{}'",
                plugin_tag, idx, item.url
            )));
        }

        let dir_path = PathBuf::from(dir);
        let path = dir_path.join(&filename);
        let path_key = path.to_string_lossy().to_string();
        if !seen_paths.insert(path_key.clone()) {
            return Err(DnsError::plugin(format!(
                "plugin '{}' has duplicate download target path '{}'",
                plugin_tag, path_key
            )));
        }

        targets.push(DownloadTarget {
            url: url.to_string(),
            dir: dir_path,
            filename,
            path,
        });
    }

    Ok(targets)
}

fn parse_download_url(plugin_tag: &str, idx: usize, raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|e| {
        DnsError::plugin(format!(
            "plugin '{}' field 'args.downloads[{}].url' is invalid: {}",
            plugin_tag, idx, e
        ))
    })?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        scheme => Err(DnsError::plugin(format!(
            "plugin '{}' field 'args.downloads[{}].url' uses unsupported scheme '{}'",
            plugin_tag, idx, scheme
        ))),
    }
}

fn filename_from_url(url: &Url) -> Option<String> {
    url.path_segments()
        .and_then(Iterator::last)
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
fn parse_socks5(raw: Option<&str>) -> Result<Option<Socks5Opt>> {
    parse_optional_socks5(raw, |raw| {
        DnsError::plugin(format!("invalid download socks5 proxy '{}'", raw))
    })
}

#[cfg(test)]
mod tests {
    use serde_yaml_ng::Value;

    use super::*;
    use crate::plugin::executor::ExecStep;
    use crate::plugin::test_utils::{plugin_config, test_context};

    #[test]
    fn test_parse_quick_setup_requires_url_and_dir() {
        assert!(parse_quick_setup("").is_err());
        assert!(parse_quick_setup("https://example.com/file.txt").is_err());
        let (url, dir) = parse_quick_setup("https://example.com/file.txt /tmp/downloads").unwrap();
        assert_eq!(url, "https://example.com/file.txt");
        assert_eq!(dir, "/tmp/downloads");
    }

    #[test]
    fn test_resolve_targets_rejects_invalid_values() {
        let err = resolve_download_targets("dl", Vec::new()).unwrap_err();
        assert!(err.to_string().contains("must not be empty"));

        let err = resolve_download_targets(
            "dl",
            vec![DownloadItemConfig {
                url: "ftp://example.com/file.txt".to_string(),
                dir: "/tmp".to_string(),
                filename: None,
            }],
        )
        .unwrap_err();
        assert!(err.to_string().contains("unsupported scheme"));

        let err = resolve_download_targets(
            "dl",
            vec![DownloadItemConfig {
                url: "https://example.com/".to_string(),
                dir: "/tmp".to_string(),
                filename: None,
            }],
        )
        .unwrap_err();
        assert!(err.to_string().contains("could not derive filename"));
    }

    #[test]
    fn test_resolve_targets_rejects_duplicate_paths() {
        let err = resolve_download_targets(
            "dl",
            vec![
                DownloadItemConfig {
                    url: "https://example.com/a.txt".to_string(),
                    dir: "/tmp".to_string(),
                    filename: Some("same.txt".to_string()),
                },
                DownloadItemConfig {
                    url: "https://example.com/b.txt".to_string(),
                    dir: "/tmp".to_string(),
                    filename: Some("same.txt".to_string()),
                },
            ],
        )
        .unwrap_err();
        assert!(err.to_string().contains("duplicate download target path"));
    }

    #[test]
    fn test_download_factory_create_rejects_invalid_config() {
        let factory = DownloadFactory;
        let cfg = plugin_config("download", "download", Some(Value::String("bad".into())));
        assert!(crate::plugin::test_utils::create_plugin_for_test(&factory, &cfg).is_err());
    }

    #[test]
    fn test_retries_default_to_none_and_are_bounded() {
        let config = |retries: &str| {
            let args = format!(
                "{retries}\ndownloads:\n  - url: https://example.com/a.txt\n    dir: /tmp\n"
            );
            let args = serde_yaml_ng::from_str(&args).unwrap();
            let config = plugin_config("dl", "download", Some(args));
            let runtime = build_download_runtime_config(&config);
            // Validation refuses what building the plugin would.
            assert_eq!(
                DownloadFactory.validate_config(&config).is_ok(),
                runtime.is_ok()
            );
            runtime
        };
        assert_eq!(config("").unwrap().retries, 0);
        assert_eq!(config("retries: 10").unwrap().retries, 10);
        let err = config("retries: 11").err().expect("11 should be rejected");
        assert!(err.to_string().contains("must be at most 10"));
    }

    #[test]
    fn test_retry_delay_doubles_up_to_the_limit() {
        let delays: Vec<_> = (1..=MAX_RETRIES)
            .map(|retry| retry_delay(retry).as_secs())
            .collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30, 30, 30, 30]);
    }

    #[test]
    fn test_parse_socks5_accepts_and_rejects_values() {
        let parsed = parse_socks5(Some("127.0.0.1:1080")).expect("valid socks5 should parse");
        assert!(parsed.is_some());

        let err = parse_socks5(Some("bad")).expect_err("invalid socks5 should fail");
        assert!(err.to_string().contains("invalid download socks5 proxy"));
    }

    #[tokio::test]
    async fn test_download_executor_returns_next_for_empty_runtime_errors() {
        let plugin = DownloadExecutor {
            runtime: Arc::new(DownloadRuntime {
                tag: "download".to_string(),
                client: HttpClient::new(HttpClientOptions::new(false, None)),
                timeout: Duration::from_millis(10),
                retries: 0,
                downloads: vec![DownloadTarget {
                    url: "http://127.0.0.1:9/missing.txt".to_string(),
                    dir: PathBuf::from("/tmp"),
                    filename: "missing.txt".to_string(),
                    path: PathBuf::from("/tmp/missing.txt"),
                }],
                insecure_skip_verify: false,
                socks5: None,
                metrics: Arc::new(DownloadMetrics::new("download".to_string())),
                run_lock: Mutex::new(()),
            }),
        };
        let mut ctx = test_context();
        let step = plugin
            .execute(&mut ctx)
            .await
            .expect("execute should not fail");
        assert!(matches!(step, ExecStep::Next));
    }
}
