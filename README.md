# nyxid-client

Sign people in with [NyxID](https://github.com/ChronoAIProject/NyxID) and check who is calling, for
Rust servers and desktop apps.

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

For a person, `Identity::app` gives your server the ID of the app that received the person's token
if the signed identity includes `client_id`. NyxID does not send it yet, so the app is unknown
(`None`) today. For all other callers, `app` is always `None`.

- [Guide](../../docs/RUST_CLIENT.md): how to add it, what to set in NyxID, and the rules to keep
- [`examples/server.rs`](examples/server.rs): a small server with sign-in, agents and the proxy

Run its tests in this directory with `cargo test`. They need no database and no NyxID.
