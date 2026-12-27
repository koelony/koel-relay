use std::{collections::HashSet, net::Ipv4Addr};

use iroh::{SecretKey, tls::CaTlsConfig};
use iroh_relay::server::{
    CertConfig, RelayConfig, Server, ServerConfig, TlsConfig,
    testing::self_signed_tls_certs_and_config,
};
use tokio::{net::TcpListener, sync::mpsc};

use super::*;
use crate::{NodeOptions, Transport};

const TOKEN: &str = "fixture-token";

/// What the fixture service does with a stream, from the first line the device sends.
/// `ok` accepts and echoes, `no` refuses with a reason, `mute` never answers.
async fn service() -> anyhow::Result<(Service, mpsc::UnboundedReceiver<String>)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let (seen, calls) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                assert_eq!(socket.read_u8().await?, INTRODUCTION);
                let mut body = vec![0; socket.read_u32().await? as usize];
                socket.read_exact(&mut body).await?;
                let body = String::from_utf8(body)?;
                let mut line = Vec::new();
                loop {
                    match socket.read_u8().await {
                        Ok(b'\n') => break,
                        Ok(byte) => line.push(byte),
                        Err(_) => {
                            let _ = seen.send(format!("left {body}"));
                            return Ok(());
                        }
                    }
                }
                let _ = seen.send(format!("{} {body}", String::from_utf8_lossy(&line)));
                match line.as_slice() {
                    b"ok" => {
                        socket.write_u8(ACCEPTED).await?;
                        let (mut read, mut write) = socket.split();
                        let _ = tokio::io::copy(&mut read, &mut write).await;
                        let _ = seen.send("ended".into());
                    }
                    b"no" => socket.write_all(b"\0no ticket").await?,
                    _ => {
                        let _ = socket.read_u8().await;
                        let _ = seen.send("dropped".into());
                    }
                }
                Ok::<_, anyhow::Error>(())
            });
        }
    });
    let token = TOKEN.into();
    Ok((Service { address, token }, calls))
}

fn lan() -> Transport {
    Transport::Lan {
        bind: (Ipv4Addr::LOCALHOST, 0).into(),
    }
}

async fn device() -> anyhow::Result<Node> {
    Ok(Node::bind(SecretKey::generate(), lan()).await?)
}

async fn gateway(service: Service, limits: Limits) -> anyhow::Result<(Gateway, EndpointAddr)> {
    let node = device().await?;
    let addr = node.addr();
    Ok((node.serve_gateway(service, limits)?, addr))
}

/// Send a line and read all that comes back.
async fn call(connection: &GatewayConnection, text: &[u8]) -> anyhow::Result<Vec<u8>> {
    let (mut send, mut recv) = connection.open().await?;
    send.write_all(text).await?;
    send.finish()?;
    Ok(timeout(Duration::from_secs(5), recv.read_to_end(1024 * 1024)).await??)
}

async fn closes(connection: &GatewayConnection, within: Duration) -> Option<Error> {
    timeout(within, connection.closed()).await.ok()?;
    connection.reason()
}

#[tokio::test]
async fn names_the_device_and_carries_streams_one_after_another() -> anyhow::Result<()> {
    let (service, mut calls) = service().await?;
    let (gateway, addr) = gateway(service, Limits::default()).await?;
    let node = device().await?;
    let connection = node.connect_gateway(addr).await?;
    let id = node.addr().id;
    for text in ["first", "second"] {
        let reply = call(&connection, format!("ok\n{text}").as_bytes()).await?;
        assert_eq!(reply, text.as_bytes());
        let opening = calls.recv().await.unwrap();
        assert_eq!(
            opening,
            format!(r#"ok {{"token":"{TOKEN}","endpoint":"{id}"}}"#)
        );
        assert_eq!(calls.recv().await.unwrap(), "ended");
    }
    assert_eq!(connection.selected_path(), Some(Path::Direct));
    gateway.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn forwards_only_to_this_computer() -> anyhow::Result<()> {
    for (address, token) in [
        ("192.168.1.10:80", TOKEN),
        ("0.0.0.0:80", TOKEN),
        ("127.0.0.1:80", ""),
        ("127.0.0.1:80", r#"","endpoint":"forged"#),
    ] {
        let service = Service {
            address: address.parse()?,
            token: token.into(),
        };
        let refused = device().await?.serve_gateway(service, Limits::default());
        assert!(matches!(refused, Err(Error::InvalidTarget)));
    }
    Ok(())
}

#[tokio::test]
async fn a_refused_device_gets_the_reason_and_loses_its_connection() -> anyhow::Result<()> {
    let (service, _calls) = service().await?;
    let (gateway, addr) = gateway(service, Limits::default()).await?;
    let node = device().await?;
    let connection = node.connect_gateway(addr).await?;
    assert_eq!(call(&connection, b"no\n").await?, b"no ticket");
    let reason = closes(&connection, Duration::from_secs(3)).await;
    assert!(matches!(reason, Some(Error::Unauthorized)));
    assert!(connection.open().await.is_err());
    gateway.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn connections_that_prove_nothing_are_short() -> anyhow::Result<()> {
    let (service, _calls) = service().await?;
    let limits = Limits {
        unproven: Duration::from_millis(300),
        idle: Duration::from_millis(1500),
        ..Limits::default()
    };
    let (gateway, addr) = gateway(service, limits).await?;
    let nodes = [device().await?, device().await?, device().await?];
    let silent = nodes[0].connect_gateway(addr.clone()).await?;
    let mute = nodes[1].connect_gateway(addr.clone()).await?;
    let (mut send, _recv) = mute.open().await?;
    send.write_all(b"mute\n").await?;
    let proven = nodes[2].connect_gateway(addr).await?;
    assert_eq!(call(&proven, b"ok\nx").await?, b"x");
    assert!(
        closes(&silent, Duration::from_millis(1200)).await.is_some(),
        "never opened a stream"
    );
    assert!(
        closes(&mute, Duration::from_millis(2000)).await.is_some(),
        "the service never accepted its stream"
    );
    // The one that was accepted may wait longer, but not for ever.
    let node = device().await?;
    let started = Instant::now();
    let again = node.connect_gateway(nodes_addr(&gateway)).await?;
    assert_eq!(call(&again, b"ok\nx").await?, b"x");
    closes(&again, Duration::from_secs(4)).await;
    assert!(started.elapsed() > Duration::from_millis(1200));
    gateway.shutdown().await?;
    Ok(())
}

fn nodes_addr(gateway: &Gateway) -> EndpointAddr {
    let endpoint = gateway.router.endpoint();
    endpoint
        .bound_sockets()
        .into_iter()
        .fold(EndpointAddr::new(endpoint.id()), |addr, socket| {
            addr.with_ip_addr(socket)
        })
}

#[tokio::test]
async fn a_flood_of_unknown_devices_only_pushes_out_its_own_kind() -> anyhow::Result<()> {
    let (service, _calls) = service().await?;
    let limits = Limits {
        connections: 6,
        ..Limits::default()
    };
    let (gateway, addr) = gateway(service, limits).await?;
    let known = [device().await?, device().await?];
    let mut proven = Vec::new();
    for node in &known {
        let connection = node.connect_gateway(addr.clone()).await?;
        assert_eq!(call(&connection, b"ok\nx").await?, b"x");
        proven.push(connection);
    }
    let mut strangers = Vec::new();
    for _ in 0..20 {
        let node = device().await?;
        strangers.push((node.connect_gateway(addr.clone()).await?, node));
    }
    // Someone new still gets in and finishes, and the proven ones never noticed.
    let node = device().await?;
    let connection = node.connect_gateway(addr.clone()).await?;
    assert_eq!(call(&connection, b"ok\nnew").await?, b"new");
    for connection in &proven {
        assert_eq!(call(connection, b"ok\nstill").await?, b"still");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let alive = strangers
        .iter()
        .filter(|(connection, _)| connection.reason().is_none())
        .count();
    assert_eq!(alive, 3);
    gateway.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn proven_devices_can_fill_the_gateway_but_one_device_cannot() -> anyhow::Result<()> {
    let (service, _calls) = service().await?;
    let limits = Limits {
        connections: 3,
        ..Limits::default()
    };
    let (gateway, addr) = gateway(service, limits).await?;
    let node = device().await?;
    let mut own = Vec::new();
    for _ in 0..3 {
        let connection = node.connect_gateway(addr.clone()).await?;
        assert_eq!(call(&connection, b"ok\nx").await?, b"x");
        own.push(connection);
    }
    // The third connection of a device takes the place of its first.
    assert!(closes(&own[0], Duration::from_secs(2)).await.is_some());
    assert!(own[1].reason().is_none() && own[2].reason().is_none());
    let other = device().await?;
    let last = other.connect_gateway(addr.clone()).await?;
    assert_eq!(call(&last, b"ok\nx").await?, b"x");
    let late = device().await?;
    let refused = late.connect_gateway(addr).await?;
    let reason = closes(&refused, Duration::from_secs(2)).await;
    assert!(matches!(reason, Some(Error::Busy)));
    gateway.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_stream_has_limits_on_size_and_time() -> anyhow::Result<()> {
    let (service, mut calls) = service().await?;
    let limits = Limits {
        stream_bytes: 64 * 1024,
        stream_time: Duration::from_millis(700),
        ..Limits::default()
    };
    let (gateway, addr) = gateway(service, limits).await?;
    let node = device().await?;
    let connection = node.connect_gateway(addr).await?;
    let (mut send, mut recv) = connection.open().await?;
    send.write_all(b"ok\n").await?;
    let sent = send.write_all(&vec![0; 256 * 1024]).await;
    let received = timeout(Duration::from_secs(3), recv.read_to_end(1024 * 1024)).await?;
    assert!(sent.is_err() || received.is_err() || received.is_ok_and(|data| data.len() <= 65_536));
    calls.recv().await;
    let ended = timeout(Duration::from_secs(3), calls.recv()).await?;
    assert_eq!(ended.unwrap(), "ended");
    // The device has to let go of a stopped stream before it can open another.
    drop(send);

    let started = Instant::now();
    let (mut send, mut recv) = timeout(Duration::from_secs(3), connection.open()).await??;
    send.write_all(b"ok\nslow").await?;
    let _ = timeout(Duration::from_secs(3), recv.read_to_end(1024)).await?;
    assert!(started.elapsed() < Duration::from_secs(2));
    gateway.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn the_service_hears_when_a_device_leaves() -> anyhow::Result<()> {
    let (service, mut calls) = service().await?;
    let (gateway, addr) = gateway(service, Limits::default()).await?;
    let node = device().await?;
    let connection = node.connect_gateway(addr).await?;
    let (mut send, mut recv) = connection.open().await?;
    send.write_all(b"ok\nx").await?;
    recv.read_exact(&mut [0]).await?;
    calls.recv().await;
    drop(connection);
    let ended = timeout(Duration::from_secs(3), calls.recv()).await?;
    assert!(ended.is_none_or(|event| event == "ended"));
    gateway.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn works_through_a_relay_without_showing_an_address() -> anyhow::Result<()> {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let mut relay = RelayConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(TlsConfig::new(
        (Ipv4Addr::LOCALHOST, 0),
        CertConfig::Manual { server_config },
    ));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    let relay = Server::spawn(config).await?;
    let url: crate::RelayUrl = format!("https://{}", relay.https_addr().unwrap()).parse()?;
    let bind = || {
        Node::bind_with_tls(
            SecretKey::generate(),
            Transport::RelayOnly { url: url.clone() },
            CaTlsConfig::custom_roots(certs.clone()),
            NodeOptions::default(),
        )
    };
    let (service, _calls) = service().await?;
    let host = bind().await?;
    let addr = host.addr();
    assert!(addr.ip_addrs().next().is_none());
    let gateway = host.serve_gateway(service, Limits::default())?;
    let node = bind().await?;
    let connection = node.connect_gateway(addr).await?;
    assert_eq!(call(&connection, b"ok\nthrough").await?, b"through");
    assert_eq!(connection.selected_path(), Some(Path::Relay));
    gateway.shutdown().await?;
    relay.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn speaks_nothing_but_streams_and_survives_a_missing_service() -> anyhow::Result<()> {
    // A port that nobody listens on.
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let service = Service {
        address: closed.local_addr()?,
        token: TOKEN.into(),
    };
    drop(closed);
    let (gateway, addr) = gateway(service, Limits::default()).await?;
    let node = device().await?;
    // The request protocol of a paired host isn't available, whatever key the caller has.
    assert!(node.connect(addr.clone()).await.is_err());
    let connection = node.connect_gateway(addr).await?;
    assert!(call(&connection, b"ok\nx").await.is_err());
    assert!(connection.reason().is_none(), "it may try again");
    gateway.shutdown().await?;

    let host = device()
        .await?
        .serve(HashSet::from([node.addr().id]), |_, data| async move {
            Ok(data)
        });
    assert!(node.connect_gateway(host.addr().clone()).await.is_err());
    host.shutdown().await?;
    Ok(())
}
