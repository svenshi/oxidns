// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Background state machine owning every route this plugin injects.
//!
//! One task per instance serialises all RIB mutations; the DNS hot path only
//! hands over observations through a bounded channel.

use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::config::BgpRouteConfig;
use super::lease::LeaseTable;
use super::snapshot;
use crate::plugin::executor::gobgp::client::GobgpClient;
use crate::plugin::executor::gobgp::observe::Observation;
use crate::plugin::executor::gobgp::path::{host_route, withdraw};
use crate::plugin::executor::gobgp::proto::{Family, Path};
use crate::plugin::executor::gobgp::rib;
use crate::plugin::provider::Provider;
use crate::proto::Name;

const EXPIRE_TICK: Duration = Duration::from_secs(1);
const MIN_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
/// Upper bound for cleanup on shutdown, including any in-flight gRPC call.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// Floor for the polled membership sweep; change notifications also trigger it.
const MIN_DOMAIN_PRUNE_INTERVAL: Duration = Duration::from_secs(1);

/// Messages accepted by the manager task.
pub(super) enum Command {
    Observe {
        observation: Observation,
        reply: Option<oneshot::Sender<()>>,
    },
    /// Stop the loop and run cleanup. Sent explicitly because the executor
    /// keeps its own sender clone alive, so dropping one clone never closes the
    /// channel and the task would never observe `recv() == None`.
    Shutdown,
}

/// Handle used by the executor.
pub(super) struct RouteManager {
    tx: mpsc::Sender<Command>,
    task: JoinHandle<()>,
}

impl RouteManager {
    pub(super) fn start(
        tag: String,
        config: BgpRouteConfig,
        client: GobgpClient,
        domain_set: Option<Arc<dyn Provider>>,
    ) -> Self {
        let change = domain_set
            .as_ref()
            .and_then(|provider| provider.change_receiver());
        let (tx, rx) = mpsc::channel(config.queue_capacity.max(1));
        let manager = Manager {
            tag,
            config,
            client,
            domain_set,
            change,
            leases: LeaseTable::new(),
        };
        let task = tokio::spawn(async move { manager.run(rx).await });
        Self { tx, task }
    }

    pub(super) fn sender(&self) -> mpsc::Sender<Command> {
        self.tx.clone()
    }

    /// Stop accepting work, then wait for cleanup to finish.
    ///
    /// Bounded so a stuck gRPC call can never hold the whole shutdown path: the
    /// plugin destroy is serialised with every other plugin.
    pub(super) async fn shutdown(self) {
        let RouteManager { tx, task } = self;
        let _ = tx.send(Command::Shutdown).await;
        drop(tx);
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, task).await.is_err() {
            tracing::warn!("bgp_route manager shutdown timed out");
        }
    }
}

struct Manager {
    tag: String,
    config: BgpRouteConfig,
    client: GobgpClient,
    /// Optional domain provider gating lease retention.
    domain_set: Option<Arc<dyn Provider>>,
    /// Provider change signal that triggers an immediate sweep.
    change: Option<watch::Receiver<u64>>,
    leases: LeaseTable,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Wait for the next provider change, or forever when none is available.
async fn wait_for_provider_change(change: &mut Option<watch::Receiver<u64>>) {
    match change {
        Some(receiver) => {
            if receiver.changed().await.is_err() {
                // The provider is being torn down; stop watching so this arm
                // cannot spin on a closed channel.
                *change = None;
            }
        }
        None => std::future::pending::<()>().await,
    }
}

impl Manager {
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        let mut change = self.change.take();
        self.restore().await;
        // Retire restored leases whose domains already left the set before the
        // reconcile pass can re-announce them.
        self.prune_removed_domains().await;
        self.reconcile().await;

        let mut expire_tick = tokio::time::interval(EXPIRE_TICK);
        expire_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reconcile_tick =
            tokio::time::interval(self.config.reconcile_interval.max(MIN_RECONCILE_INTERVAL));
        reconcile_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut prune_tick = tokio::time::interval(
            self.config
                .domain_prune_interval
                .max(MIN_DOMAIN_PRUNE_INTERVAL),
        );
        prune_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick of each interval fires immediately; the startup pass
        // above already covered it.
        expire_tick.tick().await;
        reconcile_tick.tick().await;
        prune_tick.tick().await;

        loop {
            tokio::select! {
                command = rx.recv() => {
                    let Some(command) = command else { break };
                    match command {
                        Command::Observe { observation, reply } => {
                            self.apply(observation).await;
                            if let Some(reply) = reply {
                                let _ = reply.send(());
                            }
                        }
                        Command::Shutdown => break,
                    }
                }
                _ = expire_tick.tick() => self.expire().await,
                _ = reconcile_tick.tick() => self.reconcile().await,
                _ = prune_tick.tick() => self.prune_removed_domains().await,
                _ = wait_for_provider_change(&mut change) => self.prune_removed_domains().await,
            }
        }

        self.cleanup().await;
    }

    /// Rebuild the lease table from the snapshot and configured persistent
    /// routes, so a restart re-injects what was known before.
    async fn restore(&mut self) {
        if let Some(path) = self.config.snapshot.clone() {
            let entries = snapshot::load(&path);
            if !entries.is_empty() {
                tracing::info!(
                    plugin = %self.tag,
                    count = entries.len(),
                    path = %path,
                    "bgp_route restored snapshot"
                );
            }
            for entry in entries {
                if self.config.next_hop(entry.address).is_none() {
                    continue;
                }
                self.leases
                    .seed(entry.address, entry.expires_at, entry.domains);
            }
        }
        for address in self.config.persistent.clone() {
            self.leases.seed_persistent(address);
        }
    }

    async fn apply(&mut self, observation: Observation) {
        let observation = self.restrict_to_tracked(observation);
        let outcome = self.leases.apply(&observation, self.config.ttl, now_secs());

        // One streamed RPC for the whole batch instead of a round trip per
        // address: a single answer can carry a dozen records.
        let mut batch = Vec::with_capacity(outcome.add.len());
        for address in outcome.add {
            if let Some(path) = self.host_route(address) {
                batch.push(path);
            }
        }
        if let Err(e) = self.client.apply_paths(batch).await {
            tracing::warn!(plugin = %self.tag, error = %e, "bgp_route apply failed");
        }
        self.persist();
    }

    /// Build a host route, or `None` when this family has no next hop.
    fn host_route(&self, address: IpAddr) -> Option<Path> {
        let next_hop = self.config.next_hop(address)?;
        Some(host_route(
            address,
            next_hop,
            self.config.community,
            self.config.identifier,
        ))
    }

    /// Drop addresses of a family this instance cannot announce.
    ///
    /// A family without a configured next hop can never be injected, so
    /// tracking it would keep every reconcile pass reporting phantom `missing`
    /// entries.
    fn restrict_to_tracked(&self, mut observation: Observation) -> Observation {
        observation
            .addrs
            .retain(|observed| self.config.next_hop(observed.addr).is_some());
        observation
    }

    async fn expire(&mut self) {
        let expired = self.leases.expire(now_secs());
        if expired.is_empty() {
            return;
        }
        tracing::debug!(plugin = %self.tag, count = expired.len(), "bgp_route leases expired");
        let batch: Vec<Path> = expired
            .into_iter()
            .map(|address| withdraw(address, self.config.identifier))
            .collect();
        if let Err(e) = self.client.apply_paths(batch).await {
            tracing::warn!(plugin = %self.tag, error = %e, "bgp_route expire withdraw failed");
        }
        self.persist();
    }

    /// Withdraw leases whose reporting domains all left the associated set.
    ///
    /// This is the only path that retires a route before its TTL: a domain that
    /// was removed from the set can no longer justify the retention window, so
    /// every address it solely supported is withdrawn at the next sweep.
    async fn prune_removed_domains(&mut self) {
        let Some(provider) = self.domain_set.as_ref() else {
            return;
        };
        let dropped = self.leases.prune_domains(|domain| {
            Name::from_ascii(domain).is_ok_and(|name| provider.contains_name(&name))
        });
        if dropped.is_empty() {
            return;
        }
        tracing::info!(
            plugin = %self.tag,
            count = dropped.len(),
            "bgp_route withdrawing routes for domains removed from domain_set"
        );
        let batch: Vec<Path> = dropped
            .into_iter()
            .map(|address| withdraw(address, self.config.identifier))
            .collect();
        if let Err(e) = self.client.apply_paths(batch).await {
            tracing::warn!(plugin = %self.tag, error = %e, "bgp_route domain prune withdraw failed");
        }
        self.persist();
    }

    /// Align the RIB with the lease table for both families.
    async fn reconcile(&mut self) {
        for want_v4 in [true, false] {
            let configured = if want_v4 {
                self.config.nexthop4.is_some()
            } else {
                self.config.nexthop6.is_some()
            };
            if !configured {
                continue;
            }
            let family = if want_v4 {
                Family::ipv4_unicast()
            } else {
                Family::ipv6_unicast()
            };
            let actual = match self.client.list_paths(family).await {
                Ok(destinations) => destinations,
                Err(e) => {
                    tracing::warn!(plugin = %self.tag, error = %e, "bgp_route reconcile list failed");
                    continue;
                }
            };
            let desired: BTreeSet<IpAddr> = self
                .leases
                .desired()
                .into_iter()
                .filter(|address| address.is_ipv4() == want_v4)
                .collect();
            let recognized: HashSet<u32> = self.config.recognized.iter().copied().collect();
            let plan = rib::plan(&desired, &actual, self.config.identifier, &recognized);
            if plan.is_empty() {
                continue;
            }
            tracing::info!(
                plugin = %self.tag,
                ipv4 = want_v4,
                missing = plan.missing.len(),
                orphans = plan.orphans.len(),
                foreign = plan.foreign.len(),
                "bgp_route reconcile repairing"
            );
            // Withdrawals first (foreign writers, then our stale paths), so the
            // following adds are not overwritten by an evicted path.
            let mut batch =
                Vec::with_capacity(plan.foreign.len() + plan.orphans.len() + plan.missing.len());
            for (address, identifier) in plan.foreign {
                batch.push(withdraw(address, identifier));
            }
            for address in plan.orphans {
                batch.push(withdraw(address, self.config.identifier));
            }
            for address in plan.missing {
                if let Some(path) = self.host_route(address) {
                    batch.push(path);
                }
            }
            if let Err(e) = self.client.apply_paths(batch).await {
                tracing::warn!(plugin = %self.tag, error = %e, "bgp_route reconcile repair failed");
            }
        }
    }

    fn persist(&self) {
        let Some(path) = self.config.snapshot.as_deref() else {
            return;
        };
        if let Err(e) = snapshot::save(path, &self.leases.snapshot()) {
            tracing::warn!(plugin = %self.tag, path = %path, error = %e, "bgp_route snapshot save failed");
        }
    }

    async fn cleanup(&mut self) {
        if self.config.cleanup_on_shutdown {
            let held = self.leases.drain();
            tracing::info!(
                plugin = %self.tag,
                count = held.len(),
                "bgp_route withdrawing routes on shutdown"
            );
            let batch: Vec<Path> = held
                .into_iter()
                .map(|address| withdraw(address, self.config.identifier))
                .collect();
            if let Err(e) = self.client.apply_paths(batch).await {
                tracing::warn!(plugin = %self.tag, error = %e, "bgp_route shutdown withdraw failed");
            }
        }
        self.persist();
    }
}
