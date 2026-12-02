# KoelRelay

KoelRelay is a **developer preview** for sending bounded requests between paired
devices. The Rust library uses iroh 1.5.0 for authenticated QUIC over a direct
LAN socket or an explicitly configured HTTPS relay. Applications supply the job
handler and decide which devices to trust. The CLI uses a synthetic echo handler.

## Install and try it

Build from a checkout with [rustup](https://rustup.rs/) and the platform C
toolchain. The checkout pins Rust 1.98.1. Windows requires the MSVC C++ build
tools. On macOS, install the Xcode command line tools.

```sh
cargo build --locked
# Optional, for a koel-relay executable on PATH
cargo install --locked --path .
```

Generate two independent identities. These commands use a POSIX shell and run
both peers on one machine. For PowerShell, see the [Windows guide](docs/integration/windows.md).

```sh
bin="$PWD/target/debug/koel-relay"
scratch="$(mktemp -d)"
host_id="$("$bin" id "$scratch/host.key")"
client_id="$("$bin" id "$scratch/client.key")"
printf 'Host ID: %s\nClient key file: %s\n' "$host_id" "$scratch/client.key"

"$bin" serve --identity "$scratch/host.key" \
  --allow "$client_id" --bind 127.0.0.1:40123
```

In a second terminal in the checkout, set the two values printed above.

```sh
host_id='PASTE_VERIFIED_HOST_ID'
client_key='/path/to/client.key'
target/debug/koel-relay request --identity "$client_key" \
  --host "$host_id" --bind 127.0.0.1:0 --addr 127.0.0.1:40123 \
  --message 'synthetic speech'
```

Expect `synthetic speech` and `path=Some(Direct)`. Stop the host with Ctrl-C.
For separate LAN devices, generate the key for each device locally. Confirm
the public IDs out of band, bind each peer to its own LAN IP and give the
client the socket address printed by the host. Keep each key file private and
reuse it on that device.

## Use a relay or embed the library

Both peers can opt in with `--relay https://relay.example.org/` in place of
`--bind` and `--addr`. Use an approved iroh relay with a certificate trusted by
the bundled WebPKI roots. The relay and the application host have separate
admission checks. [Transport, pairing and wire compatibility](docs/transport.md)

Use the Git package `koel-relay` with `default-features = false` and a full release
commit SHA. Import it as `koel_relay` in Rust. For virtual LAN interfaces that drop batched UDP datagrams, see the
`Node::bind_with_options` example in the transport guide. Choose a guide for your target.

- [macOS and an embedded local ASR model](docs/integration/macos.md)
- [Windows and an external llama.cpp model server](docs/integration/windows.md)
- [Android Kotlin and Rust/JNI](docs/integration/android.md)

The planned [KoelRelay docs site](https://koelony.com/relay/docs/) is pending
publication. The guides above are available directly in this repository.

## What has been verified

- The automated smoke tests cover direct and forced HTTPS relay routing with
  the same identities, admission, request/result bounds and malformed headers.
- A prior developer test used a private relay for Android and Windows clients
  submitting prerecorded WAVs to a Mac running real local Whisper inference.
  The Android app displayed the expected transcript using the Rust relay path.
  The Windows client also confirmed unauthorized Host admission was blocked.
- A physical Xperia recorded microphone audio and displayed the transcript
  over direct Wi-Fi LAN. Munia Dev Relay on the Mac sent the audio to its
  configured PC Speech server. This microphone test covered direct LAN only.
  Off-home cellular and forced HTTPS relay with live microphone audio remain
  untested, as do two-device offline LAN and a Windows-hosted model over relay. KoelRelay is intended for development use with synthetic data.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo check --locked --no-default-features --lib
```

[MIT License](LICENSE). KoelRelay uses [iroh](https://github.com/n0-computer/iroh/tree/v1.5.0)
by Number 0, licensed under MIT or Apache-2.0. Dependencies retain their own
licenses. For feedback, use [GitHub Issues](https://github.com/koelony/koel-relay/issues).
See [Security](SECURITY.md) for private vulnerability reports.
