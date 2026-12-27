# KoelRelay

KoelRelay is a Rust library for sending a bounded request and reply between
paired devices. Use it when a client app needs to ask a trusted device to run
a job, such as transcribing a short audio clip on a desktop host. It uses iroh
for endpoint-authenticated QUIC over a direct LAN socket or an explicitly
configured HTTPS relay. Your app decides which devices to trust and supplies
the job handler. The included CLI echoes synthetic text so you can try the
transport without a model or a relay.

KoelRelay is a developer preview. The Rust API and wire format may change in
later 0.x versions. Use synthetic data for evaluation.

## Get the CLI

### From a release

Open [GitHub Releases](https://github.com/koelony/koel-relay/releases) and
choose an archive under **Assets**. Builds with binaries provide Apple silicon
macOS and Linux x64 `.tar.gz` archives and a Windows x64 `.zip`. Releases
with only GitHub's source archives need to be built from source.

Download `SHA256SUMS` from the same release. Compare the archive's SHA-256
with its entry before extracting. On macOS use `shasum -a 256 <archive>`, on
Linux use `sha256sum <archive>`, and in PowerShell use
`Get-FileHash <archive> -Algorithm SHA256` (replace `<archive>` with the file
name). Open a terminal in the extracted folder and use `./koel-relay --help`
or `& .\koel-relay.exe --help` in PowerShell.

The macOS binary lacks Developer ID signing and notarization. If Gatekeeper
blocks the verified download on first run, follow [Apple's instructions](https://support.apple.com/en-us/102445)
to approve this executable in **System Settings → Privacy & Security →
Open Anyway**, then rerun it in Terminal. You can also build from source.

### From source

Install [Rustup](https://rustup.rs/) and the platform C toolchain (Xcode
Command Line Tools on macOS, a C compiler on Linux or MSVC C++ Build Tools on
Windows). Rustup uses the toolchain pinned in the checkout.

```sh
git clone https://github.com/koelony/koel-relay.git
cd koel-relay
cargo build --locked --bin koel-relay
```

For a reproducible build, check out the tag or full commit SHA you want before
building. The binary is `target/debug/koel-relay` or
`target\debug\koel-relay.exe` on Windows.

## Try a local echo

Open two terminals in the extracted release directory or source checkout.
In the first terminal, use the path for your binary and generate two
temporary identities. Windows users can follow the [PowerShell echo](https://github.com/koelony/koel-relay/blob/main/docs/integration/windows.md#try-the-cli)
on GitHub.

```sh
bin="$PWD/koel-relay" # From source, use "$PWD/target/debug/koel-relay".
scratch="$(mktemp -d)"
host_id="$("$bin" id "$scratch/host.key")"
client_id="$("$bin" id "$scratch/client.key")"
printf 'Host ID: %s\nClient key file: %s\n' "$host_id" "$scratch/client.key"

"$bin" serve --identity "$scratch/host.key" \
  --allow "$client_id" --bind 127.0.0.1:40123
```

In the second terminal, use the same binary and paste the printed host ID and
client key path.

```sh
bin="$PWD/koel-relay" # From source, use "$PWD/target/debug/koel-relay".
host_id='PASTE_HOST_ID'
client_key='PASTE_CLIENT_KEY_PATH'
"$bin" request --identity "$client_key" \
  --host "$host_id" --bind 127.0.0.1:0 --addr 127.0.0.1:40123 \
  --message 'synthetic speech'
```

Expect `synthetic speech` and `path=Some(Direct)`. Press Ctrl-C in the first
terminal to stop the host. For two LAN devices, generate and retain the private
key on each device, verify the public IDs out of band and use each device's
LAN address. Both peers can also use `--relay https://relay.example.org/` in
place of `--bind` and `--addr`. Supply your approved iroh relay URL.

## Embed the library

Add KoelRelay as a Git dependency. Replace the placeholder with a reviewed
commit SHA. Disable default features when you only need the library.

```toml
[dependencies]
koel-relay = { git = "https://github.com/koelony/koel-relay.git", rev = "REPLACE_WITH_REVIEWED_COMMIT_SHA", default-features = false }
```

Import `koel_relay`, bind a `Node` with the device key and transport, and
serve a handler with the allowed client IDs. The client pins the host ID,
opens a `Session` and calls `request`. The
[desktop host example](https://github.com/koelony/koel-relay/tree/main/examples)
shows how to attach a handler. The [transport guide](https://github.com/koelony/koel-relay/blob/main/docs/transport.md)
covers live admission updates, optional short-code pairing on LAN and
the gateway that streams from devices to a local service.
The [KoelRelay docs site](https://koelony.com/relay/docs/) has platform guides.

## What to expect

Automated tests cover direct QUIC, forced HTTPS relay, peer admission,
request and result bounds, malformed frames and short pairing. The release
workflow runs the local echo with each packaged platform binary. The CLI
uses explicit addresses and manual approval. The application handles
discovery, pairing UI, protected key storage, model inference and retry policy.
Passing the local echo verifies the transport and synthetic handler. Real
on-device or cross-network workloads need their own integration tests.

[MIT License](https://github.com/koelony/koel-relay/blob/main/LICENSE).
KoelRelay uses [iroh](https://github.com/n0-computer/iroh/tree/v1.5.0) by
Number 0. Binary archives bundle third-party notices. See
[Contributing](https://github.com/koelony/koel-relay/blob/main/CONTRIBUTING.md)
and [Security](https://github.com/koelony/koel-relay/blob/main/SECURITY.md).
