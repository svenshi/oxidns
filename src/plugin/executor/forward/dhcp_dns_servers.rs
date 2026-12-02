// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};

use arc_swap::ArcSwapOption;
use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::Notify;
use tokio::task::JoinSet;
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
use crate::infra::network::default_resolver::{DefaultResolver, ResolverAddresses};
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
        for (index, gateway) in addresses.gateways.into_iter().enumerate() {
            if let Some(gateway) = gateway
                && let Some(upstream) = generation
                    .discovered(if index == 0 {
                        IpStack::Ipv4
                    } else {
                        IpStack::Ipv6
                    })
                    .iter()
                    .find(|upstream| upstream.connection_info().remote_ip == Some(gateway))
                    .cloned()
                    .or_else(|| build(gateway))
            {
                generation.gateways.push(upstream);
            }
            if index == 0 {
                generation.gateway_split = generation.gateways.len();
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

#[derive(Debug, Default)]
struct TransportState {
    snapshot: ArcSwapOption<TransportGeneration>,
    ready: Notify,
}

impl TransportState {
    async fn wait_ready(&self) -> Arc<TransportGeneration> {
        loop {
            let ready = self.ready.notified();
            if let Some(snapshot) = self.snapshot.load_full() {
                return snapshot;
            }
            ready.await;
        }
    }

    fn publish(&self, next: TransportGeneration) {
        if let Some(previous) = self.snapshot.swap(Some(Arc::new(next))) {
            previous.invalidated.cancel();
        }
        self.ready.notify_waiters();
    }

    async fn run(self: Arc<Self>) {
        if let Err(error) = self.watch().await {
            warn!(%error, "Default resolver network notifications stopped; clearing cache");
            self.publish(TransportGeneration::default());
        }
    }

    async fn watch(&self) -> std::io::Result<()> {
        let mut resolver = DefaultResolver::new()?;
        loop {
            self.publish(TransportGeneration::build(resolver.refresh().await?));
            resolver.changed().await?;
            // Clear and cancel the prior generation even if the same IPs
            // are reachable again after this network transition.
            if let Some(previous) = self.snapshot.swap(None) {
                previous.invalidated.cancel();
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct DefaultResolverTransports {
    state: Arc<TransportState>,
    worker: OnceLock<AbortOnDropHandle<()>>,
}

impl DefaultResolverTransports {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(TransportState::default()),
            worker: OnceLock::new(),
        }
    }

    async fn get(&self) -> Arc<TransportGeneration> {
        if let Some(snapshot) = self.state.snapshot.load_full() {
            return snapshot;
        }
        self.worker
            .get_or_init(|| AbortOnDropHandle::new(tokio::spawn(self.state.clone().run())));
        self.state.wait_ready().await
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
    transports: Option<Arc<DefaultResolverTransports>>,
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
            transports: None,
        }
    }
}

#[async_trait]
impl Plugin for DhcpDnsServersForwarder {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, context: &PluginInitContext<'_>) -> Result<()> {
        register_metric_source(self.metrics.clone())?;
        self.transports = Some(context.default_resolver_transports());
        Ok(())
    }

    async fn destroy(&self) -> Result<()> {
        unregister_metric_source(&self.tag);
        Ok(())
    }
}

#[async_trait]
impl Executor for DhcpDnsServersForwarder {
    async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
        let start = self.metrics.record_query_start();
        let transports = self
            .transports
            .as_ref()
            .ok_or_else(|| DnsError::plugin("dhcp_dns_servers was not initialized"))?;
        let snapshot = transports.get().await;
        let result = tokio::select! {
            biased;
            _ = snapshot.invalidated.cancelled() => Err(DnsError::plugin("default network changed during DNS query")),
            result = self.query_default_network(&snapshot, &context.request) => result,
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

        for (mode, primary, gateway, expected_calls, expected_response) in [
            (
                GatewayFallback::Default,
                Some((DNS, Reply::Negative)),
                Reply::Positive,
                &[DNS][..],
                Some((Rcode::NXDomain, 0)),
            ),
            (
                GatewayFallback::Default,
                None,
                Reply::Positive,
                &[GATEWAY],
                Some((Rcode::NoError, 1)),
            ),
            (
                GatewayFallback::False,
                Some((DNS, Reply::Negative)),
                Reply::Positive,
                &[DNS],
                Some((Rcode::NXDomain, 0)),
            ),
            (
                GatewayFallback::False,
                Some((GATEWAY, Reply::Positive)),
                Reply::Error,
                &[GATEWAY],
                Some((Rcode::NoError, 1)),
            ),
            (GatewayFallback::False, None, Reply::Positive, &[], None),
            (
                GatewayFallback::True,
                None,
                Reply::Positive,
                &[GATEWAY],
                Some((Rcode::NoError, 1)),
            ),
            (
                GatewayFallback::True,
                Some((DNS, Reply::Positive)),
                Reply::Error,
                &[DNS],
                Some((Rcode::NoError, 1)),
            ),
            (
                GatewayFallback::True,
                Some((DNS, Reply::Negative)),
                Reply::Positive,
                &[DNS, GATEWAY],
                Some((Rcode::NoError, 1)),
            ),
            (
                GatewayFallback::True,
                Some((DNS, Reply::Empty)),
                Reply::Positive,
                &[DNS, GATEWAY],
                Some((Rcode::NoError, 1)),
            ),
            (
                GatewayFallback::True,
                Some((DNS, Reply::Error)),
                Reply::Positive,
                &[DNS, GATEWAY],
                Some((Rcode::NoError, 1)),
            ),
            (
                GatewayFallback::True,
                Some((DNS, Reply::Negative)),
                Reply::Error,
                &[DNS, GATEWAY],
                Some((Rcode::NXDomain, 0)),
            ),
            (
                GatewayFallback::True,
                Some((GATEWAY, Reply::Negative)),
                Reply::Positive,
                &[GATEWAY],
                Some((Rcode::NXDomain, 0)),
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
