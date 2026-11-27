# Android client with Kotlin and Rust/JNI

The developer test ran the Rust endpoint inside an Android APK. It sent a
prerecorded 16 kHz mono PCM16 WAV over the forced relay path and displayed the
expected transcript from the Mac host. The live microphone-to-transcript
test remains open. This guide shows the integration boundary for your own app.

## Initialize system DNS in JNI

On Android, iroh 1.5.0 needs the application context to read the configured
DNS servers. A Kotlin HTTPS probe can succeed while Rust relay registration
times out if the native resolver uses fallback nameservers. Initialize once
before building a `Node`. Skip the explicit iroh initializer if your Android
glue already initializes `ndk_context`.

For a JNI bridge, build a Rust `cdylib` with `koel-relay` from a reviewed Git
commit and `default-features = false`. The example below also uses
`iroh = { version = "=1.5.0", default-features = false, features = ["tls-ring"] }`
and `jni = "0.21"`. Package the native library in the APK for each ABI you
support. Add the `android.permission.INTERNET` manifest permission.

```kotlin
package com.example.relay

import android.content.Context

object RelayNative {
    init { System.loadLibrary("relay_jni") }
    external fun init(context: Context)
}
```

Call `RelayNative.init(applicationContext)` from `Application.onCreate()`.
Keep this initialization ahead of any worker that can create a Rust endpoint.
The following sketch assumes this bridge owns `ndk_context` initialization.

```rust
#[cfg(target_os = "android")]
mod android {
    use std::{ffi::c_void, sync::Mutex};
    use jni::{JNIEnv, objects::{GlobalRef, JObject}};

    static APP_CONTEXT: Mutex<Option<GlobalRef>> = Mutex::new(None);

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_example_relay_RelayNative_init(
        mut env: JNIEnv<'_>,
        _receiver: JObject<'_>,
        application: JObject<'_>,
    ) {
        if let Err(error) = initialize(&env, application) {
            let _ = env.throw_new("java/lang/IllegalStateException", error.to_string());
        }
    }

    fn initialize(env: &JNIEnv<'_>, application: JObject<'_>) -> jni::errors::Result<()> {
        let mut initialized = APP_CONTEXT.lock().expect("JNI initialization lock");
        if initialized.is_some() {
            return Ok(());
        }
        let vm = env.get_java_vm()?;
        let context = env.new_global_ref(application)?;

        // The JVM and the stored global reference remain valid for the process lifetime.
        unsafe {
            iroh::dns::install_android_jni_context(
                vm.get_java_vm_pointer().cast::<c_void>(),
                context.as_obj().as_raw().cast::<c_void>(),
            );
        }
        *initialized = Some(context);
        Ok(())
    }
}
```

For iroh's signature and pointer lifetime requirements, see the
[pinned DNS implementation](https://github.com/n0-computer/iroh/blob/v1.5.0/iroh-dns/src/dns.rs#L42).

## Record and submit a job

1. Request `RECORD_AUDIO` at runtime in a foreground screen. Limit the
   recording, then encode the app's agreed WAV format. The cross-device
   test used one canonical 16 kHz mono PCM16 little-endian WAV of up to
   15 seconds. The transport accepts at most 1 MiB of request bytes.
2. Keep the device key in protected app storage and the approved Host
   Endpoint ID in pairing state. The Host and relay each apply their own
   allowlist. Use the verified HTTPS relay hostname with normal TLS checks.
3. From a Rust async worker, bind and connect. Marshal the UTF-8 result or an
   error back to Kotlin and update the originating recording on the UI
   thread. Do not log audio, transcripts or keys. On a timeout or missing
   result, let the user decide whether to submit again.

```rust
use koel_relay::{EndpointAddr, EndpointId, Error, Node, RelayUrl, SecretKey, Transport};

async fn submit(
    key: SecretKey,
    approved_host: EndpointId,
    url: RelayUrl,
    wav: &[u8],
) -> Result<Vec<u8>, Error> {
    let node = Node::bind(key, Transport::RelayOnly { url: url.clone() }).await?;
    let target = EndpointAddr::new(approved_host).with_relay_url(url);
    let result = match node.connect(target).await {
        Ok(mut session) => session.request(wav).await,
        Err(error) => Err(error),
    };
    node.close().await;
    result
}
```

The snippet opens one session for a job. An app can retain the node and
session for sequential requests and close them when its connection ends.
[Transport and pairing](../transport.md)
