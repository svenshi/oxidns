// SPDX-FileCopyrightText: 2025 Sven Shi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::Poll;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::net::UdpSocket;
use tokio::select;
use tokio::sync::{Notify, oneshot};
use tokio::time::timeout;
use tracing::{debug, error, trace, warn};

use super::wait_for_close;
use crate::infra::clock::AppClock;
use crate::infra::error::{DnsError, Result};
use crate::infra::network::dial::{DialTarget, SocketOptions, UdpDialOptions, connect_udp};
use crate::infra::network::transport::udp::UdpTransport;
use crate::infra::network::upstream::ConnectionInfo;
use crate::infra::network::upstream::conn::request_map::{RequestGuard, RequestMap};
use crate::infra::network::upstream::pool::{Connection, ConnectionBuilder, QueryDeadline};
use crate::proto::Message;

const UDP_RECV_BUFFER_SIZE: usize = 8_196;

/// Represents a single UDP connection used in DNS upstream queries.
/// Each connection manages its own socket and maintains a mapping
/// of request IDs to response channels for asynchronous query handling.
#[derive(Debug)]
pub struct UdpConnection {
    connection_info: Arc<ConnectionInfo>,
    /// Unique connection ID (for debugging/tracing)
    id: u16,
    /// The underlying UDP transport bound to a local address
    transport: UdpTransport,
    /// Notifier used to signal connection closure
    close_notify: Notify,
    /// Mapping between DNS query IDs and response channels
    request_map: RequestMap,
    /// Timestamp of last activity (milliseconds)
    last_used: AtomicU64,
    /// Connection closed flag (prevents use after closure and ensures
    /// idempotent close)
    closed: AtomicBool,
    /// Exponentially weighted moving average RTT in microseconds (0 = unset).
    ewma_rtt_us: AtomicU64,
}

#[cfg(test)]
const DEFAULT_REQUEST_MAP_CAPACITY: u16 = 64;

/// Adaptive UDP retry bounds and attempt budget.
const MIN_RETRY_TIMEOUT: Duration = Duration::from_millis(100);
const DEFAULT_RETRY_TIMEOUT: Duration = Duration::from_millis(150);
const MAX_RETRY_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_QUERY_ATTEMPTS: usize = 3;

/// One sent attempt of a UDP query that may still receive a reply.
struct PendingAttempt<'a> {
    guard: RequestGuard<'a>,
    rx: oneshot::Receiver<Message>,
    sent_at: Instant,
}

/// Resolve with the first reply to any pending attempt, or `None` once every
/// attempt's channel has been dropped by the listener.
async fn first_reply(
    pending: &mut [Option<PendingAttempt<'_>>; MAX_QUERY_ATTEMPTS],
) -> Option<(usize, Message)> {
    std::future::poll_fn(|cx| {
        let mut waiting = false;
        for (index, slot) in pending.iter_mut().enumerate() {
            let Some(attempt) = slot.as_mut() else {
                continue;
            };
            match Pin::new(&mut attempt.rx).poll(cx) {
                Poll::Ready(Ok(response)) => return Poll::Ready(Some((index, response))),
                // The listener dropped this attempt's sender; its id is gone.
                Poll::Ready(Err(_)) => *slot = None,
                Poll::Pending => waiting = true,
            }
        }
        if waiting {
            Poll::Pending
        } else {
            Poll::Ready(None)
        }
    })
    .await
}

#[async_trait]
impl Connection for UdpConnection {
    /// Close this UDP connection and notify all waiting tasks
    ///
    /// UDP connections are stateless, so close mainly signals the listener task
    /// to exit. This method is idempotent - multiple calls are safe and
    /// will only execute once.
    fn close(&self) {
        // Atomically set closed flag and check previous value
        if self.closed.swap(true, Ordering::SeqCst) {
            return; // Already closed, no-op
        }
        // Cancel every pending query before waking the listener so the
        // background task can observe an empty request map and drop the
        // socket immediately instead of waiting for per-query timeouts
        // to age out.
        let cleared = self.request_map.clear();
        debug!(
            conn_id = self.id,
            upstream_tag = %self.connection_info.tag.as_deref().unwrap_or("<untagged>"),
            upstream_host = %self.connection_info.server_name,
            upstream_port = self.connection_info.port,
            canceled_queries = cleared,
            "Closing UDP connection and signaling listener task"
        );
        self.close_notify.notify_waiters();
    }

    /// Send a DNS query and wait asynchronously for its response
    ///
    /// # Arguments
    /// * `request` - DNS query message to send
    ///
    /// # Returns
    /// - `Ok(DnsResponse)` if response received
    /// - `Err(DnsError)` if all attempts timeout or a network error occurs
    ///
    /// # Retry Strategy
    /// - Attempt 0: adaptive `clamp(3 * EWMA_RTT, 100ms, 1000ms)` (150ms
    ///   default)
    /// - Attempt 1: `min(2 * attempt0_timeout, 1000ms)`
    /// - Attempt 2: full remaining deadline
    ///
    /// Earlier attempts stay registered, so a late reply to any attempt
    /// completes the query instead of being discarded.
    ///
    /// Fast adaptive retries recover single and double UDP packet losses
    /// without waiting a full second on low-latency upstreams.
    async fn query(&self, request: Message, deadline: QueryDeadline) -> Result<Message> {
        if self.closed.load(Ordering::Acquire) {
            return Err(DnsError::protocol("UDP connection is closed"));
        }

        let raw_id = request.id();
        let base_retry = self.initial_retry_timeout();
        let mut pending: [Option<PendingAttempt<'_>>; MAX_QUERY_ATTEMPTS] =
            std::array::from_fn(|_| None);

        for attempt in 0..MAX_QUERY_ATTEMPTS {
            let Some(remaining) = deadline.remaining() else {
                return Err(deadline.timeout_error());
            };
            let current_timeout = match attempt {
                0 => remaining.min(base_retry),
                1 => remaining.min(base_retry.saturating_mul(2).min(MAX_RETRY_TIMEOUT)),
                _ => remaining,
            };

            let (tx, rx) = oneshot::channel();
            let guard = self.request_map.store(tx)?;
            let query_id = guard.query_id();
            if self.closed.load(Ordering::Acquire) {
                return Err(DnsError::protocol("UDP connection is closed"));
            }

            trace!(
                conn_id = self.id,
                attempt,
                query_id,
                timeout_ms = current_timeout.as_millis(),
                "Sending DNS query over UDP"
            );

            let sent_at = Instant::now();

            // Send UDP datagram via transport
            match self
                .transport
                .write_message_with_id(&request, query_id)
                .await
            {
                Ok(()) => {}
                Err(e) => {
                    error!(conn_id = self.id, err = %e, "Failed to send UDP query");
                    self.close();
                    return Err(e);
                }
            }
            pending[attempt] = Some(PendingAttempt { guard, rx, sent_at });

            // Wait for a reply to this or any earlier attempt.
            match timeout(current_timeout, first_reply(&mut pending)).await {
                Ok(Some((index, mut response))) => {
                    let Some(mut answered) = pending[index].take() else {
                        unreachable!("first_reply returns an occupied attempt");
                    };
                    answered.guard.disarm();
                    // Every attempt has its own `query_id` and `sent_at`, so
                    // the RTT sample is unambiguous even for a late reply.
                    self.record_rtt(answered.sent_at.elapsed());
                    response.set_id(raw_id);
                    trace!(
                        conn_id = self.id,
                        query_id = answered.guard.query_id(),
                        raw_id,
                        "Received UDP response"
                    );
                    return Ok(response);
                }
                Ok(None) => {
                    trace!(
                        conn_id = self.id,
                        query_id, "Listener dropped channel, retrying"
                    );
                }
                Err(_elapsed) => {
                    trace!(
                        conn_id = self.id,
                        query_id,
                        timeout_ms = current_timeout.as_millis(),
                        "UDP response timeout"
                    );
                }
            }
        }

        Err(DnsError::protocol("UDP query timed out after retries"))
    }

    /// Return the number of active queries currently tracked by this
    /// connection.
    fn using_count(&self) -> u16 {
        self.request_map.size()
    }

    /// Check if the UDP connection is available for new queries
    ///
    /// Returns false if the connection has been closed (e.g., due to send
    /// failure)
    fn available(&self) -> bool {
        !self.closed.load(Ordering::Acquire)
    }

    /// Return the timestamp (in ms) of last successful activity.
    fn last_used(&self) -> u64 {
        self.last_used.load(Ordering::Relaxed)
    }
}

impl UdpConnection {
    /// Construct a new UDP connection with the given parameters
    ///
    /// # Arguments
    /// * `conn_id` - Unique connection identifier for logging
    /// * `socket` - Pre-configured UDP socket connected to remote server
    fn new(
        conn_id: u16,
        socket: UdpSocket,
        request_map_capacity: u16,
        connection_info: Arc<ConnectionInfo>,
    ) -> UdpConnection {
        Self {
            connection_info,
            id: conn_id,
            transport: UdpTransport::new(socket),
            close_notify: Notify::new(),
            request_map: RequestMap::with_capacity(request_map_capacity),
            last_used: AtomicU64::new(AppClock::elapsed_millis()),
            closed: AtomicBool::new(false), // Initially open
            ewma_rtt_us: AtomicU64::new(0),
        }
    }

    #[inline]
    fn record_rtt(&self, elapsed: Duration) {
        let sample_us = elapsed.as_micros().clamp(1, u64::MAX as u128) as u64;
        let prev = self.ewma_rtt_us.load(Ordering::Relaxed);
        let next = if prev == 0 {
            sample_us
        } else {
            prev.saturating_mul(7)
                .saturating_add(sample_us)
                .saturating_div(8)
        };
        self.ewma_rtt_us.store(next, Ordering::Relaxed);
    }

    #[inline]
    fn initial_retry_timeout(&self) -> Duration {
        Self::retry_timeout_from_ewma_us(self.ewma_rtt_us.load(Ordering::Relaxed))
    }

    #[inline]
    fn retry_timeout_from_ewma_us(ewma_us: u64) -> Duration {
        if ewma_us == 0 {
            return DEFAULT_RETRY_TIMEOUT;
        }
        Duration::from_micros(ewma_us.saturating_mul(3)).clamp(MIN_RETRY_TIMEOUT, MAX_RETRY_TIMEOUT)
    }

    /// Asynchronously listen for DNS responses and deliver them to matching
    /// queries
    ///
    /// Continuously receives UDP datagrams and matches them to pending queries
    /// by ID. This task runs per connection until all requests complete or
    /// the connection closes.
    ///
    /// # Buffer Size
    /// Uses an 8KB buffer which is sufficient for most DNS responses.
    /// Larger responses would typically use TCP (with TC bit set).
    async fn listen_dns_response(self: Arc<Self>) {
        let mut buf = vec![0u8; UDP_RECV_BUFFER_SIZE];

        debug!(
            conn_id = self.id,
            "UDP listener task started, waiting for DNS responses"
        );

        loop {
            select! {
                biased;
                _ = wait_for_close(&self.closed, &self.close_notify) => break,
                recv = self.transport.read_message(&mut buf) => {
                    match recv {
                        Ok(msg) => {
                            let id = msg.id();
                            if let Some(sender) = self.request_map.take(id) {
                                let _ = sender.send(msg);
                                self.last_used.store(AppClock::elapsed_millis(), Ordering::Relaxed);
                                trace!(
                                    conn_id = self.id,
                                    id,
                                    "Delivered UDP response to waiting query"
                                );
                            } else {
                                trace!(
                                    conn_id = self.id,
                                    id,
                                    "No pending query or response fingerprint mismatch"
                                );
                            }
                        }
                        Err(e) => {
                            if self.closed.load(Ordering::Acquire) {
                                break;
                            }
                            warn!(conn_id = self.id, err = %e, "UDP listener error");
                            continue;
                        }
                    }
                }
            }
        }
        debug!(conn_id = self.id, "UDP listener task terminated");
    }
}

/// Builder for creating new `UdpConnection` instances.
#[derive(Debug)]
pub struct UdpConnectionBuilder {
    target: DialTarget,
    socket_options: SocketOptions,
    request_map_capacity: u16,
}

impl UdpConnectionBuilder {
    /// Initialize a new builder using upstream connection info.
    pub fn new(connection_info: &ConnectionInfo, request_map_capacity: u16) -> Self {
        Self {
            target: DialTarget::new(
                connection_info.remote_ip,
                connection_info.server_name.clone(),
                connection_info.port,
            ),
            socket_options: SocketOptions::new(
                connection_info.so_mark,
                connection_info.bind_to_device.clone(),
            ),
            request_map_capacity,
        }
    }
}

#[async_trait]
impl ConnectionBuilder<UdpConnection> for UdpConnectionBuilder {
    /// Create a new UDP connection, bind it locally, connect to remote server,
    /// and spawn a background listener task to handle responses
    ///
    /// # Returns
    /// Arc-wrapped UdpConnection with background listener task spawned
    ///
    /// # Performance
    /// - Non-blocking socket I/O
    /// - Single listener task handles all responses for this connection
    /// - Zero-copy where possible (direct socket buffer to DNS parser)
    async fn create_connection(
        &self,
        conn_id: u16,
        _deadline: QueryDeadline,
        connection_info: Arc<ConnectionInfo>,
    ) -> Result<Arc<UdpConnection>> {
        let socket = connect_udp(UdpDialOptions::new(
            self.target.clone(),
            self.socket_options.clone(),
        ))?;

        debug!(
            conn_id,
            local_addr = ?socket.local_addr(),
            remote_addr = ?socket.peer_addr(),
            "Established UDP connection to DNS server"
        );

        let connection = UdpConnection::new(
            conn_id,
            UdpSocket::from_std(socket)?,
            self.request_map_capacity,
            connection_info,
        );
        let arc = Arc::new(connection);

        // Spawn background task for listening responses
        tokio::spawn(UdpConnection::listen_dns_response(arc.clone()));

        Ok(arc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::network::upstream::ConnectionType;

    fn test_connection_info() -> Arc<ConnectionInfo> {
        Arc::new(ConnectionInfo::with_addr("udp://127.0.0.1:53").unwrap())
    }

    #[tokio::test]
    async fn test_close_stops_udp_listener_before_start_and_while_idle() {
        AppClock::start();
        for start_listener in [false, true] {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let connection = Arc::new(UdpConnection::new(1, socket, 1, test_connection_info()));
            let weak = Arc::downgrade(&connection);
            let (sender, receiver) = oneshot::channel();
            let guard = connection.request_map.store(sender).unwrap();
            let mut listener = Box::pin(connection.clone().listen_dns_response());
            if start_listener {
                assert!(futures::poll!(&mut listener).is_pending());
            }
            connection.close();
            connection.close();
            assert_eq!(connection.using_count(), 0);
            assert!(
                tokio::time::timeout(Duration::from_secs(1), receiver)
                    .await
                    .expect("close must cancel pending queries")
                    .is_err()
            );
            drop(guard);
            drop(connection);
            tokio::time::timeout(Duration::from_secs(1), listener)
                .await
                .expect("UDP listener must observe close");
            assert!(weak.upgrade().is_none(), "listener retained the connection");
        }
    }

    #[test]
    fn test_builder_new_copies_connection_info_fields() {
        let mut connection_info =
            ConnectionInfo::with_addr("udp://1.1.1.1:5300").expect("connection info should parse");
        connection_info.timeout = Duration::from_secs(7);
        connection_info.so_mark = Some(100);
        connection_info.bind_to_device = Some("en0".to_string());

        let builder = UdpConnectionBuilder::new(&connection_info, DEFAULT_REQUEST_MAP_CAPACITY);

        assert_eq!(connection_info.connection_type, ConnectionType::UDP);
        assert_eq!(builder.target.remote_ip(), connection_info.remote_ip);
        assert_eq!(builder.target.port(), 5300);
        assert_eq!(builder.request_map_capacity, DEFAULT_REQUEST_MAP_CAPACITY);
        assert_eq!(builder.target.host(), "1.1.1.1");
        assert_eq!(builder.socket_options.so_mark(), Some(100));
        assert_eq!(builder.socket_options.bind_to_device(), Some("en0"));
    }

    #[test]
    fn test_adaptive_retry_timeout_bounds() {
        assert_eq!(
            UdpConnection::retry_timeout_from_ewma_us(0),
            DEFAULT_RETRY_TIMEOUT
        );
        assert_eq!(
            UdpConnection::retry_timeout_from_ewma_us(15_000),
            MIN_RETRY_TIMEOUT
        );
        assert_eq!(
            UdpConnection::retry_timeout_from_ewma_us(80_000),
            Duration::from_millis(240)
        );
        assert_eq!(
            UdpConnection::retry_timeout_from_ewma_us(500_000),
            MAX_RETRY_TIMEOUT
        );
    }

    #[tokio::test]
    async fn test_late_reply_to_earlier_attempt_completes_query() {
        use crate::proto::{DNSClass, MessageType, Name, Question, RecordType};

        AppClock::start();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock.connect(server_addr).await.unwrap();

        let conn_info =
            Arc::new(ConnectionInfo::with_addr(&format!("udp://{server_addr}")).unwrap());
        let conn = Arc::new(UdpConnection::new(1, client_sock, 16, conn_info));
        let listener = tokio::spawn(UdpConnection::listen_dns_response(conn.clone()));

        // Answer only the first attempt, after the first retry was already
        // sent.
        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let (n, peer) = server.recv_from(&mut buf).await.unwrap();
            let first = Message::from_bytes(&buf[..n]).unwrap();
            let (_, _) = server.recv_from(&mut buf).await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut resp = Message::new();
            resp.set_id(first.id());
            resp.set_message_type(MessageType::Response);
            if let Some(q) = first.first_question() {
                resp.add_question(q.clone());
            }
            server
                .send_to(&resp.to_bytes().unwrap(), peer)
                .await
                .unwrap();
        });

        let mut query = Message::new();
        query.set_id(0x4321);
        query.add_question(Question::new(
            Name::from_ascii("late.example.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));

        let started = Instant::now();
        let resp = conn
            .query(query, QueryDeadline::new(Duration::from_secs(3)))
            .await
            .expect("late reply to the first attempt must complete the query");
        assert_eq!(resp.id(), 0x4321);
        // Default attempt windows are 150ms + 300ms; the late reply arrives at
        // roughly 250ms, well before the final attempt would be sent.
        assert!(started.elapsed() < Duration::from_millis(440));
        assert_eq!(conn.using_count(), 0, "all attempt ids must be released");

        conn.close();
        let _ = listener.await;
        let _ = server_task.await;
    }

    #[tokio::test]
    async fn test_ewma_rtt_updates_retry_timeout_and_recovers_double_drop() {
        use std::sync::atomic::AtomicUsize;

        use crate::proto::{DNSClass, MessageType, Name, Question, RecordType};

        AppClock::start();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server.local_addr().unwrap();

        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock.connect(server_addr).await.unwrap();

        let conn_info =
            Arc::new(ConnectionInfo::with_addr(&format!("udp://{server_addr}")).unwrap());
        let conn = Arc::new(UdpConnection::new(1, client_sock, 16, conn_info));
        let listener = tokio::spawn(UdpConnection::listen_dns_response(conn.clone()));

        let received = Arc::new(AtomicUsize::new(0));
        let received_srv = received.clone();
        let server_task = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            loop {
                let Ok((n, peer)) = server.recv_from(&mut buf).await else {
                    break;
                };
                let count = received_srv.fetch_add(1, Ordering::SeqCst) + 1;
                // Drop the first two datagrams to exercise attempt 0 -> 1 -> 2.
                if count <= 2 {
                    continue;
                }
                let req = Message::from_bytes(&buf[..n]).unwrap();
                let mut resp = Message::new();
                resp.set_id(req.id());
                resp.set_message_type(MessageType::Response);
                if let Some(q) = req.first_question() {
                    resp.add_question(q.clone());
                }
                let wire = resp.to_bytes().unwrap();
                let _ = server.send_to(&wire, peer).await;
                break;
            }
        });

        let mut query = Message::new();
        query.set_id(0x1234);
        query.add_question(Question::new(
            Name::from_ascii("retry.example.").unwrap(),
            RecordType::A,
            DNSClass::IN,
        ));

        let resp = conn
            .query(query, QueryDeadline::new(Duration::from_secs(2)))
            .await
            .expect("third attempt should recover from double packet drop");
        assert_eq!(resp.id(), 0x1234);
        assert_eq!(received.load(Ordering::SeqCst), 3);
        assert!(
            conn.ewma_rtt_us.load(Ordering::Relaxed) > 0,
            "successful retry attempt must still record an RTT sample"
        );
        // Local loopback RTT is sub-millisecond, so subsequent retry timeout
        // clamps down to MIN_RETRY_TIMEOUT.
        assert_eq!(conn.initial_retry_timeout(), MIN_RETRY_TIMEOUT);

        conn.close();
        let _ = listener.await;
        let _ = server_task.await;
    }
}
