# vitnum

Rust client for [Vitnum](https://vitnum.eu)'s evidence API: send AI events and
keep the receipts.

Pre-release. The API follows the Vitnum server and may change before 1.0.

## Install

```toml
[dependencies]
vitnum = "0.2"
```

Needs Rust 1.88 or later and a Tokio runtime.

## Send an event

```rust
use std::time::SystemTime;
use vitnum::{Client, Content, Event};

let client = Client::builder("https://vitnum.example.eu")
    .key_env("VITNUM_KEY")
    .build()?;

let mut event = Event::new(vitnum::new_event_id(), "claims-triage", "model.call", SystemTime::now());
event.content = Content::Hash(vitnum::commitment_of(&commitment_key, &content)?);

let receipt = client.send(&event).await?;
println!("{} {}", receipt.sequence_num, receipt.event_hash);
```

With `key_env` (the default, reading `VITNUM_KEY`) the key is read for each
send and not kept in the client. `content` is `Content::None` (only the fact
that the event happened is recorded), `Content::Payload` (sent as it is) or
`Content::Hash`.

## Numbered sources

A chain shows what reached the server, not what was sent. Send through a
`NumberedSource` and the server can tell an event that was lost from one
that never happened:

```rust
use vitnum::NumberedSource;

let source = NumberedSource::new(client, "claims-triage");
let receipt = source.send(&event).await?;
// ...
source.close().await?;
```

The source makes a random id and numbers each event 1, 2, 3 and so on. A
retry with the same `event_id` keeps its number. A number whose event the
server refused (a 4xx) is sent again as `vitnum.refused`, so the chain shows
a refusal there and not a gap. When the AI system has a heartbeat interval,
which each receipt carries, the source sends `vitnum.heartbeat` after that
long without an event; one that does not arrive is sent again with the same
number. `close` sends what still waits, then `vitnum.source_closed`. Drop it
without closing and the server reports the source silent.

Kinds starting `vitnum.` are the source's own and are refused in `send`. One
source sends for one AI system; make one per system.

## Content as a commitment

`commitment(key, bytes)` is the HMAC-SHA256 of the bytes under a key of at
least 32 bytes that you keep. `commitment_of(key, value)` hashes the RFC 8785
canonical form of a JSON value, so anyone with the key and their own copy of
the content can recompute it in any language.

## Retries, redirects and TLS

Busy answers, timeouts and lost connections are retried with the same body, so
an event is never recorded twice, until the deadline (10 s by default) runs
out; redirects are not followed. When no receipt comes back the error is
`Error::Unavailable`, with a reason such as `status_503`, `timeout`,
`connection` or `tls` and the underlying error as its `source()`.

The URL must be `https` except on loopback, and the system's CA store is
trusted unless `add_root_pem` names a private CA. An `https` URL uses the
proxy named by `HTTPS_PROXY`, `ALL_PROXY` and `NO_PROXY` (upper or lower case)
or, on macOS and Windows, the system settings; only `http` and `https`
proxies are supported. A loopback `http` URL never uses a proxy, so the key is
never sent in clear text to one.

Response bodies are read up to 64 KiB. The default `float_roundtrip` feature
makes serde_json parse JSON text to the nearest double, as other languages
do; without it `commitment_of` over parsed JSON can differ from the other
Vitnum clients.

## Personal data

Never put personal data in `event_id`, `kind`, `trace_id` or
`parent_event_id`: they are hashed into the chain in the clear.

## Licence

MIT. The Vitnum server is a separate product with its own licence.
