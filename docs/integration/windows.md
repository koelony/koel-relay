# Use KoelRelay on Windows

## Try the CLI

Open two PowerShell windows in the extracted release directory or source
checkout. In the first, use the path for your binary:

```powershell
$bin = (Resolve-Path '.\koel-relay.exe').Path
# From source, use (Resolve-Path '.\target\debug\koel-relay.exe').Path.
$scratch = Join-Path $env:LOCALAPPDATA ("koel-relay-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $scratch | Out-Null
$hostKey = Join-Path $scratch 'host.key'
$clientKey = Join-Path $scratch 'client.key'
$hostId = & $bin id $hostKey
$clientId = & $bin id $clientKey
Write-Host "Host ID: $hostId"
Write-Host "Client key file: $clientKey"
& $bin serve --identity $hostKey --allow $clientId --bind '127.0.0.1:40123'
```

In the second, set `$bin` to the same binary path and paste the printed values.

```powershell
$bin = (Resolve-Path '.\koel-relay.exe').Path
$hostId = 'PASTE_HOST_ID'
$clientKey = 'PASTE_CLIENT_KEY_PATH'
& $bin request --identity $clientKey --host $hostId --bind '127.0.0.1:0' --addr '127.0.0.1:40123' --message 'synthetic speech'
```

The reply is `synthetic speech` and the diagnostic is `path=Some(Direct)`.
Press Ctrl-C in the first terminal to stop the host.

## Test an embedded host

Use Rustup with the MSVC toolchain and Visual Studio Build Tools with the
Desktop development with C++ workload. The same [Rust host example](../../examples/desktop_host.rs)
runs on Windows. The following PowerShell commands use your user profile
for the temporary keys. Keep its files accessible only to your account.

```powershell
cargo build --locked --bin koel-relay --example desktop_host
$bin = '.\target\debug\koel-relay.exe'
$scratch = Join-Path $env:LOCALAPPDATA ("koel-relay-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $scratch | Out-Null
$hostKey = Join-Path $scratch 'host.key'
$clientKey = Join-Path $scratch 'client.key'
$hostId = & $bin id $hostKey
$clientId = & $bin id $clientKey
Write-Host "Host ID $hostId"
Write-Host "Client key file $clientKey"
& '.\target\debug\examples\desktop_host.exe' --identity $hostKey --allow $clientId --bind '127.0.0.1:40123'
```

In a second terminal, use the printed path and verified ID.

```powershell
$hostId = 'PASTE_VERIFIED_HOST_ID'
$clientKey = 'PASTE_CLIENT_KEY_PATH'
& '.\target\debug\koel-relay.exe' request --identity $clientKey --host $hostId --bind '127.0.0.1:0' --addr '127.0.0.1:40123' --message 'synthetic speech'
```

The example reports `received 16 bytes` and the client prints
`path=Some(Direct)`. Ctrl-C stops the host. For an app, protect the user's
device key with Windows user-scoped storage and keep the `Host` handle in app
state until shutdown.

## External llama.cpp adapter

The example's synthetic handler marks where your app can call a separate
`llama-server` process. Use a build and model that explicitly support audio
input. Bind the model server to loopback and configure its address on the
host. Pin the model and server revisions for a reproducible test. The following
adapter is a design sketch; the cross-device relay test used a Windows client
and a Mac model host.

1. Validate the complete WAV on the KoelRelay host. Apply the app's sample
   format and duration limits within KoelRelay's 1 MiB request cap.
2. Use the endpoint supported by your model server. For the Qwen3-ASR
   example below, send the WAV as `input_audio` through
   `/v1/chat/completions`. A server exposing `/v1/audio/transcriptions` can
   instead receive a multipart `file` and model field and return a `text` field.
   Smoke-test your exact endpoint locally first.
3. In the async handler, limit concurrent model jobs, read the HTTP response
   with a byte cap and use an HTTP timeout below KoelRelay's 210-second handler
   limit. Parse the transcript and return its UTF-8 bytes. Map errors to
   `HandlerError`; keep server diagnostics on the host.

This PowerShell probe illustrates the JSON shape used by Koelony's
[Qwen3-ASR GGUF example](https://github.com/koelony/qwen3-asr-cantonese-hk#quick-start-llamacpp--gguf).
Use a short synthetic WAV and an already running audio-capable server.

```powershell
$wav = [IO.File]::ReadAllBytes((Resolve-Path '.\sample.wav'))
$payload = @{
  messages = @(@{
    role = 'user'
    content = @(@{
      type = 'input_audio'
      input_audio = @{ data = [Convert]::ToBase64String($wav); format = 'wav' }
    })
  })
  temperature = 0
} | ConvertTo-Json -Depth 8
$answer = Invoke-RestMethod -Uri 'http://127.0.0.1:8180/v1/chat/completions' -Method Post -ContentType 'application/json' -Body $payload -TimeoutSec 20
$answer.choices[0].message.content
```

Qwen3-ASR may prefix the result with `language …<asr_text>`. Extract the
transcript after that marker for callers that expect plain text.
