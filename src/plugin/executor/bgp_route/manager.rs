// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! Background state machine owning every route this plugin injects.
//!
//! One task per instance serialises all RIB mutations; the DNS hot path only
//! hands over observations through a bounded channel.

use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::config::BgpRouteConfig;
use super::lease::LeaseTable;
use super::snapshot;
use crate::plugin::executor::gobgp::client::GobgpClient;
use crate::plugin::executor::gobgp::observe::Observation;
use crate::plugin::executor::gobgp::path::{host_route, withdraw};
use crate::plugin::executor::gobgp::proto::{Family, Path};
use crate::plugin::executor::gobgp::rib;

const EXPIRE_TICK: Duration = Duration::from_secs(1);
const MIN_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
/// Upper bound for cleanup on shutdown, including any in-flight gRPC call.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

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
    pub(super) fn start(tag: String, config: BgpRouteConfig, client: GobgpClient) -> Self {
        let (tx, rx) = mpsc::channel(config.queue_capacity.max(1));
        let manager = Manager {
            tag,
            config,
            client,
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
    leases: LeaseTable,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

impl Manager {
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        self.restore().await;
        self.reconcile().await;

        let mut expire_tick = tokio::time::interval(EXPIRE_TICK);
        expire_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reconcile_tick =
            tokio::time::interval(self.config.reconcile_interval.max(MIN_RECONCILE_INTERVAL));
        reconcile_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // The first tick of both intervals fires immediately; the startup pass
        // above already covered it.
        expire_tick.tick().await;
        reconcile_tick.tick().await;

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
