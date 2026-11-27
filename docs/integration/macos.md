# Embed a host on macOS

The runnable [desktop host example](../../examples/desktop_host.rs) embeds
KoelRelay in a small Rust process. Its handler returns the number of bytes
received. Build from a checkout with Rustup and the Xcode command line tools.

```sh
cargo build --locked --bin koel-relay --example desktop_host
bin="$PWD/target/debug/koel-relay"
scratch="$(mktemp -d)"
host_id="$("$bin" id "$scratch/host.key")"
client_id="$("$bin" id "$scratch/client.key")"
printf 'Host ID: %s\nClient key file: %s\n' "$host_id" "$scratch/client.key"
target/debug/examples/desktop_host --identity "$scratch/host.key" \
  --allow "$client_id" --bind 127.0.0.1:40123
```

In a second terminal, run the [README request command](../../README.md#install-and-try-it)
using the printed values. The sample returns `received 16 bytes` for
`synthetic speech`. Ctrl-C stops the host.

## Connect the app and its local model

For a Tauri or other Tokio-based app, load a stable device key from macOS
Keychain and use `SecretKey::from_bytes`. Bind a `Node` with the transport
chosen in settings, then call `node.serve(approved_ids, handler)`. Keep the
returned `Host` in app state, share its public locator via `host.addr()`,
and await `Host::shutdown()` on disable or reconfiguration.

The handler takes the authenticated `EndpointId` and owned request bytes.
Return `Result<Vec<u8>, HandlerError>` from its async future. For a whole-clip
speech integration, validate the agreed WAV format and duration before
handing decoded audio to the local engine. Warm the model separately, bound
the work queue and run blocking inference off the Tokio worker. Dropping an
async handler does not abort work already running in `spawn_blocking`;
connect the app's cancellation to the model worker if it supports it.
Return UTF-8 transcript bytes to the originating session.

An earlier Munia POC used its built-in Whisper engine on Apple Silicon,
with a 16 kHz mono PCM16 WAV request and a UTF-8 result. The library defines
the frame bounds and authorization. The app defines that speech contract.
[Pairing and trust boundary](../transport.md)
