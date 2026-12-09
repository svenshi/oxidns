// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! `bgp_route` executor: DNS answers to GoBGP host routes.
//!
//! Domain selection stays with the existing matchers, so this plugin never
//! needs a domain list of its own: whatever the sequence branch resolves is
//! what gets injected. When `domain_set` names a domain provider, retention is
//! also tied to membership: a domain removed from that set stops holding routes
//! instead of ageing them out over its remaining lease.
//!
//! ```yaml
//! - tag: bgp_example
//!   type: bgp_route
//!   args:
//!     address: "127.0.0.1:50051"
//!     community: "64512:100"     # optional
//!     domain_set: "corp_domains" # optional; drop routes when a domain leaves
//!     nexthop4: "192.0.2.254"    # required to inject IPv4
//!     nexthop6: "2001:db8::1"    # required to inject IPv6
//!     ttl:
//!       fixed: 2592000
//!     snapshot: "snapshot/bgp-example.txt"
//! ```

mod config;
mod lease;
mod manager;
mod snapshot;

#[cfg(test)]
mod live;

use std::fmt;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, oneshot};

use self::config::BgpRouteConfig;
use self::manager::{Command, RouteManager};
use crate::config::types::PluginConfig;
use crate::core::context::DnsContext;
use crate::infra::error::{DnsError, Result};
use crate::plugin::dependency::DependencySpec;
use crate::plugin::executor::gobgp::client::GobgpClient;
use crate::plugin::executor::gobgp::{community, observe};
use crate::plugin::executor::{ExecStep, Executor, ExecutorNext};
use crate::plugin::provider::Provider;
use crate::plugin::{Plugin, PluginFactory, UninitializedPlugin};
use crate::{continue_next, plugin_factory};

/// Render an optional community for logs.
fn describe_community(value: Option<u32>) -> String {
    value
        .map(community::format)
        .unwrap_or_else(|| "-".to_string())
}

struct BgpRouteExecutor {
    tag: String,
    config: Arc<BgpRouteConfig>,
    sender: Option<mpsc::Sender<Command>>,
    manager: Mutex<Option<RouteManager>>,
}

impl fmt::Debug for BgpRouteExecutor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BgpRouteExecutor")
            .field("tag", &self.tag)
            .field("address", &self.config.address)
            .field("identifier", &self.config.identifier)
            .finish()
    }
}

impl BgpRouteExecutor {
    /// Resolve the optional domain provider that gates lease retention.
    fn resolve_domain_set(
        &self,
        context: &crate::plugin::PluginInitContext<'_>,
    ) -> Result<Option<Arc<dyn Provider>>> {
        let Some(tag) = self.config.domain_set.as_deref() else {
            return Ok(None);
        };
        let provider = context.provider("args.domain_set", tag)?;
        if !provider.supports_domain_matching() {
            return Err(DnsError::plugin(format!(
                "bgp_route '{}' field 'args.domain_set' expects a provider that supports domain matching, but '{}' does not",
                self.tag, tag
            )));
        }
        Ok(Some(provider))
    }
}

#[async_trait]
impl Plugin for BgpRouteExecutor {
    fn tag(&self) -> &str {
        &self.tag
    }

    async fn init(&mut self, context: &crate::plugin::PluginInitContext<'_>) -> Result<()> {
        if self.sender.is_some() {
            return Ok(());
        }

        let domain_set = self.resolve_domain_set(context)?;
        let client = GobgpClient::connect(
            &self.config.address,
            self.config.connect_timeout,
            self.config.request_timeout,
        )
        .await?;

        let manager =
            RouteManager::start(self.tag.clone(), (*self.config).clone(), client, domain_set);
        let sender = manager.sender();
        if let Ok(mut slot) = self.manager.lock() {
            *slot = Some(manager);
        }
        self.sender = Some(sender);

        tracing::info!(
            plugin = %self.tag,
            address = %self.config.address,
            identifier = self.config.identifier,
            community = %describe_community(self.config.community),
            domain_set = ?self.config.domain_set,
            async_mode = self.config.async_mode,
            "bgp_route started"
        );
        Ok(())
    }

    async fn destroy(&self) -> Result<()> {
        let manager = self.manager.lock().ok().and_then(|mut slot| slot.take());
        if let Some(manager) = manager {
            manager.shutdown().await;
        }
        Ok(())
    }
}

#[async_trait]
impl Executor for BgpRouteExecutor {
    fn with_next(&self) -> bool {
        true
    }

    async fn execute(&self, context: &mut DnsContext) -> Result<ExecStep> {
        self.execute_with_next(context, None).await
    }

    async fn execute_with_next(
        &self,
        context: &mut DnsContext,
        next: Option<ExecutorNext>,
    ) -> Result<ExecStep> {
        // Run the rest of the branch first so the answer section is complete.
        let step = continue_next!(next, context)?;

        let Some(sender) = self.sender.as_ref() else {
            return Ok(step);
        };
        let Some(observation) = observe::extract(context) else {
            return Ok(step);
        };

        if self.config.async_mode {
            match sender.try_send(Command::Observe {
                observation,
                reply: None,
            }) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    tracing::debug!(
                        plugin = %self.tag,
                        "bgp_route observe queue full, observation dropped"
                    );
                }
                Err(TrySendError::Closed(_)) => {
                    tracing::warn!(
                        plugin = %self.tag,
                        "bgp_route manager stopped, observation dropped"
                    );
                }
            }
            return Ok(step);
        }

        let (reply, wait) = oneshot::channel();
        if sender
            .send(Command::Observe {
                observation,
                reply: Some(reply),
            })
            .await
            .is_err()
        {
            return Ok(step);
        }
        // A slow gobgpd must never fail the DNS answer; the observation is
        // already queued and will be applied even if we stop waiting.
        let _ = tokio::time::timeout(self.config.wait_timeout, wait).await;
        Ok(step)
    }
}

#[derive(Debug, Clone)]
#[plugin_factory("bgp_route")]
pub struct BgpRouteFactory;

impl PluginFactory for BgpRouteFactory {
    fn get_dependency_specs(&self, plugin_config: &PluginConfig) -> Vec<DependencySpec> {
        config::domain_set_tag(plugin_config)
            .map(|tag| vec![DependencySpec::provider("args.domain_set", tag)])
            .unwrap_or_default()
    }

    fn create(
        &self,
        plugin_config: &PluginConfig,
        _init_context: &crate::plugin::PluginInitContext<'_>,
    ) -> Result<UninitializedPlugin> {
        let config = config::parse(plugin_config)?;
        tracing::info!(
            plugin = %plugin_config.tag,
            address = %config.address,
            identifier = config.identifier,
            community = %describe_community(config.community),
            "bgp_route configured"
        );
        Ok(UninitializedPlugin::Executor(Box::new(BgpRouteExecutor {
            tag: plugin_config.tag.clone(),
            config: Arc::new(config),
            sender: None,
            manager: Mutex::new(None),
        })))
    }
}
