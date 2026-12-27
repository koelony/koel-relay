//! Carries byte streams from devices to one service on the same computer.
//!
//! The gateway authenticates each device's key and says which one is calling. It keeps no list of
//! approved devices: the service reads the opening of every stream and decides. Until a service has
//! accepted a stream from a connection, that connection is short-lived and the first to go when
//! the gateway is full.
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use iroh::{
    EndpointAddr, EndpointId,
    endpoint::{Connection, ConnectionError, IncomingAddr, RecvStream, SendStream},
    protocol::{AcceptError, IncomingFilterOutcome, ProtocolHandler, Router},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    time::timeout,
};

use crate::{BUSY, CONNECT_TIMEOUT, DENIED, Error, Node, Path, transport_error, watch_paths};

/// Devices open one bidirectional stream at a time on this protocol.
pub const STREAM_ALPN: &[u8] = b"koel-relay/stream/1";

/// The kind of frame that introduces a device to the service: 1 byte, then a 4-byte length.
const INTRODUCTION: u8 = 1;
/// The first byte a service sends. Anything else refuses the stream and ends the connection.
const ACCEPTED: u8 = 1;
const FORWARD_TIMEOUT: Duration = Duration::from_secs(2);
const CHUNK_BYTES: usize = 16 * 1024;

/// Limits that hold whatever a device sends.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub connections: usize,
    /// A device that changes networks may need a second one for a moment. A third closes the oldest.
    pub connections_per_device: usize,
    /// How long a connection may wait before a service has accepted its first stream.
    pub unproven: Duration,
    /// How long a connection may wait between streams after that.
    pub idle: Duration,
    /// Applies to one stream, in both directions together.
    pub stream_time: Duration,
    /// What a device may send in one stream.
    pub stream_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 32,
            connections_per_device: 2,
            unproven: Duration::from_secs(10),
            idle: Duration::from_secs(60),
            stream_time: Duration::from_secs(6 * 60),
            stream_bytes: 16 * 1024 * 1024,
        }
    }
}

/// The local service that takes the streams.
#[derive(Clone)]
pub struct Service {
    /// Must be a loopback address.
    pub address: SocketAddr,
    /// Proves to the service that a connection comes from this gateway. At most 256 characters
    /// that need no escaping in JSON.
    pub token: String,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service").finish_non_exhaustive()
    }
}

/// A running gateway. Dropping it stops accepting without saying goodbye. Prefer [`Self::shutdown`].
pub struct Gateway {
    router: Router,
}

impl Gateway {
    pub async fn shutdown(self) -> Result<(), Error> {
        self.router.shutdown().await.map_err(transport_error)
    }
}

impl Node {
    /// Consume the endpoint and forward streams from any device to `service`, which decides whether
    /// to take each one. The endpoint speaks no other protocol while it does.
    pub fn serve_gateway(self, service: Service, limits: Limits) -> Result<Gateway, Error> {
        let plain = |c: char| c.is_ascii_graphic() && c != '"' && c != '\\';
        if !service.address.ip().is_loopback()
            || service.token.is_empty()
            || service.token.len() > 256
            || !service.token.chars().all(plain)
        {
            return Err(Error::InvalidTarget);
        }
        let policy = Policy {
            service,
            limits,
            open: Arc::default(),
        };
        let open = policy.open.clone();
        let router = Router::builder(self.endpoint)
            .incoming_filter(Arc::new(move |incoming| {
                // When it gets busy, make a caller prove its address before spending more on it.
                let busy =
                    open.lock().unwrap_or_else(|e| e.into_inner()).len() * 2 >= limits.connections;
                if busy
                    && matches!(incoming.remote_addr(), IncomingAddr::Ip(_))
                    && !incoming.remote_addr_validated()
                {
                    return IncomingFilterOutcome::Retry;
                }
                IncomingFilterOutcome::Accept
            }))
            .accept(STREAM_ALPN, policy)
            .spawn();
        Ok(Gateway { router })
    }

    /// Connect to a gateway. The connection carries one stream at a time and can be kept for more.
    pub async fn connect_gateway(&self, peer: EndpointAddr) -> Result<GatewayConnection, Error> {
        self.validate_target(&peer)?;
        let conn = timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, STREAM_ALPN))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(transport_error)?;
        Ok(GatewayConnection { conn })
    }
}

/// A device's connection to a gateway.
pub struct GatewayConnection {
    conn: Connection,
}

impl GatewayConnection {
    /// Start a stream. The service sees it once something has been written.
    pub async fn open(&self) -> Result<(SendStream, RecvStream), Error> {
        self.conn
            .open_bi()
            .await
            .map_err(|error| self.reason().unwrap_or_else(|| transport_error(error)))
    }

    /// Why the gateway closed the connection, if it did.
    pub fn reason(&self) -> Option<Error> {
        match self.conn.close_reason()? {
            ConnectionError::ApplicationClosed(close) if close.error_code == DENIED.into() => {
                Some(Error::Unauthorized)
            }
            ConnectionError::ApplicationClosed(close) if close.error_code == BUSY.into() => {
                Some(Error::Busy)
            }
            _ => Some(Error::SessionClosed),
        }
    }

    /// Wait until either side has closed the connection.
    pub async fn closed(&self) {
        self.conn.closed().await;
    }

    pub fn selected_path(&self) -> Option<Path> {
        crate::selected_path(&self.conn)
    }

    /// The current estimate for the selected path.
    pub fn round_trip(&self) -> Option<Duration> {
        let paths = self.conn.paths();
        Some(paths.iter().find(|path| path.is_selected())?.rtt())
    }
}

impl Drop for GatewayConnection {
    fn drop(&mut self) {
        self.conn.close(0u32.into(), b"done");
    }
}

struct Open {
    conn: Connection,
    since: Instant,
    /// A service has accepted a stream from it.
    proven: bool,
}

struct Policy {
    service: Service,
    limits: Limits,
    open: Arc<Mutex<Vec<Open>>>,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayPolicy").finish_non_exhaustive()
    }
}

impl ProtocolHandler for Policy {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if !self.admit(&conn) {
            conn.close(BUSY.into(), b"gateway busy");
            return Ok(());
        }
        watch_paths(&conn, "gateway");
        tokio::select! {
            _ = conn.closed() => {}
            _ = self.serve(&conn) => {}
        }
        self.remove(&conn);
        Ok(())
    }
}

/// How a stream went, for the connection it came on.
#[derive(PartialEq)]
enum Outcome {
    Served,
    Refused,
    /// The service isn't there. That isn't the device's fault.
    Unavailable,
}

impl Policy {
    fn open(&self) -> std::sync::MutexGuard<'_, Vec<Open>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn admit(&self, conn: &Connection) -> bool {
        let mut open = self.open();
        open.retain(|entry| entry.conn.close_reason().is_none());
        let peer = conn.remote_id();
        // Entries are in the order they came.
        let of_peer = |entry: &Open| entry.conn.remote_id() == peer;
        while open.iter().filter(|entry| of_peer(entry)).count()
            >= self.limits.connections_per_device.max(1)
        {
            let Some(oldest) = open.iter().position(of_peer) else {
                break;
            };
            open.remove(oldest)
                .conn
                .close(BUSY.into(), b"replaced by a newer connection");
        }
        if open.len() >= self.limits.connections {
            let Some(oldest) = open.iter().position(|entry| !entry.proven) else {
                return false;
            };
            open.remove(oldest).conn.close(BUSY.into(), b"gateway busy");
        }
        open.push(Open {
            conn: conn.clone(),
            since: Instant::now(),
            proven: false,
        });
        true
    }

    fn remove(&self, conn: &Connection) {
        self.open()
            .retain(|entry| entry.conn.stable_id() != conn.stable_id());
    }

    fn prove(&self, conn: &Connection) {
        if let Some(entry) = self
            .open()
            .iter_mut()
            .find(|entry| entry.conn.stable_id() == conn.stable_id())
        {
            entry.proven = true;
        }
    }

    /// How much longer a connection may wait for its next stream.
    fn patience(&self, conn: &Connection) -> Duration {
        let open = self.open();
        let entry = open
            .iter()
            .find(|entry| entry.conn.stable_id() == conn.stable_id());
        match entry {
            Some(entry) if entry.proven => self.limits.idle,
            Some(entry) => self.limits.unproven.saturating_sub(entry.since.elapsed()),
            None => Duration::ZERO,
        }
    }

    async fn serve(&self, conn: &Connection) {
        while let Ok(Ok((send, recv))) = timeout(self.patience(conn), conn.accept_bi()).await {
            let served = timeout(self.limits.stream_time, self.forward(conn, send, recv)).await;
            if served == Ok(Outcome::Refused) {
                // Let the reason reach the device before the connection goes.
                let _ = timeout(Duration::from_secs(1), conn.closed()).await;
                conn.close(DENIED.into(), b"refused");
                return;
            }
        }
        conn.close(0u32.into(), b"idle");
    }

    async fn forward(
        &self,
        conn: &Connection,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Outcome {
        let Some((mut service, writer)) = self.introduce(conn.remote_id()).await else {
            let _ = send.reset(0u32.into());
            let _ = recv.stop(0u32.into());
            return Outcome::Unavailable;
        };
        // Both directions run at once. Whichever ends first ends the other by dropping it, except
        // that a device may finish sending and still read what is left.
        let up = pump_up(&mut recv, writer, self.limits.stream_bytes);
        let down = async {
            // A stream that says nothing doesn't get a connection more time.
            let first = timeout(self.limits.unproven, service.read_u8()).await;
            let Ok(Ok(verdict)) = first else {
                return false;
            };
            if verdict == ACCEPTED {
                self.prove(conn);
                copy_down(&mut service, &mut send).await;
            } else {
                // Pass on the reason, but don't wait long for it.
                let _ = timeout(FORWARD_TIMEOUT, copy_down(&mut service, &mut send)).await;
            }
            let _ = send.finish();
            verdict == ACCEPTED
        };
        tokio::pin!(up, down);
        let accepted = tokio::select! {
            accepted = &mut down => accepted,
            finished = &mut up => {
                if !finished {
                    // The device left, or sent more than it may. Closing tells the service.
                    return Outcome::Served;
                }
                down.await
            }
        };
        if accepted {
            Outcome::Served
        } else {
            Outcome::Refused
        }
    }

    /// Open a connection to the service and name the device on it.
    async fn introduce(&self, peer: EndpointId) -> Option<(OwnedReadHalf, OwnedWriteHalf)> {
        let stream = timeout(FORWARD_TIMEOUT, TcpStream::connect(self.service.address))
            .await
            .ok()?
            .ok()?;
        stream.set_nodelay(true).ok()?;
        let (reader, mut writer) = stream.into_split();
        // An Endpoint ID prints as hexadecimal and the token was checked, so nothing needs escaping.
        let body = format!(
            r#"{{"token":"{}","endpoint":"{peer}"}}"#,
            self.service.token
        );
        let mut frame = vec![INTRODUCTION];
        frame.extend((body.len() as u32).to_be_bytes());
        frame.extend(body.as_bytes());
        timeout(FORWARD_TIMEOUT, writer.write_all(&frame))
            .await
            .ok()?
            .ok()?;
        Some((reader, writer))
    }
}

async fn copy_down(service: &mut OwnedReadHalf, send: &mut SendStream) {
    let mut chunk = vec![0; CHUNK_BYTES];
    while let Ok(size @ 1..) = service.read(&mut chunk).await {
        if send.write_all(&chunk[..size]).await.is_err() {
            return;
        }
    }
}

/// Copy what the device sends until it finishes. False when it left or went over its limit.
async fn pump_up(recv: &mut RecvStream, mut writer: OwnedWriteHalf, limit: u64) -> bool {
    let mut left = limit;
    let mut chunk = vec![0; CHUNK_BYTES];
    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(size)) => {
                let Some(rest) = left.checked_sub(size as u64) else {
                    let _ = recv.stop(0u32.into());
                    return false;
                };
                left = rest;
                if writer.write_all(&chunk[..size]).await.is_err() {
                    // The service has closed its side. Its last words are still on their way.
                    return true;
                }
            }
            Ok(None) => return writer.shutdown().await.is_ok(),
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests;
