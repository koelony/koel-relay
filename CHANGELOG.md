# Changelog

## Unreleased

- Adds a gateway that carries byte streams from devices to one service on the
  host's computer: `koel-relay gateway`, `Node::serve_gateway` and
  `Node::connect_gateway`. The service decides who may open a stream.

## 0.1.0

KoelRelay is a Rust library and a small CLI for authenticated requests between
paired devices over direct QUIC or an explicitly configured iroh relay.
This developer preview can change its API and wire format in later 0.x versions.

- Builds the synthetic echo CLI for Apple silicon macOS, Linux x64
  (Ubuntu 24.04 runner), and Windows x64. The archives include licenses,
  and `SHA256SUMS` lets you verify each download. The macOS build is not
  Developer ID signed or notarized.
- Adds live host admission updates through `Host::replace_clients`, which
  disconnects removed clients while preserving other connections.
- Adds optional short pairing codes for apps on LAN. The CLI still uses
  explicit endpoint IDs and addresses.

See the [quick start](https://github.com/koelony/koel-relay#try-a-local-echo)
to try the echo or the [docs](https://koelony.com/relay/docs/) to embed the
library. Rust consumers can pin the release's Git commit.

## 0.1.0-preview.1

Initial [source-only developer preview](https://github.com/koelony/koel-relay/releases/tag/v0.1.0-preview.1).
