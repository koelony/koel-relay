# KoelRelay

KoelRelay is a Rust proof of concept for a client sending a bounded job to a paired host. The `koel-connect` crate uses iroh 1.5.0 for authenticated QUIC, with explicit direct LAN and relay-only transport policies. The included `koel-relay` binary echoes synthetic payloads to exercise the same session and handler interface on both routes.

## Run the LAN smoke

Build with `cargo build --locked`. The checkout pins Rust 1.98.1. Use synthetic text for the smoke. On one machine, create two identities in a private temporary directory:

```sh
bin="$PWD/target/debug/koel-relay"
scratch="$(mktemp -d)"
host_id="$("$bin" id "$scratch/host.key")"
client_id="$("$bin" id "$scratch/client.key")"
printf 'keys=%s\nhost=%s\nclient=%s\n' "$scratch" "$host_id" "$client_id"

"$bin" serve --identity "$scratch/host.key" \
  --allow "$client_id" --bind 127.0.0.1:40123
```

In another terminal, use the client key path and verified host ID from the first terminal:

```sh
target/debug/koel-relay request --identity /path/to/client.key \
  --host 'PASTE_VERIFIED_HOST_ID' --bind 127.0.0.1:0 --addr 127.0.0.1:40123 \
  --message 'synthetic speech'
```

Replace `PASTE_VERIFIED_HOST_ID` with the actual ID. The result is `synthetic speech` and diagnostics show `path=Some(Direct)`. Ctrl-C shuts the host down. For two LAN machines, generate each key on its own device, compare public endpoint IDs in person or over an authenticated channel, and use each device's local IP for its bind address. The client takes the host's printed `addr`. Keep each key file private and reuse it across runs. On Unix the CLI creates owner-only files. Product integrations should store the key in the platform's protected storage.

You can opt both peers into relay-only mode by replacing `--bind` and `--addr` with `--relay https://YOUR-RELAY/`. Both peers must use the same explicitly configured iroh relay with a valid public-CA TLS certificate. Use an approved relay that admits both device IDs. The host ID and allowlist are the same as on LAN. The endpoint uses neither direct IP sockets nor QUIC address discovery in relay-only mode. The LAN endpoint clears relay, external address lookup and port mapping. It uses the exact socket address supplied by the caller.

## Pairing and wire contract

The caller pairs devices by pinning the host's verified iroh Endpoint ID and putting each approved client ID into the host's allowlist. iroh proves possession of both device keys through QUIC/TLS. The host checks the authenticated client ID before accepting the application stream. After the full handshake, the client sends a payload-free `Hello` and waits for a payload-free `Ready` before sending its first job. The endpoint ALPN is `koel-connect/1`.

Each frame has a one-byte version (`1`), one-byte kind, four-byte big-endian payload length, and the payload. The kinds are `Hello (1)`, `Ready (2)`, `Request (3)`, `Result (4)`, and `HandlerFailed (5)`. Only request and result frames carry data, capped at 1 MiB each. The decoder checks kind, version and size before allocating a body. The payload is opaque to the transport. The client sends one request at a time on a single ordered bidirectional stream and associates each reply with that request. A failure frame carries no internal error details.

The host takes an allowlist snapshot at startup. To change it, shut down the host and restart it with the updated list and the same key. It admits up to eight active sessions, applies a 25-second async handler timeout, and expires idle app streams after 60 seconds without a request. Clients have 10 seconds for dial plus admission and 30 seconds for a job exchange. A failed or cancelled exchange can leave the job outcome unknown. Open a new session for subsequent work and let the caller decide whether to submit again. The slice has no streaming audio, resume, deduplication, QR enrollment or discovery. A relay can observe connection metadata and traffic size/timing. Request and result data travel inside endpoint-authenticated QUIC.

## Use from Munia's Rust backend

Use the `koel-connect` package with `default-features = false` to skip the CLI. Load the same `SecretKey` from protected storage on each start. Then:

1. Call `Node::bind(key, Transport::Lan { bind })` on the app's Tokio runtime. Bind to a concrete LAN address when advertising a host.
2. Call `node.serve(approved_ids, handler)`, retain the returned `Host` in managed app state, and use `host.addr()` when exchanging a locator. Await `Host::shutdown()` when disabling or reconfiguring the host.
3. Supply an async handler of the form `Fn(EndpointId, Vec<u8>) -> Future<Output = Result<Vec<u8>, HandlerError>>`. Validate an agreed audio envelope before handing it off to the existing local ASR worker. Bound work in the ASR adapter, keep blocking inference off the Tokio worker, and make cancellation cooperative.
4. The client builds an `EndpointAddr` from a pinned host ID and its locator, calls `Node::connect(addr)`, then reuses the returned `Session` through `session.request(&bytes)`. Treat `Unauthorized`, `Busy`, `Timeout` and handler failures as distinct outcomes. For an explicit relay-only trial, each side can rebind with `Transport::RelayOnly { url }` and keep the same keys and membership.

## Verification and field gates

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo check --locked --no-default-features --lib
```

The `same_identity_direct_then_forced_relay` test uses the same keys and authorization on both paths. It verifies echoed results and selected paths, including the absence of endpoint UDP sockets in relay mode. It runs an allowlisted HTTPS relay fixture bound to loopback with an ephemeral certificate trusted by the test peers. The fixture enables neither QAD nor metrics. The tests also check unknown client denial, wrong LAN host pin, sequential reuse, frame limits and malformed headers.

The next LAN gate is two physical devices on the same Wi-Fi with the uplink disconnected. Confirm both can connect with a verified pin, then capture traffic to check for local QUIC and zero external lookup, relay or port-mapper traffic. The next remote gate is a residential host and a device on 5G, using an approved HTTPS relay. Record the selected path and timings, check that disabling relay stops remote access and test a network switch and an offline host. The loopback fixture establishes relay compatibility. Field behavior, mobile lifecycles, real ASR and production relay operations are outside this proof.
