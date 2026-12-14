// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use async_trait::async_trait;
use tracing::{debug, info, warn};

use super::bogus::BogusAnswerFilter;
use super::is_timeout_error;
use super::metrics::ForwardMetrics;
use crate::core::context::DnsContext;
use crate::infra::error::{DnsError, Result};
use crate::infra::network::upstream::Upstream;
use crate::infra::observability::metrics::{register_metric_source, unregister_metric_source};
use crate::plugin::Plugin;
use crate::plugin::executor::{ExecStep, Executor};

/// Single-upstream DNS forwarder
///
/// Forwards DNS queries to a single configured upstream server.
/// Handles timeouts and logs errors appropriately.
#[allow(unused)]
#[derive(Debug)]
pub(super) struct SingleDnsForwarder {
    /// Plugin identifier
    pub(super) tag: String,

    /// Upstream DNS resolver
    pub(super) upstream: Box<dyn Upstream>,

    /// Whether to stop the executor chain after a successful upstream response.
    pub(super) short_circuit: bool,

    /// Upstream answers matching these rules are discarded.
    pub(super) bogus: BogusAnswerFilter,

    pub(super) metrics: Arc<ForwardMetrics>,
}

#[async_trait]
impl Plugin for SingleDnsForwarder {
    fn tag(&self) -> &str {
        self.tag.as_str()
    }

    async fn init(&mut self, _context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
        info!("DNS SingleDnsForwarder initialized tag: {}", self.tag);
        register_metric_source(self.metrics.clone())
    }

    async fn destroy(&self) -> Result<()> {
        unregister_metric_source(&self.tag);
        Ok(())
    }
}

#[async_trait]
impl Executor for SingleDnsForwarder {
    #[hotpath::measure]
    async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
        let start_ms = self.metrics.record_query_start();
        self.metrics.record_upstream_start(0);
        match self.upstream.query(context.request.clone()).await {
            Ok(res) => {
                if let Some(bogus_ip) = self.bogus.bogus_answer_ip(&res) {
                    // The upstream did respond, so keep its success/latency
                    // counters, but the answer itself is unusable.
                    self.metrics.record_upstream_success(0, start_ms);
                    self.metrics.record_bogus_answer(0);
                    self.metrics.record_error(start_ms, false);
                    let upstream = &self.upstream.connection_info().raw_addr;
                    debug!(
                        plugin_tag = %self.tag,
                        %upstream,
                        question = ?context.request.first_question(),
                        answer_ip = %bogus_ip,
                        "discarded bogus answer"
                    );
                    return Err(DnsError::plugin(format!(
                        "forward plugin '{}' discarded bogus answer from upstream '{}'",
                        self.tag, upstream
                    )));
                }
                context.set_response(res);
                self.metrics.record_success(start_ms);
                self.metrics.record_upstream_success(0, start_ms);
                self.metrics.record_upstream_adopted(0);
            }
            Err(e) => {
                let timeout = is_timeout_error(&e);
                self.metrics.record_error(start_ms, timeout);
                self.metrics.record_upstream_error(0, start_ms, timeout);
                warn!(
                    "DNS query failed - upstream: {}, source: {}, queries: {:?}, id: {}, reason: {}",
                    super::upstream_log_name(self.upstream.connection_info()),
                    context.peer_addr(),
                    context.request.questions(),
                    context.request.id(),
                    e
                );
                return Err(DnsError::plugin(format!(
                    "forward plugin '{}' query failed: {}",
                    self.tag, e
                )));
            }
        }
        Ok(self.completion_step())
    }
}

impl SingleDnsForwarder {
    #[inline]
    fn completion_step(&self) -> ExecStep {
        if self.short_circuit {
            ExecStep::Stop
        } else {
            ExecStep::Next
        }
    }
}
