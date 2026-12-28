# nyxid-api

Manage NyxID from native Rust or a web page. Sign in with
[nyxid-client](../nyxid-client/README.md) and give this crate your transport
and the caller’s credential. The generated code is checked in, so building a
consumer requires neither the API server nor a generator.

```rust
use nyxid_api::{Client, Credential, Error, Secret, Transport};

async fn key_names(root: &str, http: impl Transport + 'static, token: Secret)
    -> Result<Vec<String>, Error>
{
    let api = Client::new(root, http, Credential::Bearer(token))?;
    let reply = api.list_api_keys(&Default::default()).await?;
    Ok(reply.body.keys.into_iter().map(|key| key.name).collect())
}
```

See [the guide](../../docs/RUST_API.md) for caller restrictions, creation
retries, transport requirements and regeneration.
