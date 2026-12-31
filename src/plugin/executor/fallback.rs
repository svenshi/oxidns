// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! `fallback` executor plugin.
//!
//! Runs a primary executor and falls back to a secondary executor on
//! failure/timeout or a configured primary response code.
//!
//! Scheduling model:
//! - `primary` starts immediately.
//! - `secondary` starts after `threshold` milliseconds, or starts immediately
//!   in standby mode (`always_standby = true`).
//! - first successful response wins; unfinished sibling tasks are cancelled.
//!
//! Result semantics:
//! - if either branch produces an acceptable response, plugin writes it to
//!   `DnsContext.response` and returns `Next`.
//! - configured `fallback_rcodes` are rejected only on the primary path.
//! - if both branches return no response, plugin continues the sequence without
//!   writing a response.
//! - if both branches fail, plugin returns error so the server request handler
//!   can generate a failure response.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Deserializer};
use serde_yaml_ng::Value;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::debug;

use crate::config::types::PluginConfig;
use crate::core::context::DnsContext;
use crate::infra::error::{DnsError, Result};
use crate::infra::observability::metrics::{
    MetricLabel, MetricSample, MetricSink, MetricSource, register_metric_source,
    unregister_metric_source,
};
use crate::plugin::dependency::DependencySpec;
use crate::plugin::executor::{ExecStep, Executor};
use crate::plugin::{Plugin, PluginFactory, UninitializedPlugin};
use crate::plugin_factory;
use crate::proto::Rcode;

#[derive(Debug, Clone, Deserialize)]
struct FallbackConfig {
    /// Executor tag used as the primary path.
    primary: String,
    /// Executor tag used as the standby path.
    secondary: String,
    /// Timeout threshold in milliseconds before primary is treated as slow.
    /// `0` starts the standby path immediately.
    #[serde(default = "default_threshold_ms")]
    threshold: u64,
    /// Primary response codes treated as failures; empty preserves normal
    /// behavior.
    #[serde(default, deserialize_with = "deserialize_fallback_rcodes")]
    fallback_rcodes: Vec<u16>,
    /// Always run standby path in parallel regardless of primary latency.
    #[serde(default)]
    always_standby: bool,
    /// Whether to stop the executor chain after fallback picks a response.
    #[serde(default)]
    short_circuit: bool,
}

fn deserialize_fallback_rcodes<'de, D>(deserializer: D) -> std::result::Result<Vec<u16>, D::Error>
where
    D: Deserializer<'de>,
{
    Vec::<Value>::deserialize(deserializer)?
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            let code = match value {
                Value::Number(number) => number.as_u64().and_then(|n| u16::try_from(n).ok()),
                Value::String(token) => Rcode::from_token(token.trim()).map(u16::from),
                _ => None,
            };
            code.ok_or_else(|| {
                serde::de::Error::custom(format!(
                    "fallback_rcodes[{index}] must be a decimal integer (0..65535) or RCODE mnemonic"
                ))
            })
        })
        .collect()
}

fn default_threshold_ms() -> u64 {
    500
}

#[derive(Debug)]
struct FallbackExecutor {
    tag: String,
    primary_tag: String,
    secondary_tag: String,
    primary: Arc<dyn Executor>,
    secondary: Arc<dyn Executor>,
    threshold: Duration,
    fallback_rcodes: Arc<[u16]>,
    always_standby: bool,
    short_circuit: bool,
    metrics: Arc<FallbackMetrics>,
}

#[derive(Debug)]
struct FallbackMetrics {
    tag: String,
    primary_total: AtomicU64,
    primary_error_total: AtomicU64,
    secondary_total: AtomicU64,
}

impl FallbackMetrics {
    fn new(tag: String) -> Self {
        Self {
            tag,
            primary_total: AtomicU64::new(0),
            primary_error_total: AtomicU64::new(0),
            secondary_total: AtomicU64::new(0),
        }
    }
}

impl MetricSource for FallbackMetrics {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn plugin_type(&self) -> &'static str {
        "fallback"
    }

    fn collect(&self, sink: &mut dyn MetricSink) {
        let labels = [MetricLabel::new("plugin_tag", self.tag.as_str())];
        sink.emit(MetricSample::counter(
            "fallback_primary_total",
            "Total fallback primary executions.",
            &labels,
            self.primary_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "fallback_primary_error_total",
            "Total fallback primary executions that failed to produce an acceptable response.",
            &labels,
            self.primary_error_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "fallback_secondary_total",
            "Total fallback secondary executions.",
            &labels,
            self.secondary_total.load(Ordering::Relaxed),
        ));
    }
}

struct Outcome {
    context: Option<DnsContext>,
    source: &'static str,
    error: Option<String>,
    no_response: bool,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum PrimaryState {
    Running,
    Success,
    Failed,
}

#[async_trait]
impl Plugin for FallbackExecutor {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
        register_metric_source(self.metrics.clone())
    }

    async fn destroy(&self) -> Result<()> {
        unregister_metric_source(&self.tag);
        Ok(())
    }
}

#[async_trait]
impl Executor for FallbackExecutor {
    #[hotpath::measure]
    async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
        let mut join_set = JoinSet::new();
        let (primary_state_tx, primary_state_rx) = watch::channel(PrimaryState::Running);

        let primary = self.primary.clone();
        let primary_ctx = context.copy_for_subquery();
        let primary_metrics = self.metrics.clone();
        let fallback_rcodes = self.fallback_rcodes.clone();
        join_set.spawn(async move {
            primary_metrics
                .primary_total
                .fetch_add(1, Ordering::Relaxed);
            let outcome = run_executor(primary, primary_ctx, "primary", &fallback_rcodes).await;
            let state = if outcome.context.is_some() {
                PrimaryState::Success
            } else {
                PrimaryState::Failed
            };
            if state == PrimaryState::Failed {
                primary_metrics
                    .primary_error_total
                    .fetch_add(1, Ordering::Relaxed);
            }
            let _ = primary_state_tx.send(state);
            outcome
        });

        let secondary = self.secondary.clone();
        let secondary_ctx = context.copy_for_subquery();
        let delay = self.threshold;
        let always_standby = self.always_standby;
        let mut primary_state_rx = primary_state_rx.clone();
        let secondary_metrics = self.metrics.clone();
        join_set.spawn(async move {
            if !always_standby {
                let sleeper = tokio::time::sleep(delay);
                tokio::pin!(sleeper);
                loop {
                    tokio::select! {
                        // Poll the primary state first: when the sleeper and a
                        // primary success are both ready, avoid firing a
                        // wasted standby query that the main loop would abort.
                        biased;
                        changed = primary_state_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            match *primary_state_rx.borrow() {
                                PrimaryState::Running => {}
                                PrimaryState::Success => {
                                    // Primary already won before threshold; skip secondary execution
                                    // and return an empty outcome just to unblock join loop.
                                    return Outcome {
                                        context: None,
                                        source: "secondary",
                                        error: None,
                                        no_response: false,
                                    };
                                }
                                PrimaryState::Failed => break,
                            }
                        }
                        _ = &mut sleeper => break,
                    }
                }
            }
            secondary_metrics
                .secondary_total
                .fetch_add(1, Ordering::Relaxed);
            run_executor(secondary, secondary_ctx, "secondary", &[]).await
        });

        let mut last_err = String::new();
        let mut buffered_secondary: Option<DnsContext> = None;
        let mut secondary_can_win = !self.always_standby;
        let standby_timer = tokio::time::sleep(self.threshold);
        tokio::pin!(standby_timer);
        loop {
            tokio::select! {
                _ = &mut standby_timer, if self.always_standby && !secondary_can_win => {
                    secondary_can_win = true;
                    // In standby mode, secondary can finish early but should not win until
                    // the threshold elapses. Flush buffered response once timer fires.
                    if let Some(secondary_ctx) = buffered_secondary.take() {
                        context.apply_subquery_result(secondary_ctx);
                        join_set.abort_all();
                        return Ok(self.completion_step());
                    }
                }
                joined = join_set.join_next() => {
                    let Some(joined) = joined else {
                        break;
                    };
                    let outcome = match joined {
                        Ok(outcome) => outcome,
                        Err(e) => {
                            last_err = format!("fallback subtask join error: {}", e);
                            continue;
                        }
                    };

                    match outcome.source {
                        "primary" => {
                            if let Some(primary_ctx) = outcome.context {
                                context.apply_subquery_result(primary_ctx);
                                join_set.abort_all();
                                return Ok(self.completion_step());
                            }
                            // A failed primary cannot win, even before the standby threshold.
                            secondary_can_win = true;
                            if let Some(secondary_ctx) = buffered_secondary.take() {
                                context.apply_subquery_result(secondary_ctx);
                                join_set.abort_all();
                                return Ok(self.completion_step());
                            }
                        }
                        "secondary" => {
                            if let Some(secondary_ctx) = outcome.context {
                                if !self.always_standby || secondary_can_win {
                                    context.apply_subquery_result(secondary_ctx);
                                    join_set.abort_all();
                                    return Ok(self.completion_step());
                                }
                                // Standby mode before threshold: keep secondary result as backup
                                // and still wait for primary to finish or timer to fire.
                                buffered_secondary = Some(secondary_ctx);
                            }
                        }
                        _ => {}
                    }

                    if let Some(err) = outcome.error.filter(|_| !outcome.no_response) {
                        if !last_err.is_empty() {
                            last_err.push_str("; ");
                        }
                        last_err.push_str(&format!("{}: {}", outcome.source, err));
                    }
                }
            }
        }

        if last_err.is_empty() {
            debug!(
                "Fallback '{}' produced no response from '{}' or '{}'; continuing",
                self.tag, self.primary_tag, self.secondary_tag
            );
            return Ok(ExecStep::Next);
        }

        Err(DnsError::plugin(last_err))
    }
}

impl FallbackExecutor {
    #[inline]
    fn completion_step(&self) -> ExecStep {
        if self.short_circuit {
            ExecStep::Stop
        } else {
            ExecStep::Next
        }
    }
}

#[derive(Debug, Clone)]
#[plugin_factory("fallback")]
pub struct FallbackFactory;

impl PluginFactory for FallbackFactory {
    fn get_dependency_specs(&self, plugin_config: &PluginConfig) -> Vec<DependencySpec> {
        plugin_config
            .args
            .clone()
            .and_then(|args| serde_yaml_ng::from_value::<FallbackConfig>(args).ok())
            .map(|cfg| {
                vec![
                    DependencySpec::executor("args.primary", cfg.primary),
                    DependencySpec::executor("args.secondary", cfg.secondary),
                ]
            })
            .unwrap_or_default()
    }

    fn create(
        &self,
        plugin_config: &PluginConfig,
        init_context: &crate::plugin::PluginInitContext<'_>,
    ) -> Result<UninitializedPlugin> {
        let cfg: FallbackConfig = serde_yaml_ng::from_value(
            plugin_config
                .args
                .clone()
                .ok_or_else(|| DnsError::plugin("fallback requires args"))?,
        )
        .map_err(|e| DnsError::plugin(format!("failed to parse fallback config: {}", e)))?;

        let primary = init_context.executor("args.primary", cfg.primary.as_str())?;
        let secondary = init_context.executor("args.secondary", cfg.secondary.as_str())?;

        Ok(UninitializedPlugin::Executor(Box::new(FallbackExecutor {
            tag: plugin_config.tag.clone(),
            primary_tag: cfg.primary.clone(),
            secondary_tag: cfg.secondary.clone(),
            primary,
            secondary,
            threshold: Duration::from_millis(cfg.threshold),
            fallback_rcodes: cfg.fallback_rcodes.into(),
            always_standby: cfg.always_standby,
            short_circuit: cfg.short_circuit,
            metrics: Arc::new(FallbackMetrics::new(plugin_config.tag.clone())),
        })))
    }
}

async fn run_executor(
    executor: Arc<dyn Executor>,
    mut context: DnsContext,
    source: &'static str,
    fallback_rcodes: &[u16],
) -> Outcome {
    match executor.execute_with_next(&mut context, None).await {
        Ok(step) => {
            let has_response = context.response().is_some();
            // Only the primary receives a configured list; the secondary is
            // terminal.
            let rejected_rcode = context
                .response()
                .map(|response| response.rcode().value())
                .filter(|rcode| fallback_rcodes.contains(rcode));
            Outcome {
                context: if has_response && rejected_rcode.is_none() {
                    Some(context)
                } else {
                    None
                },
                source,
                no_response: !has_response,
                error: if let Some(rcode) = rejected_rcode {
                    Some(format!(
                        "executor returned configured fallback RCODE {rcode}"
                    ))
                } else if has_response {
                    None
                } else {
                    Some(format!("executor returned {:?} without response", step))
                },
            }
        }
        Err(e) => Outcome {
            context: None,
            source,
            error: Some(e.to_string()),
            no_response: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::plugin::test_utils::{plugin_config, test_context};

    #[test]
    fn test_fallback_threshold_defaults_to_500_and_preserves_explicit_zero() {
        for (threshold, expected) in [("", 500), ("threshold: 0", 0), ("threshold: 200", 200)] {
            let cfg: FallbackConfig =
                serde_yaml_ng::from_str(&format!("primary: fast\nsecondary: slow\n{threshold}\n"))
                    .unwrap();
            assert_eq!(cfg.threshold, expected);
        }
    }

    #[test]
    fn test_fallback_rcodes_config() {
        for (raw, expected) in [
            ("", vec![]),
            ("fallback_rcodes: []", vec![]),
            (
                "fallback_rcodes: [2, servfail, '5', rEfUsEd, NXDOMAIN, BADVERS, BADSIG]",
                vec![2, 2, 5, 5, 3, 16, 16],
            ),
        ] {
            let cfg: FallbackConfig =
                serde_yaml_ng::from_str(&format!("primary: fast\nsecondary: slow\n{raw}\n"))
                    .unwrap();
            assert_eq!(cfg.fallback_rcodes, expected);
        }

        for raw in [
            "SERVFAIL",
            "null",
            "[null]",
            "[true]",
            "[-1]",
            "[2.5]",
            "[65536]",
            "[UNKNOWN]",
        ] {
            let result = serde_yaml_ng::from_str::<FallbackConfig>(&format!(
                "primary: fast\nsecondary: slow\nfallback_rcodes: {raw}\n"
            ));
            assert!(result.is_err(), "{raw} should fail");
        }
    }

    // Exercise the actual scheduler with paused time for both modes, both
    // completion orders, and a threshold larger than either branch delay.
    #[tokio::test(start_paused = true)]
    async fn test_fallback_configured_rcodes_switch_immediately_in_both_modes() {
        for always_standby in [false, true] {
            for (primary_delay, secondary_delay) in [(10, 20), (20, 10)] {
                for rcode in [Rcode::ServFail, Rcode::Refused] {
                    let metrics = Arc::new(FallbackMetrics::new("fb".to_string()));
                    let executor = FallbackExecutor {
                        tag: "fb".to_string(),
                        primary_tag: "primary".to_string(),
                        secondary_tag: "secondary".to_string(),
                        primary: Arc::new(StubExecutor {
                            tag: "primary".to_string(),
                            should_fail: false,
                            response_rcode: Some(rcode),
                            refused_with_next: false,
                            delay: Duration::from_millis(primary_delay),
                        }),
                        secondary: Arc::new(StubExecutor {
                            tag: "secondary".to_string(),
                            should_fail: false,
                            response_rcode: Some(Rcode::NoError),
                            refused_with_next: false,
                            delay: Duration::from_millis(secondary_delay),
                        }),
                        threshold: Duration::from_secs(1),
                        fallback_rcodes: Arc::from([2, 5]),
                        always_standby,
                        short_circuit: true,
                        metrics: metrics.clone(),
                    };
                    let start = tokio::time::Instant::now();
                    let mut context = test_context();
                    let step = executor.execute(&mut context).await.unwrap();
                    assert!(matches!(step, ExecStep::Stop));
                    assert_eq!(context.response().unwrap().rcode(), Rcode::NoError);
                    assert!(start.elapsed() < executor.threshold);
                    assert_eq!(metrics.primary_error_total.load(Ordering::Relaxed), 1);
                    assert_eq!(metrics.secondary_total.load(Ordering::Relaxed), 1);
                }
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn test_fallback_unlisted_primary_and_secondary_rcodes_remain_acceptable() {
        for (fallback_rcodes, primary_rcode, secondary_rcode, expected, secondary_total) in [
            (vec![], Rcode::ServFail, Rcode::NoError, Rcode::ServFail, 0),
            (vec![2], Rcode::NXDomain, Rcode::NoError, Rcode::NXDomain, 0),
            (
                vec![2],
                Rcode::ServFail,
                Rcode::ServFail,
                Rcode::ServFail,
                1,
            ),
        ] {
            let metrics = Arc::new(FallbackMetrics::new("fb".to_string()));
            let executor = FallbackExecutor {
                tag: "fb".to_string(),
                primary_tag: "primary".to_string(),
                secondary_tag: "secondary".to_string(),
                primary: Arc::new(StubExecutor {
                    tag: "primary".to_string(),
                    should_fail: false,
                    response_rcode: Some(primary_rcode),
                    refused_with_next: false,
                    delay: Duration::ZERO,
                }),
                secondary: Arc::new(StubExecutor {
                    tag: "secondary".to_string(),
                    should_fail: false,
                    response_rcode: Some(secondary_rcode),
                    refused_with_next: false,
                    delay: Duration::from_millis(10),
                }),
                threshold: Duration::from_secs(1),
                fallback_rcodes: fallback_rcodes.into(),
                always_standby: false,
                short_circuit: false,
                metrics: metrics.clone(),
            };
            let mut context = test_context();
            executor.execute(&mut context).await.unwrap();
            assert_eq!(context.response().unwrap().rcode(), expected);
            assert_eq!(
                metrics.primary_error_total.load(Ordering::Relaxed),
                secondary_total
            );
            assert_eq!(
                metrics.secondary_total.load(Ordering::Relaxed),
                secondary_total
            );
        }
    }

    #[test]
    fn test_fallback_factory_requires_args() {
        let factory = FallbackFactory;
        let cfg = plugin_config("fb", "fallback", None);
        assert!(crate::plugin::test_utils::create_plugin_for_test(&factory, &cfg).is_err());
    }

    #[derive(Debug)]
    struct StubExecutor {
        tag: String,
        should_fail: bool,
        response_rcode: Option<Rcode>,
        refused_with_next: bool,
        delay: Duration,
    }

    #[async_trait]
    impl Plugin for StubExecutor {
        fn tag(&self) -> &str {
            &self.tag
        }

        async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
            Ok(())
        }

        async fn destroy(&self) -> Result<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl Executor for StubExecutor {
        fn with_next(&self) -> bool {
            self.refused_with_next
        }

        async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if self.should_fail {
                return Err(DnsError::plugin("stub failed"));
            }
            if let Some(rcode) = self.response_rcode {
                context.set_response(context.request.response(rcode));
            }
            Ok(ExecStep::Next)
        }

        async fn execute_with_next(
            &self,
            context: &mut DnsContext,
            next: Option<crate::plugin::executor::ExecutorNext>,
        ) -> Result<ExecStep> {
            if self.refused_with_next {
                let _ = next;
                context.set_response(context.request.response(crate::proto::Rcode::Refused));
                return Ok(ExecStep::Next);
            }
            self.execute(context).await
        }
    }

    #[tokio::test]
    async fn test_run_executor_reports_success_and_errors() {
        let success = run_executor(
            Arc::new(StubExecutor {
                tag: "ok".to_string(),
                should_fail: false,
                response_rcode: Some(Rcode::NoError),
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            test_context(),
            "primary",
            &[],
        )
        .await;
        assert!(success.context.is_some());
        assert!(success.error.is_none());

        let no_response = run_executor(
            Arc::new(StubExecutor {
                tag: "noresp".to_string(),
                should_fail: false,
                response_rcode: None,
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            test_context(),
            "secondary",
            &[],
        )
        .await;
        assert!(no_response.context.is_none());
        assert!(
            no_response
                .error
                .as_deref()
                .is_some_and(|e| e.contains("without response"))
        );

        let failed = run_executor(
            Arc::new(StubExecutor {
                tag: "err".to_string(),
                should_fail: true,
                response_rcode: None,
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            test_context(),
            "primary",
            &[],
        )
        .await;
        assert!(failed.context.is_none());
        assert!(
            failed
                .error
                .as_deref()
                .is_some_and(|e| e.contains("stub failed"))
        );
    }

    #[tokio::test]
    async fn test_run_executor_supports_with_next_executor() {
        let outcome = run_executor(
            Arc::new(StubExecutor {
                tag: "with_next".to_string(),
                should_fail: false,
                response_rcode: None,
                refused_with_next: true,
                delay: Duration::ZERO,
            }),
            test_context(),
            "primary",
            &[],
        )
        .await;

        let context = outcome
            .context
            .expect("with-next executor should produce a response");
        assert_eq!(
            context
                .response()
                .expect("with-next executor should set response")
                .rcode(),
            crate::proto::Rcode::Refused
        );
        assert!(outcome.error.is_none());
    }

    #[test]
    fn test_fallback_config_accepts_short_circuit() {
        let cfg: FallbackConfig = serde_yaml_ng::from_str(
            r#"
primary: "fast"
secondary: "slow"
short_circuit: true
"#,
        )
        .expect("fallback config should parse");

        assert!(cfg.short_circuit);
    }

    #[tokio::test]
    async fn test_fallback_execute_stops_when_short_circuit_enabled() {
        let metrics = Arc::new(FallbackMetrics::new("fb".to_string()));
        let executor = FallbackExecutor {
            tag: "fb".to_string(),
            primary_tag: "primary".to_string(),
            secondary_tag: "secondary".to_string(),
            primary: Arc::new(StubExecutor {
                tag: "primary".to_string(),
                should_fail: false,
                response_rcode: Some(Rcode::NoError),
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            secondary: Arc::new(StubExecutor {
                tag: "secondary".to_string(),
                should_fail: false,
                response_rcode: None,
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            threshold: Duration::from_secs(60),
            fallback_rcodes: Arc::from([]),
            always_standby: false,
            short_circuit: true,
            metrics: metrics.clone(),
        };

        let mut context = test_context();
        let step = executor.execute(&mut context).await.unwrap();

        assert!(matches!(step, ExecStep::Stop));
        assert!(context.response().is_some());
        assert_eq!(metrics.primary_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.primary_error_total.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.secondary_total.load(Ordering::Relaxed), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn test_fallback_zero_threshold_allows_immediate_secondary_response() {
        for always_standby in [false, true] {
            let metrics = Arc::new(FallbackMetrics::new("fb".to_string()));
            let executor = FallbackExecutor {
                tag: "fb".to_string(),
                primary_tag: "primary".to_string(),
                secondary_tag: "secondary".to_string(),
                primary: Arc::new(StubExecutor {
                    tag: "primary".to_string(),
                    should_fail: false,
                    response_rcode: Some(Rcode::NoError),
                    refused_with_next: false,
                    delay: Duration::from_millis(100),
                }),
                secondary: Arc::new(StubExecutor {
                    tag: "secondary".to_string(),
                    should_fail: false,
                    response_rcode: Some(Rcode::NoError),
                    refused_with_next: false,
                    delay: Duration::ZERO,
                }),
                threshold: Duration::ZERO,
                fallback_rcodes: Arc::from([]),
                always_standby,
                short_circuit: false,
                metrics: metrics.clone(),
            };
            let start = tokio::time::Instant::now();
            let mut context = test_context();
            executor.execute(&mut context).await.unwrap();
            assert!(start.elapsed() < Duration::from_millis(100));
            assert!(context.response().is_some());
            assert_eq!(metrics.secondary_total.load(Ordering::Relaxed), 1);
            assert_eq!(metrics.primary_error_total.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn test_fallback_metrics_record_primary_error_and_secondary() {
        let metrics = Arc::new(FallbackMetrics::new("fb".to_string()));
        let executor = FallbackExecutor {
            tag: "fb".to_string(),
            primary_tag: "primary".to_string(),
            secondary_tag: "secondary".to_string(),
            primary: Arc::new(StubExecutor {
                tag: "primary".to_string(),
                should_fail: true,
                response_rcode: None,
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            secondary: Arc::new(StubExecutor {
                tag: "secondary".to_string(),
                should_fail: false,
                response_rcode: Some(Rcode::NoError),
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            threshold: Duration::ZERO,
            fallback_rcodes: Arc::from([]),
            always_standby: false,
            short_circuit: false,
            metrics: metrics.clone(),
        };

        let mut context = test_context();
        let step = executor.execute(&mut context).await.unwrap();

        assert!(matches!(step, ExecStep::Next));
        assert!(context.response().is_some());
        assert_eq!(metrics.primary_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.primary_error_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.secondary_total.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn test_fallback_continues_when_branches_return_no_response() {
        let metrics = Arc::new(FallbackMetrics::new("fb".to_string()));
        let executor = FallbackExecutor {
            tag: "fb".to_string(),
            primary_tag: "primary".to_string(),
            secondary_tag: "secondary".to_string(),
            primary: Arc::new(StubExecutor {
                tag: "primary".to_string(),
                should_fail: false,
                response_rcode: None,
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            secondary: Arc::new(StubExecutor {
                tag: "secondary".to_string(),
                should_fail: false,
                response_rcode: None,
                refused_with_next: false,
                delay: Duration::ZERO,
            }),
            threshold: Duration::ZERO,
            fallback_rcodes: Arc::from([]),
            always_standby: false,
            short_circuit: true,
            metrics: metrics.clone(),
        };

        let mut context = test_context();
        let step = executor.execute(&mut context).await.unwrap();

        assert!(matches!(step, ExecStep::Next));
        assert!(context.response().is_none());
        assert_eq!(metrics.primary_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.primary_error_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.secondary_total.load(Ordering::Relaxed), 1);
    }
}
