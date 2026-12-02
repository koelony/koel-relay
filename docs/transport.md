# Transport and pairing

KoelRelay moves opaque request and result bytes between authenticated devices.
The host application supplies the handler, such as a local speech model adapter.
An iroh relay forwards encrypted traffic and can observe endpoint metadata,
connection timing and traffic sizes.

| Policy | Configuration | Behavior |
| --- | --- | --- |
| Direct LAN | `Transport::Lan { bind }` with a concrete UDP bind address and a known peer IP and port | Direct QUIC. Relay transport, external address lookup and port mapping are disabled. |
| Explicit relay only | `Transport::RelayOnly { url }` on both sides | Only the configured HTTPS iroh relay is used. Direct IP sockets and QUIC address discovery are disabled. |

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
   `Node::serve(approved_ids, handler)`. The host takes a snapshot at startup.
   To add or revoke a client, call `Host::shutdown()` and restart with the same
   key and the updated allowlist. All existing sessions are closed on shutdown.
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
ID. The application verifies the pairing request and updates the shared
`ApprovedClients` set. The host checks this set when admitting each new
application connection. Removing an ID leaves existing sessions open. Munia Dev
Relay also checks the current allowlist before each speech job starts inference,
including jobs that waited in the queue.

Use stable identities and the same application approval when changing transport
policies. The preview CLI uses manual approval and explicit locators. Built-in
QR enrollment for the library and CLI, discovery and automatic handover between
policies are future work. Munia Dev Relay implements QR v2 enrollment at the
application layer. The phone scans the host locator, public ID and short-lived
token, then requests approval on the Mac over the LAN pairing connection.

## Version 1 wire format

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
