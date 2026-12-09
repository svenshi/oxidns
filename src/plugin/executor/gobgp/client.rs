// SPDX-FileCopyrightText: 2026 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

//! GoBGP gRPC transport.
//!
//! The generated GoBGP client is replaced by a hand-written
//! `tonic::client::Grpc` dispatcher so OxiDNS does not need `protoc` at build
//! time. Only `AddPath`, `DeletePath` and `ListPath` are exposed.

use std::time::Duration;

#[cfg(test)]
use prost::Message;
use tonic::client::Grpc;
use tonic::transport::{Channel, Endpoint};
use tonic_prost::ProstCodec;

#[cfg(test)]
use super::proto::{AddPathRequest, AddPathResponse, DeletePathRequest, DeletePathResponse};
use super::proto::{
    AddPathStreamRequest, AddPathStreamResponse, Destination, Family, ListPathRequest,
    ListPathResponse, Path, TableType,
};
use crate::infra::error::{DnsError, Result};

#[cfg(test)]
const ADD_PATH: &str = "/api.GoBgpService/AddPath";
const ADD_PATH_STREAM: &str = "/api.GoBgpService/AddPathStream";
#[cfg(test)]
const DELETE_PATH: &str = "/api.GoBgpService/DeletePath";
const LIST_PATH: &str = "/api.GoBgpService/ListPath";

/// Cap on paths per streamed message, keeping each unary payload well under the
/// gRPC default frame limit.
const BATCH_CHUNK: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct GobgpClient {
    channel: Channel,
    request_timeout: Duration,
}

impl GobgpClient {
    pub(crate) async fn connect(
        address: &str,
        connect_timeout: Duration,
        request_timeout: Duration,
    ) -> Result<Self> {
        let endpoint = Endpoint::from_shared(format!("http://{address}"))
            .map_err(|e| DnsError::config(format!("invalid gobgp address `{address}`: {e}")))?
            .connect_timeout(connect_timeout)
            .timeout(request_timeout);
        let channel = endpoint
            .connect()
            .await
            .map_err(|e| DnsError::plugin(format!("failed to connect gobgp `{address}`: {e}")))?;
        Ok(Self {
            channel,
            request_timeout,
        })
    }

    /// Single-path unary call used only by the live diagnostics, which need the
    /// GoBGP-assigned UUID that the batch stream does not return.
    #[cfg(test)]
    async fn unary<M1, M2>(&self, path: &'static str, request: M1) -> Result<M2>
    where
        M1: Message + Default + Send + Sync + 'static,
        M2: Message + Default + Send + Sync + 'static,
    {
        let mut grpc = Grpc::new(self.channel.clone());
        grpc.ready()
            .await
            .map_err(|e| DnsError::plugin(format!("gobgp channel not ready: {e}")))?;
        let codec = ProstCodec::<M1, M2>::new();
        let uri = http::uri::PathAndQuery::from_static(path);
        let call = grpc.unary(tonic::Request::new(request), uri, codec);
        match tokio::time::timeout(self.request_timeout, call).await {
            Ok(Ok(response)) => Ok(response.into_inner()),
            Ok(Err(status)) => Err(DnsError::plugin(format!("gobgp {path} failed: {status}"))),
            Err(_) => Err(DnsError::plugin(format!("gobgp {path} timed out"))),
        }
    }

    /// Install a batch of paths over a single client-streaming RPC.
    ///
    /// Paths with `is_withdraw` set are withdrawals, so a reconcile pass can
    /// send additions and removals through the same stream.
    pub(crate) async fn apply_paths(&self, paths: Vec<Path>) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }

        let mut grpc = Grpc::new(self.channel.clone());
        grpc.ready()
            .await
            .map_err(|e| DnsError::plugin(format!("gobgp channel not ready: {e}")))?;

        let requests: Vec<AddPathStreamRequest> = paths
            .chunks(BATCH_CHUNK)
            .map(|chunk| AddPathStreamRequest {
                table_type: TableType::Global as i32,
                vrf_id: String::new(),
                paths: chunk.to_vec(),
            })
            .collect();
        let stream = tokio_stream::iter(requests);
        let codec = ProstCodec::<AddPathStreamRequest, AddPathStreamResponse>::new();
        let uri = http::uri::PathAndQuery::from_static(ADD_PATH_STREAM);
        let call = grpc.client_streaming(tonic::Request::new(stream), uri, codec);
        match tokio::time::timeout(self.request_timeout, call).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(status)) => Err(DnsError::plugin(format!(
                "gobgp {ADD_PATH_STREAM} failed: {status}"
            ))),
            Err(_) => Err(DnsError::plugin(format!(
                "gobgp {ADD_PATH_STREAM} timed out"
            ))),
        }
    }

    /// Install a path and return the GoBGP-assigned UUID.
    ///
    /// Diagnostics only: production code uses [`Self::apply_paths`], whose
    /// streamed response carries no UUID.
    #[cfg(test)]
    pub(crate) async fn add_path(&self, path: Path) -> Result<Vec<u8>> {
        let request = AddPathRequest {
            table_type: TableType::Global as i32,
            vrf_id: String::new(),
            path: Some(path),
        };
        let response: AddPathResponse = self.unary(ADD_PATH, request).await?;
        Ok(response.uuid)
    }

    /// Delete a single path.
    ///
    /// Diagnostics only; production withdrawals go through
    /// [`Self::apply_paths`] with `is_withdraw` set.
    #[cfg(test)]
    pub(crate) async fn delete_path(&self, family: Family, path: Path) -> Result<()> {
        let request = DeletePathRequest {
            table_type: TableType::Global as i32,
            vrf_id: String::new(),
            family: Some(family),
            path: Some(path),
            uuid: Vec::new(),
        };
        let _: DeletePathResponse = self.unary(DELETE_PATH, request).await?;
        Ok(())
    }

    /// List every destination in the global table for one family.
    pub(crate) async fn list_paths(&self, family: Family) -> Result<Vec<Destination>> {
        let request = ListPathRequest {
            table_type: TableType::Global as i32,
            name: String::new(),
            family: Some(family),
        };
        let mut grpc = Grpc::new(self.channel.clone());
        grpc.ready()
            .await
            .map_err(|e| DnsError::plugin(format!("gobgp channel not ready: {e}")))?;
        let codec = ProstCodec::<ListPathRequest, ListPathResponse>::new();
        let uri = http::uri::PathAndQuery::from_static(LIST_PATH);
        let response = match tokio::time::timeout(
            self.request_timeout,
            grpc.server_streaming(tonic::Request::new(request), uri, codec),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(status)) => {
                return Err(DnsError::plugin(format!(
                    "gobgp {LIST_PATH} failed: {status}"
                )));
            }
            Err(_) => return Err(DnsError::plugin(format!("gobgp {LIST_PATH} timed out"))),
        };

        let mut stream = response.into_inner();
        let mut out = Vec::new();
        loop {
            match stream.message().await {
                Ok(Some(ListPathResponse {
                    destination: Some(destination),
                })) => out.push(destination),
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(status) => {
                    return Err(DnsError::plugin(format!(
                        "gobgp {LIST_PATH} stream failed: {status}"
                    )));
                }
            }
        }
        Ok(out)
    }
}
