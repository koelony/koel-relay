//! Resolve a short, out-of-band code to the real device and its current approval token.
//! The temporary endpoint serves only this ALPN. The subsequent pairing still needs approval.
use std::{fmt, net::SocketAddr, time::Duration};

use iroh::protocol::Router;
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, time::timeout};

use crate::{
    AcceptError, Connection, EndpointAddr, EndpointId, Error, Node, ProtocolHandler, SecretKey,
    Transport,
};

const ALPN: &[u8] = b"koel-relay/short-pair/1";
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LIMIT: Duration = Duration::from_secs(6);
const MAX_NAME_BYTES: usize = 256;

pub struct Code([u8; 12]);

impl Code {
    pub fn generate() -> Self {
        let random = SecretKey::generate().to_bytes();
        Self(std::array::from_fn(|i| ALPHABET[(random[i] & 31) as usize]))
    }

    pub fn parse(input: &str) -> Option<Self> {
        if input.len() > 128 {
            return None;
        }
        let mut canonical = [0u8; 12];
        let mut count = 0;
        for c in input
            .bytes()
            .filter(|c| *c != b'-' && !c.is_ascii_whitespace())
        {
            let c = c.to_ascii_uppercase();
            if !ALPHABET.contains(&c) {
                return None;
            }
            *canonical.get_mut(count)? = c;
            count += 1;
        }
        (count == canonical.len()).then_some(Self(canonical))
    }

    pub fn grouped(&self) -> String {
        self.0
            .chunks(4)
            .map(|g| std::str::from_utf8(g).expect("base32"))
            .collect::<Vec<_>>()
            .join("-")
    }

    fn key(&self) -> SecretKey {
        SecretKey::from_bytes(&blake3::derive_key(
            "Munia short pairing v1 host key",
            &self.0,
        ))
    }

    fn proof(&self) -> [u8; 32] {
        blake3::derive_key("Munia short pairing v1 client proof", &self.0)
    }
}

pub fn private_locator(addr: SocketAddr) -> bool {
    let SocketAddr::V4(addr) = addr else {
        return false;
    };
    let [a, b, _, _] = addr.ip().octets();
    addr.port() != 0 && (addr.ip().is_private() || (a == 100 && (64..128).contains(&b)))
}

pub struct Offer {
    pub host: EndpointId,
    pub port: u16,
    pub token: [u8; 16],
    pub name: String,
}

impl Offer {
    fn encode(&self) -> Option<Vec<u8>> {
        if self.port == 0 || self.name.is_empty() || self.name.len() > MAX_NAME_BYTES {
            return None;
        }
        let mut data = self.host.as_bytes().to_vec();
        data.extend(self.port.to_be_bytes());
        data.extend(self.token);
        data.extend(self.name.as_bytes());
        Some(data)
    }

    fn decode(data: &[u8]) -> Option<Self> {
        if !(51..=50 + MAX_NAME_BYTES).contains(&data.len()) {
            return None;
        }
        let host = EndpointId::from_bytes(data[..32].try_into().ok()?).ok()?;
        let port = u16::from_be_bytes(data[32..34].try_into().ok()?);
        let token = data[34..50].try_into().ok()?;
        let name = std::str::from_utf8(&data[50..]).ok()?.to_owned();
        if port == 0
            || name.trim().is_empty()
            || name.chars().count() > 64
            || name.chars().any(char::is_control)
        {
            return None;
        }
        Some(Self {
            host,
            port,
            token,
            name,
        })
    }
}

struct Lookup {
    proof: [u8; 32],
    current: Box<dyn Fn() -> Option<Offer> + Send + Sync>,
    slots: Semaphore,
}

impl fmt::Debug for Lookup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ShortPairingLookup")
    }
}

impl ProtocolHandler for Lookup {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let Ok(_permit) = self.slots.try_acquire() else {
            return Ok(());
        };
        let _ = timeout(LIMIT, async {
            let (mut send, mut recv) = conn.accept_bi().await.ok()?;
            let proof = recv.read_to_end(32).await.ok()?;
            if !bool::from(self.proof.as_slice().ct_eq(&proof)) {
                return None;
            }
            let body = (self.current)()?.encode()?;
            send.write_all(&body).await.ok()?;
            send.finish().ok()?;
            let _ = send.stopped().await;
            Some(())
        })
        .await;
        Ok(())
    }
}

pub struct Listener {
    pub port: u16,
    stop: tokio::sync::oneshot::Sender<()>,
    expiry: tokio::task::JoinHandle<()>,
}

impl Listener {
    pub async fn bind(
        code: &Code,
        bind: SocketAddr,
        expires: tokio::time::Instant,
        current: impl Fn() -> Option<Offer> + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let node = Node::bind(code.key(), Transport::Lan { bind }).await?;
        let socket = node
            .endpoint
            .bound_sockets()
            .into_iter()
            .find(SocketAddr::is_ipv4)
            .ok_or(Error::InvalidTarget)?;
        if bind.port() != 0 && socket.port() != bind.port() {
            node.close().await;
            return Err(Error::InvalidTarget);
        }
        let lookup = Lookup {
            proof: code.proof(),
            current: Box::new(current),
            slots: Semaphore::new(8),
        };
        let router = Router::builder(node.endpoint).accept(ALPN, lookup).spawn();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let expiry = tokio::spawn(async move {
            tokio::select! { _ = tokio::time::sleep_until(expires) => {}, _ = stopped => {} }
            let _ = router.shutdown().await;
        });
        Ok(Self {
            port: socket.port(),
            stop,
            expiry,
        })
    }

    pub async fn close(self) {
        let _ = self.stop.send(());
        let _ = self.expiry.await;
    }
}

/// The address is supplied out of band. Only the main port can be changed by the pinned peer.
pub async fn resolve(code: &Code, addr: SocketAddr, key: SecretKey) -> Result<Offer, Error> {
    if !private_locator(addr) {
        return Err(Error::InvalidTarget);
    }
    resolve_pinned(code, addr, key).await
}

async fn resolve_pinned(code: &Code, addr: SocketAddr, key: SecretKey) -> Result<Offer, Error> {
    let node = Node::bind_with_options(
        key,
        Transport::Lan {
            bind: ([0, 0, 0, 0], 0).into(),
        },
        crate::NodeOptions {
            segmentation_offload: false,
        },
    )
    .await?;
    let peer = EndpointAddr::new(code.key().public()).with_ip_addr(addr);
    let result = timeout(LIMIT, async {
        let conn = node
            .endpoint
            .connect(peer, ALPN)
            .await
            .map_err(|_| Error::Unauthorized)?;
        let (mut send, mut recv) = conn.open_bi().await.map_err(|_| Error::SessionClosed)?;
        send.write_all(&code.proof())
            .await
            .map_err(|_| Error::SessionClosed)?;
        send.finish().map_err(|_| Error::SessionClosed)?;
        let body = recv
            .read_to_end(50 + MAX_NAME_BYTES)
            .await
            .map_err(|_| Error::InvalidFrame)?;
        Offer::decode(&body).ok_or(Error::InvalidFrame)
    })
    .await
    .unwrap_or(Err(Error::Timeout));
    node.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::ErrorKind, net::UdpSocket};

    async fn assert_socket_released(addr: SocketAddr) {
        // iroh closes the UDP socket when the last endpoint handle is dropped.
        timeout(Duration::from_secs(3), async {
            loop {
                match UdpSocket::bind(addr) {
                    Ok(_) => return,
                    Err(error) if error.kind() == ErrorKind::AddrInUse => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    Err(error) => panic!("could not rebind {addr}: {error}"),
                }
            }
        })
        .await
        .expect("lookup socket remained bound after shutdown");
    }

    #[test]
    fn interoperable_manual_code_vector() {
        let c = Code::parse(" 0123-4567 89ab ").unwrap();
        assert_eq!(c.grouped(), "0123-4567-89AB");
        assert_eq!(
            blake3::Hash::from_bytes(c.key().to_bytes())
                .to_hex()
                .as_str(),
            "69b7744b2bddac1f416f7422099ea283bf9a8fc310de3c8a3682b0cbeacd163b"
        );
        assert_eq!(
            blake3::Hash::from_bytes(c.proof()).to_hex().as_str(),
            "87fcdc816ff4237ffa03a2fe2e7ca46e8302bd125afe9c8430bfca5455e24575"
        );
        for bad in ["", "IOUL-4567-89AB", "0123-4567", "0123-4567-89AB!"] {
            assert!(Code::parse(bad).is_none());
        }
        for bad in ["8.8.8.8:123", "[::1]:12", "127.0.0.1:123", "192.168.1.1:0"] {
            assert!(!private_locator(bad.parse().unwrap()));
        }
    }

    #[tokio::test]
    async fn pinned_lookup_requires_current_code_and_releases_socket() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let permitted = Arc::new(AtomicBool::new(true));
        let live = permitted.clone();
        let code = Code::generate();
        let real = SecretKey::generate().public();
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let listener = Listener::bind(
            &code,
            bind,
            tokio::time::Instant::now() + Duration::from_secs(30),
            move || {
                live.load(Ordering::Acquire).then(|| Offer {
                    host: real,
                    port: 41000,
                    token: [17; 16],
                    name: "Test device".into(),
                })
            },
        )
        .await
        .unwrap();
        let addr = SocketAddr::new(bind.ip(), listener.port);
        let reply = resolve_pinned(&code, addr, SecretKey::generate())
            .await
            .unwrap();
        assert_eq!(
            (reply.host, reply.port, reply.token),
            (real, 41000, [17; 16])
        );
        // A different code pins a different server identity at precisely the same socket.
        assert!(
            resolve_pinned(&Code::generate(), addr, SecretKey::generate())
                .await
                .is_err()
        );
        permitted.store(false, Ordering::Release);
        assert!(
            resolve_pinned(&code, addr, SecretKey::generate())
                .await
                .is_err()
        );
        listener.close().await;
        assert_socket_released(addr).await;
    }

    #[tokio::test]
    async fn occupied_port_fails_and_expiry_closes_the_endpoint() {
        let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = occupied.local_addr().unwrap();
        let code = Code::generate();
        let expires = tokio::time::Instant::now() + Duration::from_secs(1);
        assert!(Listener::bind(&code, addr, expires, || None).await.is_err());
        drop(occupied);
        let listener = Listener::bind(&code, addr, expires, || None).await.unwrap();
        tokio::time::sleep_until(expires).await;
        assert_socket_released(addr).await;
        listener.close().await;
    }
}
