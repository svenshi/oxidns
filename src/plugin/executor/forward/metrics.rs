// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicU64, Ordering};

use crate::infra::clock::AppClock;
use crate::infra::network::upstream::ConnectionInfo;
use crate::infra::observability::metrics::{MetricLabel, MetricSample, MetricSink, MetricSource};

/// Per-upstream forward counters.
///
/// One entry per configured upstream, index-aligned with the forwarder's
/// upstream list. The `upstream` label value is the upstream tag when set, else
/// its resolved address; both are startup-fixed and bounded by the config, so
/// this stays within the generic metrics layer's low-cardinality contract.
#[derive(Debug)]
struct UpstreamMetrics {
    name: String,
    query_total: AtomicU64,
    success_total: AtomicU64,
    error_total: AtomicU64,
    timeout_total: AtomicU64,
    adopted_total: AtomicU64,
    bogus_total: AtomicU64,
    latency_count: AtomicU64,
    latency_sum_ms: AtomicU64,
}

impl UpstreamMetrics {
    fn new(name: String) -> Self {
        Self {
            name,
            query_total: AtomicU64::new(0),
            success_total: AtomicU64::new(0),
            error_total: AtomicU64::new(0),
            timeout_total: AtomicU64::new(0),
            adopted_total: AtomicU64::new(0),
            bogus_total: AtomicU64::new(0),
            latency_count: AtomicU64::new(0),
            latency_sum_ms: AtomicU64::new(0),
        }
    }

    #[inline]
    fn record_latency(&self, start_ms: u64) {
        let elapsed = AppClock::elapsed_millis().saturating_sub(start_ms);
        self.latency_count.fetch_add(1, Ordering::Relaxed);
        self.latency_sum_ms.fetch_add(elapsed, Ordering::Relaxed);
    }
}

#[derive(Debug)]
pub(super) struct ForwardMetrics {
    pub(super) tag: String,
    pub(super) query_total: AtomicU64,
    pub(super) error_total: AtomicU64,
    pub(super) timeout_total: AtomicU64,
    pub(super) incomplete_alias_selected_total: AtomicU64,
    pub(super) latency_count: AtomicU64,
    latency_sum_ms: AtomicU64,
    upstreams: Vec<UpstreamMetrics>,
}

impl ForwardMetrics {
    pub(super) fn new(tag: String, upstream_names: Vec<String>) -> Self {
        Self {
            tag,
            query_total: AtomicU64::new(0),
            error_total: AtomicU64::new(0),
            timeout_total: AtomicU64::new(0),
            incomplete_alias_selected_total: AtomicU64::new(0),
            latency_count: AtomicU64::new(0),
            latency_sum_ms: AtomicU64::new(0),
            upstreams: upstream_names
                .into_iter()
                .map(UpstreamMetrics::new)
                .collect(),
        }
    }

    #[inline]
    pub(super) fn record_query_start(&self) -> u64 {
        self.query_total.fetch_add(1, Ordering::Relaxed);
        AppClock::elapsed_millis()
    }

    #[inline]
    pub(super) fn record_success(&self, upstream_idx: usize, start_ms: u64) {
        self.record_upstream_adopted(upstream_idx);
        self.record_latency(start_ms);
    }

    #[inline]
    pub(super) fn record_error(&self, start_ms: u64, timeout: bool) {
        self.error_total.fetch_add(1, Ordering::Relaxed);
        if timeout {
            self.timeout_total.fetch_add(1, Ordering::Relaxed);
        }
        self.record_latency(start_ms);
    }

    #[inline]
    pub(super) fn record_incomplete_alias_selected(&self) {
        self.incomplete_alias_selected_total
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn record_latency(&self, start_ms: u64) {
        let elapsed = AppClock::elapsed_millis().saturating_sub(start_ms);
        self.latency_count.fetch_add(1, Ordering::Relaxed);
        self.latency_sum_ms.fetch_add(elapsed, Ordering::Relaxed);
    }

    #[inline]
    pub(super) fn record_upstream_start(&self, idx: usize) -> u64 {
        if let Some(up) = self.upstreams.get(idx) {
            up.query_total.fetch_add(1, Ordering::Relaxed);
        }
        AppClock::elapsed_millis()
    }

    #[inline]
    pub(super) fn record_upstream_success(&self, idx: usize, start_ms: u64) {
        if let Some(up) = self.upstreams.get(idx) {
            up.success_total.fetch_add(1, Ordering::Relaxed);
            up.record_latency(start_ms);
        }
    }

    #[inline]
    pub(super) fn record_upstream_error(&self, idx: usize, start_ms: u64, timeout: bool) {
        if let Some(up) = self.upstreams.get(idx) {
            up.error_total.fetch_add(1, Ordering::Relaxed);
            if timeout {
                up.timeout_total.fetch_add(1, Ordering::Relaxed);
            }
            up.record_latency(start_ms);
        }
    }

    /// Count one forward query whose selected response came from this upstream.
    #[inline]
    fn record_upstream_adopted(&self, idx: usize) {
        if let Some(up) = self.upstreams.get(idx) {
            up.adopted_total.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Count one upstream response discarded by `bogus_answer_ips`.
    #[inline]
    pub(super) fn record_bogus_answer(&self, idx: usize) {
        if let Some(up) = self.upstreams.get(idx) {
            up.bogus_total.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    pub(super) fn upstream_adopted_counts(&self) -> Vec<u64> {
        self.upstreams
            .iter()
            .map(|up| up.adopted_total.load(Ordering::Relaxed))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn upstream_success_count(&self, idx: usize) -> u64 {
        self.upstreams
            .get(idx)
            .map(|up| up.success_total.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(super) fn upstream_bogus_count(&self, idx: usize) -> u64 {
        self.upstreams
            .get(idx)
            .map(|up| up.bogus_total.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(super) fn bogus_answer_count(&self) -> u64 {
        self.upstreams
            .iter()
            .map(|up| up.bogus_total.load(Ordering::Relaxed))
            .sum()
    }
}

impl MetricSource for ForwardMetrics {
    fn tag(&self) -> &str {
        &self.tag
    }

    fn plugin_type(&self) -> &'static str {
        "forward"
    }

    fn collect(&self, sink: &mut dyn MetricSink) {
        let labels = [MetricLabel::new("plugin_tag", self.tag.as_str())];
        sink.emit(MetricSample::counter(
            "forward_query_total",
            "Total forward executor queries.",
            &labels,
            self.query_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "forward_error_total",
            "Total forward queries that failed to select a DNS response.",
            &labels,
            self.error_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "forward_timeout_total",
            "Total forward queries that timed out.",
            &labels,
            self.timeout_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "forward_incomplete_alias_selected_total",
            "Total selection-aware concurrent forward queries that selected an incomplete CNAME alias response as the best available result; single-upstream and fastest modes are excluded.",
            &labels,
            self.incomplete_alias_selected_total.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "forward_latency_count",
            "Total forward queries included in latency statistics.",
            &labels,
            self.latency_count.load(Ordering::Relaxed),
        ));
        sink.emit(MetricSample::counter(
            "forward_latency_sum_ms",
            "Total forward query latency in milliseconds.",
            &labels,
            self.latency_sum_ms.load(Ordering::Relaxed),
        ));

        let mut success_total = 0u64;
        let mut bogus_answer_total = 0u64;
        for up in &self.upstreams {
            let labels = [
                MetricLabel::new("plugin_tag", self.tag.as_str()),
                MetricLabel::new("upstream", up.name.as_str()),
            ];
            let adopted_total = up.adopted_total.load(Ordering::Relaxed);
            success_total += adopted_total;
            let bogus_total = up.bogus_total.load(Ordering::Relaxed);
            bogus_answer_total += bogus_total;
            sink.emit(MetricSample::counter(
                "forward_upstream_query_total",
                "Total queries attempted against this upstream.",
                &labels,
                up.query_total.load(Ordering::Relaxed),
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_success_total",
                "Total DNS responses received from this upstream, including responses discarded by the forwarder.",
                &labels,
                up.success_total.load(Ordering::Relaxed),
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_error_total",
                "Total failed attempts against this upstream.",
                &labels,
                up.error_total.load(Ordering::Relaxed),
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_timeout_total",
                "Total attempts against this upstream that timed out.",
                &labels,
                up.timeout_total.load(Ordering::Relaxed),
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_adopted_total",
                "Total forward queries whose response from this upstream was selected as the answer returned by the forward plugin.",
                &labels,
                adopted_total,
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_bogus_total",
                "Total responses from this upstream discarded because an answer address matched bogus_answer_ips.",
                &labels,
                bogus_total,
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_latency_count",
                "Total attempts against this upstream included in latency statistics.",
                &labels,
                up.latency_count.load(Ordering::Relaxed),
            ));
            sink.emit(MetricSample::counter(
                "forward_upstream_latency_sum_ms",
                "Total per-upstream attempt latency in milliseconds.",
                &labels,
                up.latency_sum_ms.load(Ordering::Relaxed),
            ));
        }
        sink.emit(MetricSample::counter(
            "forward_bogus_answer_total",
            "Total upstream responses discarded because an answer address matched bogus_answer_ips.",
            &labels,
            bogus_answer_total,
        ));
        sink.emit(MetricSample::counter(
            "forward_success_total",
            "Total forward queries that selected a DNS response.",
            &labels,
            success_total,
        ));
    }
}

/// Resolve a stable, collision-free label value for each upstream.
///
/// Uses the upstream tag when configured, otherwise its configured address. Any
/// duplicate identity is disambiguated with a `#<index>` suffix, incrementing
/// the suffix past any value already emitted so metric label sets never
/// collide.
pub(super) fn upstream_metric_names(infos: &[&ConnectionInfo]) -> Vec<String> {
    let mut names = Vec::with_capacity(infos.len());
    for (idx, info) in infos.iter().enumerate() {
        let base = info.tag.clone().unwrap_or_else(|| info.raw_addr.clone());
        let name = if names.contains(&base) {
            let mut suffix = idx;
            loop {
                let candidate = format!("{base}#{suffix}");
                if !names.contains(&candidate) {
                    break candidate;
                }
                suffix += 1;
            }
        } else {
            base
        };
        names.push(name);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct CollectSink {
        samples: Vec<(String, Option<String>, u64)>,
    }

    impl MetricSink for CollectSink {
        fn emit(&mut self, sample: MetricSample<'_>) {
            let upstream = sample
                .labels
                .iter()
                .find(|label| label.key == "upstream")
                .map(|label| label.value.to_string());
            self.samples
                .push((sample.name.to_string(), upstream, sample.value));
        }
    }

    #[test]
    fn upstream_bogus_metric_is_emitted_per_upstream() {
        let metrics = ForwardMetrics::new(
            "forward-test".to_string(),
            vec!["u0".to_string(), "u1".to_string()],
        );
        metrics.record_bogus_answer(0);
        metrics.record_bogus_answer(0);
        metrics.record_bogus_answer(1);

        let mut sink = CollectSink::default();
        metrics.collect(&mut sink);

        let got: Vec<_> = sink
            .samples
            .iter()
            .filter(|(name, _, _)| name == "forward_upstream_bogus_total")
            .map(|(_, upstream, value)| (upstream.as_deref(), *value))
            .collect();
        assert_eq!(got, vec![(Some("u0"), 2), (Some("u1"), 1)]);

        let bogus_answer_total: Vec<_> = sink
            .samples
            .iter()
            .filter(|(name, _, _)| name == "forward_bogus_answer_total")
            .map(|(_, _, value)| *value)
            .collect();
        assert_eq!(bogus_answer_total, vec![3]);
    }

    fn connection_with_tag(addr: &str, tag: Option<&str>) -> ConnectionInfo {
        let mut info = ConnectionInfo::with_addr(addr).expect("mock upstream addr must be valid");
        info.tag = tag.map(ToString::to_string);
        info
    }

    #[test]
    fn upstream_metric_names_skip_suffixes_already_used_by_other_upstreams() {
        let first = connection_with_tag("1.1.1.1", Some("dns#2"));
        let second = connection_with_tag("1.1.1.2", Some("dns"));
        let third = connection_with_tag("1.1.1.3", Some("dns"));

        assert_eq!(
            upstream_metric_names(&[&first, &second, &third]),
            vec!["dns#2", "dns", "dns#3"]
        );
    }

    #[test]
    fn upstream_metric_names_disambiguate_duplicates_without_collisions() {
        let first = connection_with_tag("1.1.1.1", Some("dns"));
        let second = connection_with_tag("1.1.1.2", Some("dns#1"));
        let third = connection_with_tag("1.1.1.3", Some("dns"));

        assert_eq!(
            upstream_metric_names(&[&first, &second, &third]),
            vec!["dns", "dns#1", "dns#2"]
        );
    }

    #[test]
    fn upstream_adopted_metric_is_emitted_per_upstream() {
        let metrics = ForwardMetrics::new(
            "forward-test".to_string(),
            vec!["u0".to_string(), "u1".to_string()],
        );
        metrics.record_upstream_adopted(0);
        metrics.record_upstream_adopted(0);
        metrics.record_upstream_adopted(1);

        let mut sink = CollectSink::default();
        metrics.collect(&mut sink);

        let got: Vec<_> = sink
            .samples
            .iter()
            .filter(|(name, _, _)| name == "forward_upstream_adopted_total")
            .map(|(_, upstream, value)| (upstream.as_deref(), *value))
            .collect();
        assert_eq!(got, vec![(Some("u0"), 2), (Some("u1"), 1)]);

        let success_total: Vec<_> = sink
            .samples
            .iter()
            .filter(|(name, _, _)| name == "forward_success_total")
            .map(|(_, _, value)| *value)
            .collect();
        assert_eq!(success_total, vec![3]);
    }
}
