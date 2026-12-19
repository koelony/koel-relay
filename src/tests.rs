use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use iroh_relay::server::{
    Access, AccessControl, CertConfig, ClientRequest, RelayConfig as ServerRelayConfig, Server,
    ServerConfig, TlsConfig, testing::self_signed_tls_certs_and_config,
};

use super::*;

fn loopback_lan() -> Transport {
    Transport::Lan {
        bind: (Ipv4Addr::LOCALHOST, 0).into(),
    }
}

#[tokio::test]
async fn same_identity_direct_then_forced_relay() -> anyhow::Result<()> {
    let [host, client, unpaired] = std::array::from_fn(|_| SecretKey::generate());
    let keys = [&host, &client, &unpaired];

    exercise(keys, loopback_lan(), CaTlsConfig::default(), Path::Direct).await?;

    let (certs, server_config) = self_signed_tls_certs_and_config();
    let mut relay = ServerRelayConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(TlsConfig::new(
        (Ipv4Addr::LOCALHOST, 0),
        CertConfig::Manual { server_config },
    ));
    // Let the unpaired client reach the host so this also tests app admission on relay.
    relay.access = Arc::new(RelayClients(keys.map(SecretKey::public)));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    let fixture = Server::spawn(config).await?;
    let url: RelayUrl = format!("https://{}", fixture.https_addr().unwrap()).parse()?;
    #[cfg(all(feature = "dev-relay-ca", debug_assertions))]
    {
        let node = Node::bind_dev_relay_with_options(
            client.clone(),
            url.clone(),
            certs[0].as_ref().to_vec(),
            NodeOptions {
                segmentation_offload: false,
            },
        )
        .await?;
        assert!(node.endpoint.bound_sockets().is_empty());
        node.endpoint.close().await;
    }
    exercise(
        keys,
        Transport::RelayOnly { url },
        CaTlsConfig::custom_roots(certs),
        Path::Relay,
    )
    .await?;
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn grant_updates_only_interrupt_the_removed_client() -> anyhow::Result<()> {
    use tokio::sync::Notify;

    let a_key = SecretKey::generate();
    let b_key = SecretKey::generate();
    let a_id = a_key.public();
    let b_id = b_key.public();
    let a = Node::bind(a_key, loopback_lan()).await?;
    let b = Node::bind(b_key, loopback_lan()).await?;
    let holding = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let host = Node::bind(SecretKey::generate(), loopback_lan())
        .await?
        .serve(HashSet::from([a_id]), {
            let holding = holding.clone();
            let release = release.clone();
            move |_, payload| {
                let holding = holding.clone();
                let release = release.clone();
                async move {
                    if payload == b"hold" {
                        holding.notify_one();
                        release.notified().await;
                    }
                    Ok(payload)
                }
            }
        });
    let mut a_session = a.connect(host.addr().clone()).await?;
    let first = tokio::spawn(async move {
        let answer = a_session.request(b"hold").await;
        (a_session, answer)
    });
    timeout(Duration::from_secs(3), holding.notified()).await?;
    host.replace_clients(&HashSet::from([a_id, b_id]));
    let mut b_session = b.connect(host.addr().clone()).await?;
    assert_eq!(b_session.request(b"B").await?, b"B");
    host.replace_clients(&HashSet::from([a_id]));
    // Re-granting B cannot resurrect its revoked session.
    host.replace_clients(&HashSet::from([a_id, b_id]));
    assert!(
        timeout(Duration::from_secs(2), b_session.request(b"B"))
            .await?
            .is_err()
    );
    release.notify_one();
    let (mut a_session, answer) = first.await?;
    assert_eq!(answer?, b"hold");
    let mut b_session = b.connect(host.addr().clone()).await?;
    let second = tokio::spawn(async move { a_session.request(b"hold").await });
    timeout(Duration::from_secs(3), holding.notified()).await?;
    host.replace_clients(&HashSet::from([b_id]));
    assert!(timeout(Duration::from_secs(2), second).await??.is_err());
    assert!(matches!(
        a.connect(host.addr().clone()).await,
        Err(Error::Unauthorized)
    ));
    assert_eq!(
        b_session.request(b"still connected").await?,
        b"still connected"
    );
    host.shutdown().await?;
    a.close().await;
    b.close().await;
    Ok(())
}

#[tokio::test]
async fn poisoned_shared_allowlist_denies_admission() -> anyhow::Result<()> {
    let key = SecretKey::generate();
    let clients = Arc::new(RwLock::new(HashSet::from([key.public()])));
    let shared = clients.clone();
    let _ = std::thread::spawn(move || {
        let _updating = shared.write().unwrap();
        panic!("interrupted allowlist update");
    })
    .join();
    let host = Node::bind(SecretKey::generate(), loopback_lan())
        .await?
        .serve_with_clients(clients, |_, payload| async move { Ok(payload) });
    let client = Node::bind(key, loopback_lan()).await?;
    assert!(matches!(
        client.connect(host.addr().clone()).await,
        Err(Error::Unauthorized)
    ));
    host.shutdown().await?;
    client.close().await;
    Ok(())
}

#[derive(Debug)]
struct RelayClients([EndpointId; 3]);

impl AccessControl for RelayClients {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        if self.0.contains(&request.endpoint_id()) {
            Access::Allow
        } else {
            Access::Deny { reason: None }
        }
    }
}

async fn exercise(
    [host_key, client_key, unpaired_key]: [&SecretKey; 3],
    transport: Transport,
    ca: CaTlsConfig,
    expected_path: Path,
) -> anyhow::Result<()> {
    let host_node = Node::bind_with_tls(
        host_key.clone(),
        transport.clone(),
        ca.clone(),
        NodeOptions::default(),
    )
    .await?;
    let client = Node::bind_with_tls(
        client_key.clone(),
        transport.clone(),
        ca.clone(),
        NodeOptions::default(),
    )
    .await?;
    let unpaired =
        Node::bind_with_tls(unpaired_key.clone(), transport, ca, NodeOptions::default()).await?;

    assert!(host_node.endpoint.address_lookup()?.is_empty());
    assert!(client.endpoint.address_lookup()?.is_empty());
    match expected_path {
        Path::Direct => {
            assert!(host_node.endpoint.addr().relay_urls().next().is_none());
            assert!(client.endpoint.addr().relay_urls().next().is_none());
        }
        Path::Relay => {
            assert!(host_node.endpoint.bound_sockets().is_empty());
            assert!(client.endpoint.bound_sockets().is_empty());
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let host = host_node.serve(HashSet::from([client_key.public()]), {
        let calls = Arc::clone(&calls);
        let paired_id = client_key.public();
        move |remote, input| {
            assert_eq!(remote, paired_id);
            calls.fetch_add(1, Ordering::Relaxed);
            async move {
                match input.as_slice() {
                    b"fail" => Err(HandlerError),
                    b"oversized output" => Ok(vec![0; MAX_PAYLOAD_BYTES + 1]),
                    _ => Ok(input),
                }
            }
        }
    });
    assert_eq!(host.addr().id, host_key.public());

    assert!(matches!(
        unpaired.connect(host.addr().clone()).await,
        Err(Error::Unauthorized)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    let mut wrong_pin = host.addr().clone();
    wrong_pin.id = unpaired_key.public();
    if expected_path == Path::Direct {
        // Same socket, a different expected TLS identity.
        assert!(client.connect(wrong_pin).await.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    let mut session = client.connect(host.addr().clone()).await?;
    for message in [b"synthetic inference".as_slice(), b"second request"] {
        assert_eq!(session.request(message).await?, message);
    }
    let max_payload = vec![0xA5; MAX_PAYLOAD_BYTES];
    assert_eq!(session.request(&max_payload).await?, max_payload);
    assert!(matches!(
        session.request(&vec![0; MAX_PAYLOAD_BYTES + 1]).await,
        Err(Error::TooLarge)
    ));
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    for message in [b"fail".as_slice(), b"oversized output"] {
        assert!(matches!(
            session.request(message).await,
            Err(Error::HandlerFailed)
        ));
    }
    assert_eq!(session.request(b"after failure").await?, b"after failure");
    assert_eq!(session.selected_path(), Some(expected_path));
    let paths = session.io.as_ref().unwrap().conn.paths();
    assert!(
        paths
            .iter()
            .any(|path| path.is_selected() && path.stats().sent_packets > 0)
    );
    assert!(paths.iter().all(|path| match expected_path {
        Path::Direct => path.is_ip(),
        Path::Relay => path.is_relay(),
    }));
    assert_eq!(calls.load(Ordering::Relaxed), 6);

    drop(session);
    unpaired.close().await;
    client.close().await;
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn large_requests_complete_without_segmentation_offload() -> anyhow::Result<()> {
    let client_key = SecretKey::generate();
    let options = NodeOptions {
        segmentation_offload: false,
    };
    let client = Node::bind_with_options(client_key.clone(), loopback_lan(), options).await?;
    let host = Node::bind_with_options(SecretKey::generate(), loopback_lan(), options)
        .await?
        .serve(
            HashSet::from([client_key.public()]),
            |_, payload| async move { Ok(payload.len().to_string().into_bytes()) },
        );
    let mut session = client.connect(host.addr().clone()).await?;
    let payload = vec![0x5a; 960_044];
    assert_eq!(session.request(&payload).await?, b"960044");
    drop(session);
    client.close().await;
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn rejects_bad_wire_headers_before_dispatch() -> anyhow::Result<()> {
    let client_key = SecretKey::generate();
    let client = Node::bind(client_key.clone(), loopback_lan()).await?;
    let host = Node::bind(SecretKey::generate(), loopback_lan())
        .await?
        .serve(HashSet::from([client_key.public()]), |_, _| async {
            panic!("invalid header was dispatched");
        });
    let oversize = ((MAX_PAYLOAD_BYTES + 1) as u32).to_be_bytes();
    for header in [
        [2, 3, 0, 0, 0, 0], // unknown version
        [1, 4, 0, 0, 0, 0], // result in the request direction
        [1, 3, oversize[0], oversize[1], oversize[2], oversize[3]],
    ] {
        let conn = client.endpoint.connect(host.addr().clone(), ALPN).await?;
        let (mut send, _recv) = admit(&conn).await?;
        send.write_all(&header).await?;
        assert!(matches!(
            timeout(Duration::from_secs(3), conn.closed()).await?,
            ConnectionError::ApplicationClosed(close) if close.error_code == PROTOCOL_FAILED.into()
        ));
    }
    client.close().await;
    host.shutdown().await?;
    Ok(())
}

#[cfg(all(feature = "dev-relay-ca", debug_assertions))]
#[tokio::test]
async fn dev_ca_requires_https() {
    let url = "http://127.0.0.1:3340/".parse().unwrap();
    let result = Node::bind_dev_relay(SecretKey::generate(), url, vec![]).await;
    assert!(matches!(result, Err(Error::InvalidRelayUrl)));
}

#[tokio::test]
async fn relay_first_session_upgrades_and_reuses_its_stream() -> anyhow::Result<()> {
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let mut relay = ServerRelayConfig::new((Ipv4Addr::LOCALHOST, 0));
    relay.tls = Some(TlsConfig::new(
        (Ipv4Addr::LOCALHOST, 0),
        CertConfig::Manual { server_config },
    ));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    config.quic = Some(iroh_relay::server::QuicConfig::new((
        Ipv4Addr::LOCALHOST,
        0,
    )));
    let fixture = Server::spawn(config).await?;
    let url: RelayUrl = format!("https://{}", fixture.https_addr().unwrap()).parse()?;
    let qad = RelayQuicConfig::new(fixture.quic_addr().unwrap().port());
    let ca = CaTlsConfig::custom_roots(certs);
    let [host_key, client_key, forced_key] = std::array::from_fn(|_| SecretKey::generate());
    let host_id = host_key.public();
    let client_id = client_key.public();
    let transport = Transport::RelayOnly { url: url.clone() };
    let bind = (Ipv4Addr::UNSPECIFIED, 0).into();
    let direct = Some((bind, qad));
    let host_node = Node::bind_transport(
        host_key,
        transport.clone(),
        ca.clone(),
        NodeOptions::default(),
        direct.clone(),
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(5), host_node.endpoint.online()).await?;
    let host = host_node.serve(
        HashSet::from([client_id, forced_key.public()]),
        |_, payload| async move { Ok(payload) },
    );
    let client = Node::bind_transport(
        client_key,
        transport,
        ca.clone(),
        NodeOptions::default(),
        direct,
    )
    .await?;
    assert!(client.endpoint.address_lookup()?.is_empty());

    // Supply only the host key and relay. The direct candidates come from QUIC path discovery.
    let start = std::time::Instant::now();
    let mut session = client
        .connect(EndpointAddr::new(host_id).with_relay_url(url))
        .await?;
    let conn = session.io.as_ref().unwrap().conn.clone();
    assert!(conn.paths().iter().any(|path| path.is_relay()));
    assert_eq!(session.request(b"first").await?, b"first");
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut paths = conn.paths_stream();
        while let Some(snapshot) = paths.next().await {
            if snapshot
                .iter()
                .any(|path| path.is_ip() && path.is_selected())
            {
                return Ok::<_, anyhow::Error>(());
            }
        }
        anyhow::bail!("session closed before a direct path was selected")
    })
    .await??;
    eprintln!("relay contact to direct selection: {:?}", start.elapsed());
    assert_eq!(session.request(b"second").await?, b"second");
    assert_eq!(session.selected_path(), Some(Path::Direct));

    // A forced-relay peer has no UDP candidates. The multipath host still serves it.
    let relay_url = host.addr().relay_urls().next().unwrap().clone();
    drop(session);
    client.close().await;
    let client = Node::bind_with_tls(
        forced_key,
        Transport::RelayOnly {
            url: relay_url.clone(),
        },
        ca,
        NodeOptions::default(),
    )
    .await?;
    let mut fallback = client
        .connect(EndpointAddr::new(host_id).with_relay_url(relay_url))
        .await?;
    assert_eq!(fallback.request(b"fallback").await?, b"fallback");
    assert_eq!(fallback.selected_path(), Some(Path::Relay));
    drop(fallback);
    client.close().await;
    host.shutdown().await?;
    fixture.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn unknown_peer_refresh_must_update_the_allowlist_before_dispatch() -> anyhow::Result<()> {
    let approved = Arc::new(RwLock::new(HashSet::new()));
    let good = Node::bind(SecretKey::generate(), loopback_lan()).await?;
    let denied = Node::bind(SecretKey::generate(), loopback_lan()).await?;
    let good_id = good.addr().id;
    let refreshes = Arc::new(AtomicUsize::new(0));
    let host = Node::bind(SecretKey::generate(), loopback_lan())
        .await?
        .serve_with_admission_refresh(
            approved.clone(),
            IDLE_TIMEOUT,
            {
                let refreshes = refreshes.clone();
                move |peer| {
                    let approved = approved.clone();
                    let refreshes = refreshes.clone();
                    async move {
                        refreshes.fetch_add(1, Ordering::SeqCst);
                        if peer == good_id {
                            approved.write().unwrap().insert(peer);
                        }
                    }
                }
            },
            |_, bytes| async move { Ok(bytes) },
        );
    assert!(matches!(
        denied.connect(host.addr().clone()).await,
        Err(Error::Unauthorized)
    ));
    let mut session = good.connect(host.addr().clone()).await?;
    assert!(session.is_open());
    assert_eq!(session.request(b"one").await?, b"one");
    assert_eq!(session.request(b"two").await?, b"two");
    let _another = good.connect(host.addr().clone()).await?;
    assert_eq!(refreshes.load(Ordering::SeqCst), 2);
    host.shutdown().await?;
    Ok(())
}

/// Run alone with cargo test --lib transport_samples -- --ignored --nocapture.
/// Fixed mono PCM16 WAV followed by the corresponding synthetic text task.
#[tokio::test]
#[ignore = "local latency samples"]
async fn transport_samples() -> anyhow::Result<()> {
    let [host_key, client_key, spare] = std::array::from_fn(|_| SecretKey::generate());
    let (certs, server_config) = self_signed_tls_certs_and_config();
    let mut relay = ServerRelayConfig::new((Ipv4Addr::LOCALHOST, 18806));
    relay.tls = Some(TlsConfig::new(
        (Ipv4Addr::LOCALHOST, 18802),
        CertConfig::Manual { server_config },
    ));
    relay.access = Arc::new(RelayClients([
        host_key.public(),
        client_key.public(),
        spare.public(),
    ]));
    let mut config = ServerConfig::default();
    config.relay = Some(relay);
    let fixture = Server::spawn(config).await?;
    let url = format!("https://{}", fixture.https_addr().unwrap()).parse()?;
    let mut wav = b"RIFF\x24\x7d\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\0\x7d\0\0".to_vec();
    for i in 0..16000 {
        let sample =
            (6000. * (std::f64::consts::TAU * 440. * i as f64 / 16000.).sin()).round() as i16;
        wav.extend(sample.to_le_bytes());
    }
    assert_eq!(wav.len(), 32044);
    for (transport, ca, path) in [
        (loopback_lan(), CaTlsConfig::default(), Path::Direct),
        (
            Transport::RelayOnly { url },
            CaTlsConfig::custom_roots(certs),
            Path::Relay,
        ),
    ] {
        let bind =
            |key| Node::bind_with_tls(key, transport.clone(), ca.clone(), NodeOptions::default());
        let host = bind(host_key.clone()).await?.serve(
            HashSet::from([client_key.public()]),
            |_, body| async move {
                Ok(if body.starts_with(b"RIFF") {
                    b"fixture".to_vec()
                } else {
                    b"done".to_vec()
                })
            },
        );
        let client = bind(client_key.clone()).await?;
        for i in 0..36 {
            let start = std::time::Instant::now();
            let mut session = client.connect(host.addr().clone()).await?;
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(session.selected_path(), Some(path));
            if i >= 6 {
                println!("sample {path:?}.connect {elapsed}");
            }
            for _ in 0..3 {
                for (task, payload) in [
                    (
                        "polish",
                        br#"{"v":1,"kind":"polish","text":"fixture"}"#.as_slice(),
                    ),
                    (
                        "translate",
                        br#"{"v":1,"kind":"translate","text":"fixture","target":"en"}"#.as_slice(),
                    ),
                ] {
                    let start = std::time::Instant::now();
                    assert_eq!(session.request(&wav).await?, b"fixture");
                    assert_eq!(session.request(payload).await?, b"done");
                    let elapsed = start.elapsed().as_secs_f64() * 1000.;
                    if i >= 6 {
                        println!("sample {path:?}.{task} {elapsed}");
                    }
                }
            }
            // Drop the established connection; time a fresh authenticated dial and first reply.
            session
                .io
                .as_ref()
                .unwrap()
                .conn
                .close(0u32.into(), b"fixture disconnect");
            drop(session);
            let start = std::time::Instant::now();
            let mut session = client.connect(host.addr().clone()).await?;
            assert_eq!(session.request(b"probe").await?, b"done");
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            if i >= 6 {
                println!("sample {path:?}.redial {elapsed}");
            }
        }
        client.close().await;
        host.shutdown().await?;
    }
    fixture.shutdown().await?;
    Ok(())
}
