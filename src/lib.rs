//! Authenticated, bounded request/result sessions over iroh.
pub mod gateway;
mod protocol;

use std::{
    collections::HashSet,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

use futures_util::StreamExt;
use iroh::{
    Endpoint, RelayConfig, RelayMode, TransportAddr,
    endpoint::{
        ConnectionError, PathEvent, PortmapperConfig, QuicTransportConfig, RecvStream, SendStream,
        presets,
    },
    protocol::Router,
    tls::CaTlsConfig,
};
use iroh_relay::RelayQuicConfig;
use thiserror::Error;
use tokio::{sync::Semaphore, time::timeout};

pub use iroh::endpoint::Connection;
pub use iroh::protocol::{AcceptError, ProtocolHandler};
pub use iroh::{EndpointAddr, EndpointId, RelayUrl, SecretKey};

/// Separate bootstrap protocol. The caller provides its token and approval policy.
pub const PAIRING_ALPN: &[u8] = b"koel-relay/pair/1";
pub mod short_pairing;

pub type ApprovedClients = Arc<RwLock<HashSet<EndpointId>>>;

type AdmissionRefresh =
    Box<dyn Fn(EndpointId) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

use protocol::{ALPN, Kind};

pub const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;
const MAX_SESSIONS: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Upload and wait for a result on an admitted session.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(240);
/// Allows two serialized speech jobs plus host overhead.
pub const HANDLER_TIMEOUT: Duration = Duration::from_secs(210);
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const DENIED: u32 = 1;
const BUSY: u32 = 2;
const PROTOCOL_FAILED: u32 = 3;

/// An endpoint uses one explicit transport policy for its lifetime.
#[derive(Clone, Debug)]
pub enum Transport {
    /// Direct QUIC on the supplied IP and UDP port. Use a concrete address to advertise the node.
    Lan { bind: SocketAddr },
    /// Connect through the supplied HTTPS iroh relay. Direct IP transports are disabled.
    RelayOnly { url: RelayUrl },
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("relay URL must use HTTPS with a host and without credentials, query, or fragment")]
    InvalidRelayUrl,
    #[error("peer locator does not match the endpoint's transport policy")]
    InvalidTarget,
    #[error("the host has not paired with this client")]
    Unauthorized,
    #[error("the host is at its session limit")]
    Busy,
    #[error("unexpected protocol version, frame kind, or frame length")]
    InvalidFrame,
    #[error("request exceeds {MAX_PAYLOAD_BYTES} bytes")]
    TooLarge,
    #[error("host could not process the request")]
    HandlerFailed,
    #[error("session is closed")]
    SessionClosed,
    #[error("operation timed out")]
    Timeout,
    #[error("transport failed: {0:#}")]
    Transport(#[source] anyhow::Error),
}

/// Return this from an inference adapter to send a generic failure without internal details.
#[derive(Debug, Clone, Copy, Error)]
#[error("inference handler failed")]
pub struct HandlerError;

fn transport_error(error: impl Into<anyhow::Error>) -> Error {
    Error::Transport(error.into())
}

fn check_relay_url(url: &RelayUrl) -> Result<(), Error> {
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::InvalidRelayUrl);
    }
    Ok(())
}

/// Transport tuning for a [`Node`]. The default matches [`Node::bind`].
#[derive(Clone, Copy, Debug)]
pub struct NodeOptions {
    /// Batch outgoing UDP datagrams with generic segmentation offload (GSO) where the OS supports
    /// it. Some virtualised paths, such as the Android emulator's network, lose GSO batches, so a
    /// request larger than one packet never arrives. Turning it off sends one datagram per packet.
    pub segmentation_offload: bool,
}

impl Default for NodeOptions {
    fn default() -> Self {
        Self {
            segmentation_offload: true,
        }
    }
}

/// Reusable endpoint with a caller-supplied, persistent device key.
pub struct Node {
    endpoint: Endpoint,
    transport: Transport,
    multipath: bool,
}

impl Node {
    pub async fn bind(secret: SecretKey, transport: Transport) -> Result<Self, Error> {
        Self::bind_with_options(secret, transport, NodeOptions::default()).await
    }

    /// [`Node::bind`] with explicit [`NodeOptions`].
    pub async fn bind_with_options(
        secret: SecretKey,
        transport: Transport,
        options: NodeOptions,
    ) -> Result<Self, Error> {
        Self::bind_with_tls(secret, transport, CaTlsConfig::default(), options).await
    }

    /// Bind a relay-only endpoint trusting the supplied DER-encoded development CA.
    #[cfg(all(feature = "dev-relay-ca", debug_assertions))]
    pub async fn bind_dev_relay(
        secret: SecretKey,
        url: RelayUrl,
        ca_der: Vec<u8>,
    ) -> Result<Self, Error> {
        Self::bind_dev_relay_with_options(secret, url, ca_der, NodeOptions::default()).await
    }

    /// Bind a development relay with explicit per-node transport options.
    #[cfg(all(feature = "dev-relay-ca", debug_assertions))]
    pub async fn bind_dev_relay_with_options(
        secret: SecretKey,
        url: RelayUrl,
        ca_der: Vec<u8>,
        options: NodeOptions,
    ) -> Result<Self, Error> {
        Self::bind_with_tls(
            secret,
            Transport::RelayOnly { url },
            CaTlsConfig::custom_roots([ca_der.into()]),
            options,
        )
        .await
    }

    /// Bind one endpoint for direct UDP and a supplied HTTPS relay. QUIC address discovery
    /// uses the same relay, and a session can move between paths without reconnecting.
    pub async fn bind_multipath(
        secret: SecretKey,
        url: RelayUrl,
        bind: SocketAddr,
    ) -> Result<Self, Error> {
        Self::bind_transport(
            secret,
            Transport::RelayOnly { url },
            CaTlsConfig::default(),
            NodeOptions::default(),
            Some((bind, RelayQuicConfig::default())),
        )
        .await
    }

    /// Bind a multipath endpoint with a dedicated development CA.
    #[cfg(all(feature = "dev-relay-ca", debug_assertions))]
    pub async fn bind_dev_multipath(
        secret: SecretKey,
        url: RelayUrl,
        bind: SocketAddr,
        ca_der: Vec<u8>,
    ) -> Result<Self, Error> {
        Self::bind_transport(
            secret,
            Transport::RelayOnly { url },
            CaTlsConfig::custom_roots([ca_der.into()]),
            NodeOptions::default(),
            Some((bind, RelayQuicConfig::default())),
        )
        .await
    }

    async fn bind_with_tls(
        secret: SecretKey,
        transport: Transport,
        ca: CaTlsConfig,
        options: NodeOptions,
    ) -> Result<Self, Error> {
        Self::bind_transport(secret, transport, ca, options, None).await
    }

    async fn bind_transport(
        secret: SecretKey,
        transport: Transport,
        ca: CaTlsConfig,
        options: NodeOptions,
        direct: Option<(SocketAddr, RelayQuicConfig)>,
    ) -> Result<Self, Error> {
        let multipath = direct.is_some();
        let quic = QuicTransportConfig::builder()
            .max_concurrent_bidi_streams(1u32.into())
            .max_concurrent_uni_streams(0u32.into())
            .enable_segmentation_offload(options.segmentation_offload)
            .keep_alive_interval(Duration::from_secs(15))
            .build();
        let builder = Endpoint::builder(presets::Minimal)
            .secret_key(secret)
            .transport_config(quic)
            .clear_address_lookup()
            .portmapper_config(PortmapperConfig::Disabled)
            .clear_ip_transports();

        let builder = match &transport {
            Transport::Lan { bind } => builder
                .relay_mode(RelayMode::Disabled)
                .bind_addr(*bind)
                .map_err(transport_error)?,
            Transport::RelayOnly { url } => {
                check_relay_url(url)?;
                let (builder, qad) = match direct {
                    Some((bind, qad)) => {
                        (builder.bind_addr(bind).map_err(transport_error)?, Some(qad))
                    }
                    None => (builder, None),
                };
                let relay = RelayConfig::new(url.clone(), qad);
                builder
                    .ca_tls_config(ca)
                    .relay_mode(RelayMode::Custom(relay.into()))
            }
        };

        let endpoint = builder.bind().await.map_err(transport_error)?;
        if !multipath
            && matches!(transport, Transport::RelayOnly { .. })
            && timeout(CONNECT_TIMEOUT, endpoint.online()).await.is_err()
        {
            endpoint.close().await;
            return Err(Error::Timeout);
        }
        Ok(Self {
            endpoint,
            transport,
            multipath,
        })
    }

    /// Public identity and the direct bound socket or explicitly configured relay locator.
    pub fn addr(&self) -> EndpointAddr {
        let mut address = EndpointAddr::new(self.endpoint.id());
        if let Transport::RelayOnly { url } = &self.transport {
            address = address.with_relay_url(url.clone());
        }
        for socket in self.endpoint.bound_sockets() {
            address = address.with_ip_addr(socket);
        }
        address
    }

    /// Consume the endpoint and start serving the device IDs explicitly approved by the owner.
    pub fn serve<H, F>(self, paired_clients: HashSet<EndpointId>, handler: H) -> Host
    where
        H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
        F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
    {
        self.serve_with_clients(Arc::new(RwLock::new(paired_clients)), handler)
    }

    /// Serve speech using a live allowlist. Use [`Host::replace_clients`] to apply a
    /// grant change and disconnect removed peers while keeping other sessions running.
    pub fn serve_with_clients<H, F>(self, paired_clients: ApprovedClients, handler: H) -> Host
    where
        H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
        F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
    {
        self.serve_with_client_idle_timeout(paired_clients, IDLE_TIMEOUT, handler)
    }

    /// Serve approved clients with an application-specific idle timeout between requests.
    pub fn serve_with_client_idle_timeout<H, F>(
        self,
        paired_clients: ApprovedClients,
        idle_timeout: Duration,
        handler: H,
    ) -> Host
    where
        H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
        F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
    {
        self.serve_policy(paired_clients, idle_timeout, None, handler)
    }

    /// Give the application a bounded chance to refresh admission for an authenticated,
    /// currently unknown peer. The callback must update the shared allowlist itself.
    /// Only one callback runs at a time. The allowlist is checked again before any payload
    /// can reach the handler. Applications should rate-limit external lookups.
    pub fn serve_with_admission_refresh<H, F, R, RF>(
        self,
        paired_clients: ApprovedClients,
        idle_timeout: Duration,
        refresh: R,
        handler: H,
    ) -> Host
    where
        H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
        F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
        R: Fn(EndpointId) -> RF + Send + Sync + 'static,
        RF: Future<Output = ()> + Send + 'static,
    {
        self.serve_policy(
            paired_clients,
            idle_timeout,
            Some(Box::new(move |peer| Box::pin(refresh(peer)))),
            handler,
        )
    }

    fn serve_policy<H, F>(
        self,
        paired_clients: ApprovedClients,
        idle_timeout: Duration,
        refresh: Option<AdmissionRefresh>,
        handler: H,
    ) -> Host
    where
        H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
        F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
    {
        let addr = self.addr();
        let mut policy = HostPolicy::new(paired_clients, handler, self.multipath, idle_timeout);
        policy.refresh = refresh;
        let access = policy.access.clone();
        let router = Router::builder(self.endpoint).accept(ALPN, policy).spawn();
        Host {
            addr,
            router,
            access,
        }
    }

    /// Serve the application protocol and a distinct pairing protocol on one LAN socket.
    pub fn serve_with_pairing<H, F, P>(
        self,
        paired_clients: ApprovedClients,
        pairing: P,
        handler: H,
    ) -> Result<Host, Error>
    where
        H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
        F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
        P: ProtocolHandler,
    {
        if !matches!(self.transport, Transport::Lan { .. }) {
            return Err(Error::InvalidTarget);
        }
        let addr = self.addr();
        let policy = HostPolicy::new(paired_clients, handler, self.multipath, IDLE_TIMEOUT);
        let access = policy.access.clone();
        let router = Router::builder(self.endpoint)
            .accept(ALPN, policy)
            .accept(PAIRING_ALPN, pairing)
            .spawn();
        Ok(Host {
            addr,
            router,
            access,
        })
    }

    /// Open a pinned LAN connection for bootstrap only, before application admission.
    pub async fn connect_pairing(&self, peer: EndpointAddr) -> Result<Connection, Error> {
        if !matches!(self.transport, Transport::Lan { .. }) {
            return Err(Error::InvalidTarget);
        }
        self.validate_target(&peer)?;
        timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, PAIRING_ALPN))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(transport_error)
    }

    /// Authenticate the pinned host and wait for its app-level admission before returning.
    pub async fn connect(&self, peer: EndpointAddr) -> Result<Session, Error> {
        self.validate_target(&peer)?;
        timeout(CONNECT_TIMEOUT, self.connect_inner(peer))
            .await
            .map_err(|_| Error::Timeout)?
    }

    fn validate_target(&self, peer: &EndpointAddr) -> Result<(), Error> {
        if peer.addrs.is_empty()
            || (!self.multipath && peer.addrs.len() != 1)
            || !peer.addrs.iter().all(|addr| match (&self.transport, addr) {
                (Transport::Lan { .. }, TransportAddr::Ip(addr)) => valid_ip_locator(addr),
                (Transport::RelayOnly { .. }, TransportAddr::Ip(addr)) => {
                    self.multipath && valid_ip_locator(addr)
                }
                (Transport::RelayOnly { url }, TransportAddr::Relay(peer_url)) => url == peer_url,
                _ => false,
            })
        {
            return Err(Error::InvalidTarget);
        }

        Ok(())
    }

    async fn connect_inner(&self, peer: EndpointAddr) -> Result<Session, Error> {
        let conn = self
            .endpoint
            .connect(peer, ALPN)
            .await
            .map_err(transport_error)?;
        if self.multipath {
            watch_paths(&conn, "client");
        }
        match admit(&conn).await {
            Ok((send, recv)) => Ok(Session {
                io: Some(SessionIo { conn, send, recv }),
            }),
            Err(error) => {
                let error = match conn.close_reason() {
                    Some(ConnectionError::ApplicationClosed(close))
                        if close.error_code == DENIED.into() =>
                    {
                        Error::Unauthorized
                    }
                    Some(ConnectionError::ApplicationClosed(close))
                        if close.error_code == BUSY.into() =>
                    {
                        Error::Busy
                    }
                    _ => error,
                };
                conn.close(PROTOCOL_FAILED.into(), b"admission failed");
                Err(error)
            }
        }
    }

    pub async fn close(self) {
        self.endpoint.close().await;
    }
}

async fn admit(conn: &Connection) -> Result<(SendStream, RecvStream), Error> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(transport_error)?;
    protocol::write(&mut send, Kind::Hello, &[]).await?;
    protocol::read(&mut recv, &[Kind::Ready]).await?;
    Ok((send, recv))
}

fn valid_ip_locator(addr: &SocketAddr) -> bool {
    !addr.ip().is_unspecified() && !addr.ip().is_multicast() && addr.port() != 0
}

fn watch_paths(conn: &Connection, side: &'static str) {
    fn kind(addr: &TransportAddr) -> &'static str {
        match addr {
            TransportAddr::Ip(SocketAddr::V4(addr))
                if matches!(addr.ip().octets(), [100, 64..=127, _, _]) =>
            {
                "tailscale"
            }
            TransportAddr::Ip(_) => "direct",
            TransportAddr::Relay(_) => "relay",
            _ => "unknown",
        }
    }

    let mut events = conn.path_events();
    let conn = conn.clone();
    let started = std::time::Instant::now();
    let selected = || {
        conn.paths()
            .iter()
            .find(|path| path.is_selected())
            .map_or("unknown", |path| kind(path.remote_addr()))
    };
    let mut previous = selected();
    tracing::info!(
        side,
        path = previous,
        elapsed_ms = 0,
        "KoelRelay session path"
    );
    tokio::spawn(async move {
        while let Some(event) = events.next().await {
            let path = match event {
                PathEvent::Selected { remote_addr, .. } => kind(&remote_addr),
                PathEvent::Lagged { .. } => conn
                    .paths()
                    .iter()
                    .find(|path| path.is_selected())
                    .map_or("unknown", |path| kind(path.remote_addr())),
                _ => continue,
            };
            if path != previous {
                tracing::info!(
                    side,
                    from = previous,
                    to = path,
                    elapsed_ms = started.elapsed().as_millis(),
                    "KoelRelay session path changed"
                );
                previous = path;
            }
        }
    });
}

pub struct Host {
    addr: EndpointAddr,
    router: Router,
    access: Arc<HostAccess>,
}

impl Host {
    pub fn addr(&self) -> &EndpointAddr {
        &self.addr
    }

    /// Replace the admission list and immediately close this listener's connections
    /// to removed identities. Call on each listener sharing the allowlist.
    pub fn replace_clients(&self, clients: &HashSet<EndpointId>) {
        let mut approved = self
            .access
            .clients
            .write()
            .unwrap_or_else(|e| e.into_inner());
        approved.clone_from(clients);
        let mut connections = self
            .access
            .connections
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        connections.retain(|conn| {
            if !approved.contains(&conn.remote_id()) {
                conn.close(DENIED.into(), b"access removed");
                return false;
            }
            conn.close_reason().is_none()
        });
    }

    /// Close active sessions and stop accepting new connections.
    pub async fn shutdown(self) -> Result<(), Error> {
        self.router.shutdown().await.map_err(transport_error)
    }
}

struct HostAccess {
    clients: ApprovedClients,
    connections: Mutex<Vec<Connection>>,
}

struct HostPolicy<H> {
    access: Arc<HostAccess>,
    sessions: Semaphore,
    refresh: Option<AdmissionRefresh>,
    refresh_slot: Semaphore,
    handler: H,
    multipath: bool,
    idle_timeout: Duration,
}

impl<H> HostPolicy<H> {
    fn new(clients: ApprovedClients, handler: H, multipath: bool, idle_timeout: Duration) -> Self {
        Self {
            access: Arc::new(HostAccess {
                clients,
                connections: Mutex::new(Vec::new()),
            }),
            sessions: Semaphore::new(MAX_SESSIONS),
            refresh: None,
            refresh_slot: Semaphore::new(1),
            handler,
            multipath,
            idle_timeout,
        }
    }

    fn admit(&self, conn: &Connection) -> Option<tokio::sync::SemaphorePermit<'_>> {
        // Keep the membership read lock through registration so removal cannot miss a new session.
        let clients = self.access.clients.read();
        if !clients
            .as_ref()
            .is_ok_and(|peers| peers.contains(&conn.remote_id()))
        {
            conn.close(DENIED.into(), b"unpaired client");
            return None;
        }
        let Ok(permit) = self.sessions.try_acquire() else {
            conn.close(BUSY.into(), b"host busy");
            return None;
        };
        let mut connections = self
            .access
            .connections
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        connections.retain(|active| active.close_reason().is_none());
        connections.push(conn.clone());
        drop(clients);
        Some(permit)
    }
}

impl<H> std::fmt::Debug for HostPolicy<H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostPolicy").finish_non_exhaustive()
    }
}

impl<H, F> ProtocolHandler for HostPolicy<H>
where
    H: Fn(EndpointId, Vec<u8>) -> F + Send + Sync + 'static,
    F: Future<Output = Result<Vec<u8>, HandlerError>> + Send,
{
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let peer = conn.remote_id();
        if let Some(refresh) = &self.refresh
            && self
                .access
                .clients
                .read()
                .is_ok_and(|peers| !peers.contains(&peer))
            && let Ok(_permit) = self.refresh_slot.try_acquire()
        {
            tokio::select! {
                _ = conn.closed() => return Ok(()),
                _ = timeout(Duration::from_secs(4), refresh(peer)) => {}
            }
        }
        let Some(_permit) = self.admit(&conn) else {
            return Ok(());
        };

        if self.multipath {
            watch_paths(&conn, "host");
        }
        tokio::select! {
            _ = conn.closed() => {}
            result = self.serve_session(&conn) => {
                if result.is_err() {
                    conn.close(PROTOCOL_FAILED.into(), b"session ended");
                }
            }
        }

        Ok(())
    }
}

impl<H, F> HostPolicy<H>
where
    H: Fn(EndpointId, Vec<u8>) -> F,
    F: Future<Output = Result<Vec<u8>, HandlerError>>,
{
    async fn serve_session(&self, conn: &Connection) -> Result<(), Error> {
        let (mut send, mut recv) = timeout(CONNECT_TIMEOUT, async {
            let (mut send, mut recv) = conn.accept_bi().await.map_err(transport_error)?;
            protocol::read(&mut recv, &[Kind::Hello]).await?;
            protocol::write(&mut send, Kind::Ready, &[]).await?;
            Ok::<_, Error>((send, recv))
        })
        .await
        .map_err(|_| Error::Timeout)??;
        loop {
            let (_, input) = timeout(
                self.idle_timeout,
                protocol::read(&mut recv, &[Kind::Request]),
            )
            .await
            .map_err(|_| Error::Timeout)??;
            let result = timeout(HANDLER_TIMEOUT, (self.handler)(conn.remote_id(), input)).await;
            let (kind, data) = match result {
                Ok(Ok(data)) if data.len() <= MAX_PAYLOAD_BYTES => (Kind::Result, data),
                _ => (Kind::HandlerFailed, Vec::new()),
            };
            timeout(
                RESPONSE_WRITE_TIMEOUT,
                protocol::write(&mut send, kind, &data),
            )
            .await
            .map_err(|_| Error::Timeout)??;
        }
    }
}

/// The path currently selected by iroh for this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Direct,
    Relay,
}

fn selected_path(conn: &Connection) -> Option<Path> {
    let paths = conn.paths();
    let path = paths.iter().find(|path| path.is_selected())?;
    if path.is_ip() {
        Some(Path::Direct)
    } else if path.is_relay() {
        Some(Path::Relay)
    } else {
        None
    }
}

/// An admitted, ordered request/result stream to a pinned host.
pub struct Session {
    io: Option<SessionIo>,
}

struct SessionIo {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
}

impl Drop for SessionIo {
    fn drop(&mut self) {
        self.conn.close(0u32.into(), b"session closed");
    }
}

impl Session {
    /// Whether the ordered stream still holds an open connection.
    pub fn is_open(&self) -> bool {
        self.io
            .as_ref()
            .is_some_and(|io| io.conn.close_reason().is_none())
    }

    pub fn selected_path(&self) -> Option<Path> {
        selected_path(&self.io.as_ref()?.conn)
    }

    /// Submit one bounded payload. A timeout, transport failure, or cancellation closes the
    /// session because the outcome of the in-flight request may be unknown.
    pub async fn request(&mut self, payload: &[u8]) -> Result<Vec<u8>, Error> {
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::TooLarge);
        }
        let mut io = self.io.take().ok_or(Error::SessionClosed)?;
        let (kind, result) = timeout(REQUEST_TIMEOUT, async {
            protocol::write(&mut io.send, Kind::Request, payload).await?;
            protocol::read(&mut io.recv, &[Kind::Result, Kind::HandlerFailed]).await
        })
        .await
        .map_err(|_| Error::Timeout)??;
        self.io = Some(io);
        if kind == Kind::Result as u8 {
            Ok(result)
        } else {
            Err(Error::HandlerFailed)
        }
    }
}

#[cfg(test)]
mod tests;
