# nyxid-client

Sign people in with [NyxID](https://github.com/ChronoAIProject/NyxID) and check who is calling, for
Rust servers, desktop apps and web pages.

```rust,ignore
use nyxid_client::{InMemory, NyxId, Service, identity_token};

let nyxid = NyxId::new("https://nyx-api.example.com")?;
let service = Service {
    id: "the id of your catalog service".into(),
    audience: "https://app.example.com".into(),
};

// In a request that came through NyxID's proxy:
if let Some(token) = identity_token(&headers)? {
    let caller = nyxid
        .identity(&[service], token)
        .await?
        .once(&seen)
        .await?;
    match caller.person() {
        Some(person) => println!("the person {person}"),
        None => println!("{:?} with the account {}", caller.caller, caller.subject),
    }
}
```

To receive the OAuth app ID in `Identity::app`, ask a platform administrator to enable
[`identity_include_principal` and `identity_include_client`](../../docs/SECURITY.md#principal-claims)
on your catalog service. Both default to false. The ID names the app that received the person's
access token. `app` is `None` if either setting is off, the app is unknown, or the caller is
not a person.

- [Guide](../../docs/RUST_CLIENT.md): how to add it, what to set in NyxID, and the rules to keep
- [`examples/server.rs`](examples/server.rs): a small server with sign-in, agents and the proxy

For [web pages](../../docs/RUST_CLIENT.md#in-a-web-page), disable the default features and enable
`browser` and `rust-crypto`. Supply a `Transport` that uses `on_page` to run Fetch locally.
`NyxId` and its futures stay `Send`. The `browser` feature has no effect on native builds.

For [short codes and QR codes](../../docs/RUST_CLIENT.md#sign-in-with-a-short-code-or-qr-code),
enable `device-sign-in`. Use `request_device` to let the person choose their grant or
`request_agent_key` to accept only a restricted credential.

Run its tests in this directory with `cargo test`. They need no database and no NyxID.

For the browser tests, install the `wasm32-unknown-unknown` target and Node. Install
`wasm-bindgen-test-runner` from `wasm-bindgen-cli` at the `wasm-bindgen` version in `Cargo.lock`.

```sh
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner WASM_BINDGEN_TEST_TIMEOUT=90 \
  cargo test --locked --target wasm32-unknown-unknown --no-default-features \
  --features browser,rust-crypto,device-sign-in --test browser --test device
```
