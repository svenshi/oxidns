// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Forward to automatically discovered DNS on the default network.
//! Each configured executor owns its discovery task and upstream snapshot.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arc_swap::ArcSwapOption;
use async_trait::async_trait;
use serde::Deserialize;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::warn;

use super::config::{MAX_CONCURRENT_QUERIES, resolve_active_concurrent};
use super::is_timeout_error;
use super::metrics::ForwardMetrics;
use super::selection::{ResponseSelectionMode, select_response};
use crate::config::types::PluginConfig;
use crate::core::context::DnsContext;
use crate::core::response::{ResponseDisposition, classify_response};
use crate::infra::error::{DnsError, Result};
use crate::infra::network::default_resolver::{
    DISCOVERY_TIMEOUT, DefaultResolver, ResolverAddresses,
};
use crate::infra::network::upstream::{ConnectionInfo, Upstream, UpstreamBuilder};
use crate::infra::observability::metrics::{register_metric_source, unregister_metric_source};
use crate::plugin::executor::{ExecStep, Executor};
use crate::plugin::{Plugin, PluginFactory, PluginInitContext, UninitializedPlugin};
use crate::plugin_factory;
use crate::proto::Message;

const PLUGIN_TYPE: &str = "dhcp_dns_servers";

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum IpStack {
    #[default]
    Dual,
    Ipv4,
    Ipv6,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum GatewayFallback {
    #[default]
    Default,
    True,
    False,
}

fn deserialize_gateway_fallback<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<GatewayFallback, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value {
        Boolean(bool),
        Named(GatewayFallback),
    }

    Ok(match Value::deserialize(deserializer)? {
        Value::Boolean(true) => GatewayFallback::True,
        Value::Boolean(false) => GatewayFallback::False,
        Value::Named(mode) => mode,
    })
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DhcpDnsServersConfig {
    ip_stack: IpStack,
    #[serde(deserialize_with = "deserialize_gateway_fallback")]
    gateway_fallback: GatewayFallback,
    concurrent: Option<usize>,
    response_selection: ResponseSelectionMode,
    short_circuit: bool,
}

#[derive(Debug)]
#[plugin_factory("dhcp_dns_servers")]
struct DhcpDnsServersFactory;

impl PluginFactory for DhcpDnsServersFactory {
    fn create(
        &self,
        plugin_config: &PluginConfig,
        _context: &PluginInitContext<'_>,
    ) -> Result<UninitializedPlugin> {
        if !crate::infra::network::default_resolver::is_supported() {
            return Err(DnsError::plugin(
                "dhcp_dns_servers is not supported on this platform",
            ));
        }
        let config = plugin_config
            .args
            .clone()
            .map(serde_yaml_ng::from_value::<DhcpDnsServersConfig>)
            .transpose()
            .map_err(|e| DnsError::plugin(format!("failed to parse dhcp_dns_servers config: {e}")))?
            .unwrap_or_default();
        Ok(UninitializedPlugin::Executor(Box::new(
            DhcpDnsServersForwarder::new(plugin_config.tag.clone(), config),
        )))
    }
}

#[derive(Debug, Default)]
struct TransportGeneration {
    dual: Vec<Arc<dyn Upstream>>,
    ipv4: Vec<Arc<dyn Upstream>>,
    ipv6: Vec<Arc<dyn Upstream>>,
    gateways: Vec<Arc<dyn Upstream>>,
    gateway_split: usize,
    invalidated: CancellationToken,
}

impl TransportGeneration {
    fn build(addresses: &ResolverAddresses) -> Self {
        Self::from_addresses(addresses, |ip| {
            let target = SocketAddr::new(ip, 53).to_string();
            match ConnectionInfo::with_addr(&target).and_then(UpstreamBuilder::with_connection_info)
            {
                Ok(upstream) => Some(Arc::from(upstream)),
                Err(error) => {
                    warn!(%error, "Could not build discovered DNS upstream");
                    None
                }
            }
        })
    }

    fn from_addresses(
        addresses: &ResolverAddresses,
        mut build: impl FnMut(IpAddr) -> Option<Arc<dyn Upstream>>,
    ) -> Self {
        let mut generation = Self::default();
        for &ip in &addresses.candidates {
            let family = if ip.is_ipv4() {
                &mut generation.ipv4
            } else {
                &mut generation.ipv6
            };
            if family.len() == MAX_CONCURRENT_QUERIES {
                continue;
            }
            if let Some(upstream) = build(ip) {
                if generation.dual.len() < MAX_CONCURRENT_QUERIES {
                    generation.dual.push(upstream.clone());
                }
                family.push(upstream);
            }
        }
        let [gateway4, gateway6] = addresses.gateways;
        for (gateway, advertised) in [(gateway4, &generation.ipv4), (gateway6, &generation.ipv6)] {
            if let Some(ip) = gateway
                && let Some(upstream) = advertised
                    .iter()
                    .find(|upstream| upstream.connection_info().remote_ip == Some(ip))
                    .cloned()
                    .or_else(|| build(ip))
            {
                generation.gateways.push(upstream);
                generation.gateway_split += usize::from(ip.is_ipv4());
            }
        }
        generation
    }

    fn discovered(&self, stack: IpStack) -> &[Arc<dyn Upstream>] {
        match stack {
            IpStack::Dual => &self.dual,
            IpStack::Ipv4 => &self.ipv4,
            IpStack::Ipv6 => &self.ipv6,
        }
    }

    fn gateways(&self, stack: IpStack) -> &[Arc<dyn Upstream>] {
        match stack {
            IpStack::Dual => &self.gateways,
            IpStack::Ipv4 => &self.gateways[..self.gateway_split],
            IpStack::Ipv6 => &self.gateways[self.gateway_split..],
        }
    }
}

const REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const EVENT_SETTLE: Duration = Duration::from_millis(100);
const RETRY_INITIAL: Duration = Duration::from_secs(1);
const RETRY_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
struct TransportState {
    snapshot: ArcSwapOption<TransportGeneration>,
}

impl TransportState {
    fn replace(&self, next: Option<Arc<TransportGeneration>>) {
        if let Some(previous) = self.snapshot.swap(next) {
            previous.invalidated.cancel();
        }
    }

    fn publish(&self, addresses: &ResolverAddresses) {
        self.replace(Some(Arc::new(TransportGeneration::build(addresses))));
    }

    async fn run(self: Arc<Self>) {
        let mut retry = RETRY_INITIAL;
        loop {
            if let Err(error) = self.watch(&mut retry).await {
                self.replace(None);
                warn!(%error, ?retry, "Could not refresh default network DNS; retrying");
                sleep(retry).await;
                retry = (retry * 2).min(RETRY_LIMIT);
            }
        }
    }

    async fn refresh(&self, resolver: &mut DefaultResolver) -> std::io::Result<ResolverAddresses> {
        timeout(DISCOVERY_TIMEOUT, async {
            loop {
                tokio::select! {
                    biased;
                    event = resolver.changed() => {
                        event?;
                        self.replace(None);
                        sleep(EVENT_SETTLE).await;
                    }
                    addresses = DefaultResolver::discover() => return addresses,
                }
            }
        })
        .await?
    }

    async fn watch(&self, retry: &mut Duration) -> std::io::Result<()> {
        let mut resolver = DefaultResolver::new()?;
        let mut current = self.refresh(&mut resolver).await?;
        self.publish(&current);
        *retry = RETRY_INITIAL;
        loop {
            if let Ok(result) = timeout(REFRESH_INTERVAL, resolver.changed()).await {
                result?;
                // Do not use old local DNS across a possible network switch,
                // even when both networks advertise the same addresses.
                self.replace(None);
                sleep(EVENT_SETTLE).await;
            }
            let next = self.refresh(&mut resolver).await?;
            if self.snapshot.load().is_none() || next != current {
                self.publish(&next);
                current = next;
            }
        }
    }
}

#[derive(Debug)]
struct DhcpDnsServersForwarder {
    tag: String,
    ip_stack: IpStack,
    gateway_fallback: GatewayFallback,
    concurrent: Option<usize>,
    response_selection: ResponseSelectionMode,
    short_circuit: bool,
    transports: Arc<TransportState>,
    worker: Mutex<Option<AbortOnDropHandle<()>>>,
    metrics: Arc<ForwardMetrics>,
}

impl DhcpDnsServersForwarder {
    fn new(tag: String, config: DhcpDnsServersConfig) -> Self {
        Self {
            metrics: Arc::new(ForwardMetrics::for_plugin(
                tag.clone(),
                Vec::new(),
                PLUGIN_TYPE,
            )),
            tag,
            ip_stack: config.ip_stack,
            gateway_fallback: config.gateway_fallback,
            concurrent: config.concurrent,
            response_selection: config.response_selection,
            short_circuit: config.short_circuit,
            transports: Arc::new(TransportState::default()),
            worker: Mutex::new(None),
        }
    }
}

#[async_trait]
impl Plugin for DhcpDnsServersForwarder {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, _context: &PluginInitContext<'_>) -> Result<()> {
        register_metric_source(self.metrics.clone())?;
        let worker = self
            .worker
            .get_mut()
            .unwrap_or_else(|error| error.into_inner());
        *worker = Some(AbortOnDropHandle::new(tokio::spawn(
            self.transports.clone().run(),
        )));
        Ok(())
    }

    async fn destroy(&self) -> Result<()> {
        let worker = self
            .worker
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(worker) = worker {
            worker.abort();
            let _ = worker.await;
        }
        self.transports.replace(None);
        unregister_metric_source(&self.tag);
        Ok(())
    }
}

#[async_trait]
impl Executor for DhcpDnsServersForwarder {
    async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
        let start = self.metrics.record_query_start();
        let result = match self.transports.snapshot.load_full() {
            Some(snapshot) => tokio::select! {
                biased;
                _ = snapshot.invalidated.cancelled() => Err(DnsError::plugin("default network changed during DNS query")),
                result = self.query_default_network(&snapshot, &context.request) => result,
            },
            None => Err(DnsError::plugin(
                "default network DNS discovery is not ready",
            )),
        };
        match result {
            Ok(message) => {
                context.set_response(message);
                self.metrics.record_success(start);
                Ok(if self.short_circuit {
                    ExecStep::Stop
                } else {
                    ExecStep::Next
                })
            }
            Err(error) => {
                self.metrics.record_error(start, is_timeout_error(&error));
                Err(error)
            }
        }
    }
}

impl DhcpDnsServersForwarder {
    async fn query_default_network(
        &self,
        snapshot: &TransportGeneration,
        request: &Message,
    ) -> Result<Message> {
        let discovered = snapshot.discovered(self.ip_stack);
        if self.gateway_fallback == GatewayFallback::False {
            return self.query(discovered, request).await;
        }
        let gateways = snapshot.gateways(self.ip_stack);
        if discovered.is_empty() {
            return self.query(gateways, request).await;
        }

        let primary = self.query(discovered, request).await;
        let is_positive = |message: &Message| {
            classify_response(message, request.first_question()).is_complete_positive()
        };
        if self.gateway_fallback == GatewayFallback::Default
            || gateways.is_empty()
            || primary.as_ref().is_ok_and(is_positive)
        {
            return primary;
        }

        // A gateway already tried as an advertised DNS server is not a second
        // attempt.
        let attempted = &discovered[..self.active_concurrent(discovered.len())];
        let remaining: Vec<_> = gateways
            .iter()
            .filter(|gateway| !attempted.iter().any(|server| Arc::ptr_eq(server, gateway)))
            .cloned()
            .collect();
        if remaining.is_empty() {
            return primary;
        }

        let fallback = self.query(&remaining, request).await;
        match (primary, fallback) {
            (_, Ok(answer)) if is_positive(&answer) => Ok(answer),
            (Err(_), Ok(answer)) => Ok(answer),
            (primary, _) => primary,
        }
    }

    fn active_concurrent(&self, len: usize) -> usize {
        resolve_active_concurrent(self.concurrent.or(Some(MAX_CONCURRENT_QUERIES)), len)
    }

    async fn query(&self, upstreams: &[Arc<dyn Upstream>], request: &Message) -> Result<Message> {
        match upstreams {
            [] => Err(DnsError::plugin(format!(
                "dhcp_dns_servers plugin '{}': no usable DNS server on the default network",
                self.tag
            ))),
            [one] => one.query(request.clone()).await,
            upstreams => {
                let count = self.active_concurrent(upstreams.len());
                let mut queries = JoinSet::new();
                for upstream in upstreams.iter().take(count) {
                    let upstream = upstream.clone();
                    let message = request.clone();
                    queries.spawn(async move { upstream.query(message).await });
                }
                let question = match self.response_selection {
                    ResponseSelectionMode::Fastest => None,
                    _ => request.first_question(),
                };
                let (selected, error, _) =
                    select_response(&mut queries, count, question, self.response_selection).await;
                let selected = selected.ok_or_else(|| {
                    DnsError::plugin(format!(
                        "dhcp_dns_servers plugin '{}': {}",
                        self.tag,
                        error.as_deref().unwrap_or("no upstream response")
                    ))
                })?;
                if selected.disposition == Some(ResponseDisposition::IncompleteAlias) {
                    self.metrics.record_incomplete_alias_selected();
                }
                Ok(selected.message)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::network::upstream::QueryDeadline;

    #[tokio::test]
    async fn default_resolver_returns_not_ready_without_waiting_for_discovery() {
        crate::infra::clock::AppClock::start();
        let forwarder = DhcpDnsServersForwarder::new("not_ready_test".into(), Default::default());
        let mut context = DnsContext::new("127.0.0.1:12345".parse().unwrap(), Message::new());
        let result = timeout(Duration::from_millis(100), forwarder.execute(&mut context))
            .await
            .expect("request must not wait for discovery");
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("discovery is not ready")
        );
        assert!(context.response.is_none());
    }

    #[tokio::test]
    async fn default_resolver_destroy_reaps_worker_and_invalidates_snapshot() {
        crate::infra::clock::AppClock::start();
        let forwarder =
            DhcpDnsServersForwarder::new("worker_cleanup_test".into(), Default::default());
        let state = forwarder.transports.clone();
        let snapshot = Arc::new(TransportGeneration::default());
        state.replace(Some(snapshot.clone()));
        let work_state = state.clone();
        let handle = tokio::spawn(async move {
            std::future::pending::<()>().await;
            drop(work_state);
        });
        *forwarder.worker.lock().unwrap() = Some(AbortOnDropHandle::new(handle));
        forwarder.destroy().await.unwrap();
        assert!(snapshot.invalidated.is_cancelled());
        assert!(state.snapshot.load().is_none());
        assert_eq!(Arc::strong_count(&state), 2);
    }

    #[derive(Debug)]
    struct TestUpstream(ConnectionInfo);

    #[async_trait]
    impl Upstream for TestUpstream {
        async fn inner_query(&self, _: Message, _: QueryDeadline) -> Result<Message> {
            unreachable!("transport selection tests never send DNS queries")
        }

        fn connection_info(&self) -> &ConnectionInfo {
            &self.0
        }
    }

    fn generation(candidates: &[&str], gateways: [Option<&str>; 2]) -> TransportGeneration {
        TransportGeneration::from_addresses(
            &ResolverAddresses {
                candidates: candidates.iter().map(|ip| ip.parse().unwrap()).collect(),
                gateways: gateways.map(|gateway| gateway.map(|ip| ip.parse().unwrap())),
            },
            |ip| {
                let info = ConnectionInfo::with_addr(&SocketAddr::new(ip, 53).to_string()).unwrap();
                assert_eq!(info.remote_ip, Some(ip));
                Some(Arc::new(TestUpstream(info)))
            },
        )
    }

    fn ips(generation: &TransportGeneration, stack: IpStack) -> Vec<IpAddr> {
        let discovered = generation.discovered(stack);
        let upstreams = if discovered.is_empty() {
            generation.gateways(stack)
        } else {
            discovered
        };
        upstreams
            .iter()
            .map(|upstream| upstream.connection_info().remote_ip.unwrap())
            .collect()
    }

    fn parse(ips: &[&str]) -> Vec<IpAddr> {
        ips.iter().map(|value| value.parse().unwrap()).collect()
    }

    #[test]
    fn default_resolver_stack_yaml() {
        for (yaml, expected) in [
            ("{}", IpStack::Dual),
            ("ip_stack: dual", IpStack::Dual),
            ("ip_stack: ipv4", IpStack::Ipv4),
            ("ip_stack: ipv6", IpStack::Ipv6),
        ] {
            let config: DhcpDnsServersConfig = serde_yaml_ng::from_str(yaml).unwrap();
            assert_eq!(config.ip_stack, expected);
        }
        assert!(serde_yaml_ng::from_str::<DhcpDnsServersConfig>("ip_stack: bogus").is_err());
    }

    #[test]
    fn default_resolver_gateway_fallback_yaml() {
        for (yaml, expected) in [
            ("{}", GatewayFallback::Default),
            ("gateway_fallback: default", GatewayFallback::Default),
            ("gateway_fallback: true", GatewayFallback::True),
            ("gateway_fallback: false", GatewayFallback::False),
            ("gateway_fallback: 'true'", GatewayFallback::True),
            ("gateway_fallback: 'false'", GatewayFallback::False),
        ] {
            let config: DhcpDnsServersConfig = serde_yaml_ng::from_str(yaml).unwrap();
            assert_eq!(config.gateway_fallback, expected, "{yaml}");
        }
        for invalid in ["on-demand", "42", "null", "[]"] {
            let yaml = format!("gateway_fallback: {invalid}");
            assert!(serde_yaml_ng::from_str::<DhcpDnsServersConfig>(&yaml).is_err());
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Reply {
        Positive,
        Negative,
        Empty,
        Error,
    }

    #[derive(Debug)]
    struct RecordingUpstream {
        info: ConnectionInfo,
        reply: Reply,
        calls: Arc<std::sync::Mutex<Vec<IpAddr>>>,
    }

    #[async_trait]
    impl Upstream for RecordingUpstream {
        async fn inner_query(&self, request: Message, _: QueryDeadline) -> Result<Message> {
            let ip = self.info.remote_ip.unwrap();
            self.calls.lock().unwrap().push(ip);
            use crate::proto::Rcode;
            match self.reply {
                Reply::Positive => Ok(request
                    .address_response(request.first_question().unwrap(), 60, &[ip])
                    .unwrap()),
                Reply::Negative => Ok(request.response(Rcode::NXDomain)),
                Reply::Empty => Ok(request.response(Rcode::NoError)),
                Reply::Error => Err(DnsError::plugin("test DNS transport failure")),
            }
        }

        fn connection_info(&self) -> &ConnectionInfo {
            &self.info
        }
    }

    #[tokio::test]
    async fn default_resolver_gateway_fallback_queries_in_two_phases() {
        crate::infra::clock::AppClock::start();
        use crate::proto::{DNSClass, Name, Question, Rcode, RecordType};

        const DNS: &str = "192.0.2.53";
        const GATEWAY: &str = "192.0.2.1";
        const GATEWAY6: &str = "fd00::1";

        let mut request = Message::new();
        request.add_question(Question::new(
            Name::from_ascii("desktop.example.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));

        use GatewayFallback::{Default as Auto, False as Off, True as Retry};
        use Reply::{Empty, Error, Negative, Positive};

        let negative = Some((Rcode::NXDomain, 0));
        let positive = Some((Rcode::NoError, 1));
        let dns_negative = Some((DNS, Negative));
        let dns_positive = Some((DNS, Positive));
        let dns_only: &[_] = &[DNS];
        let gateway_only: &[_] = &[GATEWAY];
        let both: &[_] = &[DNS, GATEWAY];

        for (mode, primary, gateway, expected_calls, expected_response) in [
            (Auto, dns_negative, Positive, dns_only, negative),
            (Auto, None, Positive, gateway_only, positive),
            (Off, dns_negative, Positive, dns_only, negative),
            (
                Off,
                Some((GATEWAY, Positive)),
                Error,
                gateway_only,
                positive,
            ),
            (Off, None, Positive, &[], None),
            (Retry, None, Positive, gateway_only, positive),
            (Retry, dns_positive, Error, dns_only, positive),
            (Retry, dns_negative, Positive, both, positive),
            (Retry, Some((DNS, Empty)), Positive, both, positive),
            (Retry, Some((DNS, Error)), Positive, both, positive),
            (Retry, dns_negative, Error, both, negative),
            (
                Retry,
                Some((GATEWAY, Negative)),
                Positive,
                gateway_only,
                negative,
            ),
        ] {
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            let snapshot = TransportGeneration::from_addresses(
                &ResolverAddresses {
                    candidates: primary.iter().map(|(ip, _)| ip.parse().unwrap()).collect(),
                    gateways: [
                        Some(GATEWAY.parse().unwrap()),
                        Some(GATEWAY6.parse().unwrap()),
                    ],
                },
                |ip| {
                    let reply = primary
                        .filter(|(address, _)| address.parse().ok() == Some(ip))
                        .map_or(gateway, |(_, reply)| reply);
                    Some(Arc::new(RecordingUpstream {
                        info: ConnectionInfo::with_addr(&SocketAddr::new(ip, 53).to_string())
                            .unwrap(),
                        reply,
                        calls: calls.clone(),
                    }))
                },
            );
            let forwarder = DhcpDnsServersForwarder::new(
                "fallback_test".into(),
                DhcpDnsServersConfig {
                    ip_stack: IpStack::Ipv4,
                    gateway_fallback: mode,
                    ..Default::default()
                },
            );
            let result = forwarder.query_default_network(&snapshot, &request).await;
            assert_eq!(
                result
                    .ok()
                    .map(|message| (message.rcode(), message.answers().len())),
                expected_response,
                "{mode:?} {primary:?} {gateway:?}",
            );
            assert_eq!(*calls.lock().unwrap(), parse(expected_calls));
        }
    }

    #[test]
    fn default_resolver_dual_uses_only_discovered_resolvers_when_present() {
        let mixed = generation(
            &["192.0.2.53", "fd00::53"],
            [Some("192.0.2.1"), Some("fd00::1")],
        );
        assert_eq!(
            ips(&mixed, IpStack::Dual),
            parse(&["192.0.2.53", "fd00::53"])
        );
        assert_eq!(ips(&mixed, IpStack::Ipv4), parse(&["192.0.2.53"]));
        assert_eq!(ips(&mixed, IpStack::Ipv6), parse(&["fd00::53"]));
        assert!(Arc::ptr_eq(&mixed.dual[0], &mixed.ipv4[0]));
    }

    #[test]
    fn default_resolver_gateway_never_mixes_with_ipv6_in_dual_mode() {
        let v6 = generation(&["fd00::53"], [Some("192.0.2.1"), Some("fd00::1")]);
        assert_eq!(ips(&v6, IpStack::Dual), parse(&["fd00::53"]));
        assert_eq!(ips(&v6, IpStack::Ipv4), parse(&["192.0.2.1"]));
        assert_eq!(ips(&v6, IpStack::Ipv6), parse(&["fd00::53"]));
        let gateway = generation(&[], [Some("192.0.2.1"), Some("fd00::1")]);
        assert_eq!(
            ips(&gateway, IpStack::Dual),
            parse(&["192.0.2.1", "fd00::1"])
        );
        assert_eq!(ips(&gateway, IpStack::Ipv6), parse(&["fd00::1"]));
        let v4 = generation(&["192.0.2.53"], [None, Some("fd00::1")]);
        assert_eq!(ips(&v4, IpStack::Dual), parse(&["192.0.2.53"]));
        assert_eq!(ips(&v4, IpStack::Ipv6), parse(&["fd00::1"]));
        let none = generation(&[], [None, None]);
        assert!(ips(&none, IpStack::Dual).is_empty());
    }
}
