# vitnum-rust

Public, MIT. The Rust client for the Vitnum evidence API (widgrensit/vitnum,
private, PolyForm Perimeter). It runs inside customers' own services, so it
stays small and dependency-light.

## Rules

- Public repo: no secrets, no lab or personal details, nothing from the
  private vitnum repo except the documented HTTP contract.
- Follow the server's contract (`POST /v1/events`): event ids are stable
  across retries so a retry never records an event twice; content goes as a
  hash by default and never as plain personal data.
- The key never appears in any `Debug` or `Display` output; tests check it.
  No logging.
- Redirects are never followed. TLS failures are not retried.
- `canonical` and `commitment` must give the same bytes as the other Vitnum
  clients; `tests/vectors.json` is shared and must not be edited here.
- Runtime dependencies: reqwest (rustls), tokio, serde, serde_json, hmac,
  sha2, getrandom and rustls (to recognise TLS errors). Add another only with
  a reason in the PR.
- `rust-version` is the lowest Rust the locked dependencies allow; CI tests it.
  Lower bounds in Cargo.toml are versions the code was tested with
  (serde_json 1.0.55 is the first with `float_roundtrip` that builds).
- Every change goes through a PR with fmt, clippy, tests, docs and cargo-deny
  green (`ci-ok` sums up every CI job). Publishing to crates.io is done by
  hand, not from CI: bump `version` in Cargo.toml in a PR before each publish,
  so the published version matches the release tag.
