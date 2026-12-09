# Transport and pairing

KoelRelay moves opaque request and result bytes between authenticated devices.
The host application supplies the handler, such as a local speech model adapter.
An iroh relay forwards encrypted traffic and can observe endpoint metadata,
connection timing and traffic sizes.

| Policy | Configuration | Behavior |
| --- | --- | --- |
| Direct LAN | `Transport::Lan { bind }` with a concrete UDP bind address and a known peer IP and port | Direct QUIC. Relay transport, external address lookup and port mapping are disabled. |
| Relay and UDP | `Node::bind_multipath(secret, url, bind)` | The endpoint can make first contact over the relay and use direct QUIC when available. |
| Explicit relay only | `Transport::RelayOnly { url }` on both sides | Only the configured HTTPS iroh relay is used. Direct IP sockets and QUIC address discovery are disabled. |

Both peers need UDP enabled for path migration. The multipath API uses the configured
relay for QUIC address discovery on UDP 7842 and keeps the relay available if direct
traffic stops working. Give `Node::connect` the host key and relay URL, plus any verified
direct locators you already have. By default this API logs selected path changes and elapsed
time via `tracing` without logging locators or endpoint IDs.

## UDP segmentation offload

`Node::bind` enables UDP segmentation offload (GSO) where supported. On a
virtual LAN interface that drops batched outgoing datagrams, small requests
can succeed while larger uploads time out. Disable batching on the sending
endpoint when binding it, for example on the Android emulator:

```rust
use koel_relay::{Node, NodeOptions};

let options = NodeOptions { segmentation_offload: false };
let node = Node::bind_with_options(secret, transport, options).await?;
```

This is a local socket setting. Peers can choose it independently.

## Approve the peers

1. Generate a `SecretKey` once per device, persist it in protected storage and
   exchange only the public Endpoint IDs over an authenticated channel. Store
   the verified Host ID on the client. Treat a socket address or relay URL as
   a locator.
2. Put every approved client ID in the host allowlist passed to
   `Node::serve(approved_ids, handler)`. Call `Host::replace_clients(&approved_ids)`
   to update admission and close connections for removed clients. Call it on
   each listener when they share an allowlist.
3. For relay mode, choose an approved iroh relay that accepts both endpoint
   IDs and use the same HTTPS URL on both peers. HTTPS authenticates the relay
   hostname against embedded WebPKI roots. Endpoint-authenticated QUIC inside
   the relay proves the host pin and the client identity. The host still
   performs its own allowlist check before accepting a request.
4. Build an `EndpointAddr` using the verified Host ID and the relevant
   `with_ip_addr(addr)` or `with_relay_url(url)` method. Await
   `Node::connect(addr)` before sending content. Send a request through
   `Session::request(&bytes)`. `Session::selected_path()` can report the
   observed path for a test.

For request-to-connect pairing on direct LAN, use
`Node::serve_with_pairing(approved_clients, pairing, handler)`. It registers
the application's pairing handler under `koel-relay/pair/1` on the same
socket. The client calls `Node::connect_pairing(addr)` with the pinned host
ID. The application verifies the pairing request. Update admission through
`Host::replace_clients` after the application's approval. Applications can
still check their current policy before running queued work.

## Short pairing on LAN

An application can offer a short-lived, 12-character code to help a user
retrieve the host ID, port, display name and an application-issued approval
token. Generate a fresh `short_pairing::Code` with `Code::generate` and display
`Code::grouped()` only to the person pairing. Open a temporary
`short_pairing::Listener` with an expiry and a callback that supplies only the
current offer. The client parses the code and calls `short_pairing::resolve`
with the lookup address supplied separately. Lookup accepts private IPv4 or
shared address space with a routable socket on the local network.

Use the returned ID to pin the actual host and complete the application's
approval flow. The code gates lookup. The application still validates the token,
gets approval and grants the client ID. Close the lookup listener when the
offer is withdrawn. Keep active codes and tokens out of logs.

The preview CLI uses manual approvals and explicit locators. Applications own
discovery and pairing UI. The multipath policy can change network paths on the same session.

## Version 1 wire format

This is the current developer-preview format. It may change in later 0.x versions.

The full QUIC handshake completes before application admission. The host
checks the authenticated client ID, reads an empty `Hello`, and sends an empty
`Ready`. The client waits for `Ready` before its first request.

| Field | Encoding |
| --- | --- |
| Version | 1 byte, value `1` |
| Kind | 1 byte, `Hello (1)`, `Ready (2)`, `Request (3)`, `Result (4)`, `HandlerFailed (5)` |
| Length | 4 bytes, big-endian |
| Payload | Request or result bytes, at most 1 MiB each. Other kinds have length zero. |

The decoder checks kind, version and size before allocating the body. One
bidirectional stream carries ordered request/result pairs. The client submits
one request at a time, with no automatic retry or resume. The host allows up
to eight active sessions, gives handlers 210 seconds, allows 120 seconds to read the next request,
and allows 30 seconds to write a response.
The client allows 10 seconds for connection and admission and 240 seconds for
a request. If a request times out or is cancelled, the result may be unknown.
Open a new session and let the caller decide whether to submit again.

## Migration from the POC package name

The original POC revision `bca0cce1b6264c69a7c012924eeb16b15f36bf05` uses Git
package `koel-connect` and Rust import `koel_connect`. Keep those names for
consumers that still pin that revision.

On a preview revision, use the `koel-relay` Git package and `koel_relay` import.
Update the Git pin, dependency name, imports and consumer lockfile together.

```toml
koel-relay = { git = "https://github.com/koelony/koel-relay.git", rev = "REPLACE_WITH_REVIEWED_COMMIT_SHA", default-features = false }
```

`koel-connect/1` remains the QUIC ALPN deliberately so old POC peers can
negotiate the same wire protocol with the renamed preview. Package names
are resolved by Cargo independently of the ALPN. Device keys, the frame
format and the pairing policy carry across the rename.

### Local relay CA

In a debug build enable the Cargo feature `dev-relay-ca` and call
`Node::bind_dev_relay(secret, url, ca_der)` with the DER bytes of your local
CA. To tune the transport, pass the same arguments and a `NodeOptions` value
to `Node::bind_dev_relay_with_options`. The three-argument helper uses the
default node options. Convert a PEM CA with `openssl x509 -in ca.pem -outform DER -out ca.der`.
The relay certificate must cover the host or IP in the HTTPS URL. Trust applies
only to that node. Builds without debug assertions omit this API.
