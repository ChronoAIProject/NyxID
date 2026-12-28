#[cfg(test)]
use super::url_validation::is_private_or_internal_ip;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};

use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::DownstreamService;

mod mounted;
mod public_specs;
use public_specs::PublicSpecCache;

const OPENAPI_PROBE_PATHS: &[&str] = &[
    "/openapi.json",
    "/swagger.json",
    "/docs/openapi.json",
    "/.well-known/openapi",
    "/openapi.yaml",
    "/openapi.yml",
];

const ASYNCAPI_PROBE_PATHS: &[&str] = &["/asyncapi.json", "/.well-known/asyncapi"];
const SCALAR_SCRIPT_URL: &str =
    "https://cdn.jsdelivr.net/npm/@scalar/api-reference@1.82.1/dist/browser/standalone.js";
const SCALAR_SCRIPT_INTEGRITY: &str =
    "sha384-3llXraiLKrfG/eL4517CCzYH4wdaQ+bXhZeTcZKnEyJUu2vwIdsFBOVMa3m5lD4h";
const SPEC_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const SPEC_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_SPEC_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
const MAX_SPEC_CACHE_ENTRIES: usize = 128;
// YAML aliases and merge keys expand while a spec is converted to JSON, so the
// expanded document is bounded on its own, not only by the response size. A
// dense spec at the response limit has roughly 460k nodes. The depth is
// serde-saphyr's default, which the recursive conversion stays within on a
// 2 MiB thread stack even in debug builds.
const MAX_YAML_SPEC_NODES: usize = 1_000_000;
const MAX_YAML_SPEC_SCALAR_BYTES: usize = 2 * MAX_SPEC_RESPONSE_BYTES;
const MAX_YAML_SPEC_ANCHOR_EVENTS: usize = 250_000;
const MAX_YAML_SPEC_DEPTH: usize = 64;
const MAX_SPEC_ERROR_DETAIL_CHARS: usize = 300;
// A large YAML document can briefly use tens of MiB while it expands. Spec URLs
// can be set on user services, so only a few such parses run at once.
const MAX_CONCURRENT_YAML_PARSES: usize = 4;
const YAML_PARSE_QUEUE_WAIT: Duration = Duration::from_secs(10);

static SPEC_CACHE: LazyLock<DashMap<String, CachedSpecEntry>> = LazyLock::new(DashMap::new);
static PUBLIC_SPEC_CACHE: OnceLock<PublicSpecCache> = OnceLock::new();

pub(crate) fn configure_public_spec_cache(config: &crate::config::AppConfig) {
    PUBLIC_SPEC_CACHE.get_or_init(|| PublicSpecCache::new(config));
}

static YAML_PARSE_PERMITS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_YAML_PARSES)));
#[derive(Clone)]
pub(crate) struct FetchedSpec {
    pub value: Arc<serde_json::Value>,
    pub byte_len: usize,
    // Clones of this document share the parse, never request-specific bindings.
    pub(super) mcp_endpoints:
        Arc<std::sync::OnceLock<Option<super::mcp_service::ParsedMcpEndpoints>>>,
}

impl FetchedSpec {
    fn from_json(value: Arc<serde_json::Value>) -> Self {
        let byte_len = serde_json::to_vec(&*value)
            .expect("JSON value serializes")
            .len();
        Self {
            value,
            byte_len,
            mcp_endpoints: Default::default(),
        }
    }
}

#[derive(Clone)]
struct CachedSpecEntry {
    spec: FetchedSpec,
    expires_at: Instant,
}

// Even when the next request can retry immediately, callers queued behind
// the same failed fetch share its fallback. Cancellation only drops the lock.
#[derive(Default)]
struct SpecSlot<T> {
    cache: tokio::sync::Mutex<T>,
    failures: AtomicUsize,
}

impl<T> SpecSlot<T> {
    async fn acquire(&self) -> AppResult<tokio::sync::MutexGuard<'_, T>> {
        let seen = self.failures.load(Ordering::Relaxed);
        let guard = self.cache.lock().await;
        if self.failures.load(Ordering::Relaxed) != seen {
            return Err(AppError::BadRequest("Spec fetch failed".into()));
        }
        Ok(guard)
    }

    fn record_failure(&self) {
        self.failures.fetch_add(1, Ordering::Relaxed);
    }
}

// A local refusal and an HTTP response can both be BadRequest. Keep the
// distinction until the MCP cache has decided whether to delay the retry.
#[derive(Debug)]
enum SpecLoadError {
    Http(reqwest::StatusCode),
    Oversized,
    Invalid(AppError),
    Transient(AppError),
}

impl SpecLoadError {
    fn parse(error: AppError) -> Self {
        match error {
            AppError::BadRequest(_) => Self::Invalid(error),
            _ => Self::Transient(error),
        }
    }

    fn into_error(self) -> AppError {
        match self {
            Self::Http(status) => AppError::BadRequest(format!("Spec returned HTTP {status}")),
            Self::Oversized => AppError::BadRequest(format!(
                "Spec response exceeded the {MAX_SPEC_RESPONSE_BYTES} byte limit"
            )),
            Self::Invalid(error) | Self::Transient(error) => error,
        }
    }

    fn retry_at(&self, log_url: &str) -> Option<tokio::time::Instant> {
        match self {
            Self::Transient(_) => return None,
            Self::Http(status) => tracing::warn!(
                url = %log_url, status = status.as_u16(), "Mounted spec returned unsuccessful status"
            ),
            Self::Invalid(_) => tracing::warn!(url = %log_url, "Invalid mounted spec"),
            // The body reader logs the limit for all callers.
            Self::Oversized => {}
        }
        Some(tokio::time::Instant::now() + SPEC_CACHE_TTL)
    }
}

impl CachedSpecEntry {
    fn is_fresh(&self, now: Instant) -> bool {
        self.expires_at > now
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceDocumentationMetadata {
    pub openapi_spec_url: Option<String>,
    pub asyncapi_spec_url: Option<String>,
    pub streaming_supported: bool,
}

impl ServiceDocumentationMetadata {
    fn empty() -> Self {
        Self {
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
        }
    }
}

pub async fn discover_service_docs_for_category(
    service_category: &str,
    base_url: &str,
    explicit_openapi_spec_url: Option<String>,
    explicit_asyncapi_spec_url: Option<String>,
) -> ServiceDocumentationMetadata {
    if service_category == "internal" {
        return ServiceDocumentationMetadata::empty();
    }
    discover_service_docs(
        base_url,
        explicit_openapi_spec_url,
        explicit_asyncapi_spec_url,
    )
    .await
}

pub async fn discover_service_docs(
    base_url: &str,
    explicit_openapi_spec_url: Option<String>,
    explicit_asyncapi_spec_url: Option<String>,
) -> ServiceDocumentationMetadata {
    let openapi_spec_url = match explicit_openapi_spec_url {
        Some(url) if !url.trim().is_empty() => {
            if fetch_json_spec(&url).await.is_ok() {
                Some(url)
            } else {
                None
            }
        }
        _ => discover_spec_url(base_url, OPENAPI_PROBE_PATHS).await,
    };

    let asyncapi_spec_url = match explicit_asyncapi_spec_url {
        Some(url) if !url.trim().is_empty() => {
            if fetch_json_spec(&url).await.is_ok() {
                Some(url)
            } else {
                None
            }
        }
        _ => discover_spec_url(base_url, ASYNCAPI_PROBE_PATHS).await,
    };

    let streaming_supported = if let Some(ref openapi_url) = openapi_spec_url {
        fetch_json_spec(openapi_url)
            .await
            .ok()
            .is_some_and(|spec| detect_streaming_from_openapi(spec.as_ref()))
    } else {
        false
    } || asyncapi_spec_url.is_some();

    ServiceDocumentationMetadata {
        openapi_spec_url,
        asyncapi_spec_url,
        streaming_supported,
    }
}

pub fn is_auto_discovered_openapi_spec_url(base_url: &str, spec_url: &str) -> bool {
    is_probe_url(base_url, spec_url, OPENAPI_PROBE_PATHS)
}

pub fn is_auto_discovered_asyncapi_spec_url(base_url: &str, spec_url: &str) -> bool {
    is_probe_url(base_url, spec_url, ASYNCAPI_PROBE_PATHS)
}

/// Fetch a JSON or YAML spec from a URL using the hardened fetch path (DNS
/// pinning, response-size limit, redirect policy, 60s cache). Returns the
/// cached Arc, always as a JSON value.
pub async fn fetch_spec_json(url: &str) -> AppResult<Arc<serde_json::Value>> {
    fetch_json_spec(url).await
}

/// Like [`fetch_spec_json`] but partitions the cache by `scope` (e.g. the
/// owning `user_id`). Use this for user-supplied spec URLs so two users
/// pointing at the same private URL don't share a cached payload.
pub async fn fetch_spec_json_scoped(url: &str, scope: &str) -> AppResult<Arc<serde_json::Value>> {
    Ok(
        fetch_json_spec_internal(url, Some(scope), SpecUse::Discovery)
            .await?
            .value,
    )
}

pub(crate) async fn fetch_mcp_spec(url: &str, owner_id: &str) -> AppResult<FetchedSpec> {
    fetch_json_spec_internal(url, Some(owner_id), SpecUse::Mcp(PUBLIC_SPEC_CACHE.get())).await
}

pub async fn fetch_downstream_openapi_spec(
    service: &DownstreamService,
    proxy_base_url: &str,
) -> AppResult<serde_json::Value> {
    let spec_url = service
        .openapi_spec_url
        .as_deref()
        .ok_or_else(|| AppError::NotFound("Service has no OpenAPI spec configured".to_string()))?;

    let cached = fetch_json_spec(spec_url).await?;
    if cached.get("openapi").is_none() && cached.get("swagger").is_none() {
        return Err(AppError::BadRequest(
            "Downstream spec is not an OpenAPI or Swagger document".to_string(),
        ));
    }

    // Clone only when we need to mutate (add proxy metadata)
    let mut spec = Arc::unwrap_or_clone(cached);
    let base = proxy_base_url.trim_end_matches('/');
    let proxy_url = format!("{base}/api/v1/proxy/{}/", service.id);
    rewrite_openapi_servers(&mut spec, &proxy_url);
    spec["x-nyxid-service-id"] = serde_json::Value::String(service.id.clone());
    spec["x-nyxid-service-slug"] = serde_json::Value::String(service.slug.clone());

    Ok(spec)
}

/// Rewrite routing objects, including local references, without dereferencing schemas.
/// External routing references never produced NyxID tools; serve an annotated
/// omission instead of exposing a reference that could bypass the proxy.
pub(crate) fn rewrite_openapi_servers(spec: &mut serde_json::Value, proxy_url: &str) {
    use std::collections::{HashSet, VecDeque};
    #[derive(Clone, Copy, Hash, PartialEq, Eq)]
    enum Kind {
        PathItem,
        Callback,
        Response,
        Link,
    }
    fn child_pointer(parent: &str, key: &str) -> String {
        format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
    }
    fn enqueue_entries(
        spec: &serde_json::Value,
        pointer: &str,
        kind: Kind,
        pending: &mut VecDeque<(String, Kind)>,
    ) {
        if let Some(entries) = spec.pointer(pointer).and_then(serde_json::Value::as_object) {
            pending.extend(
                entries
                    .keys()
                    .filter(|key| pointer != "/paths" || !key.starts_with("x-"))
                    .map(|key| (child_pointer(pointer, key), kind)),
            );
        }
    }
    let mut pending = VecDeque::new();
    for pointer in ["/paths", "/webhooks", "/components/pathItems"] {
        enqueue_entries(spec, pointer, Kind::PathItem, &mut pending);
    }
    enqueue_entries(spec, "/components/callbacks", Kind::Callback, &mut pending);
    enqueue_entries(spec, "/components/responses", Kind::Response, &mut pending);
    enqueue_entries(spec, "/components/links", Kind::Link, &mut pending);
    // References stay local pointers, so shared/cyclic definitions do not
    // expand the document or recurse on the thread stack.
    let mut visited = HashSet::new();
    while let Some((pointer, kind)) = pending.pop_front() {
        if !visited.insert((pointer.clone(), kind)) {
            continue;
        }
        let Some(value) = spec.pointer_mut(&pointer) else {
            continue;
        };
        if let Some(reference) = value.get("$ref") {
            if let Some(local) = reference
                .as_str()
                .and_then(|reference| reference.strip_prefix("#/"))
            {
                if let Ok(decoded) = urlencoding::decode(local) {
                    pending.push_back((format!("/{decoded}"), kind));
                }
            } else {
                let reason = match kind {
                    Kind::Link => "external link reference is not served through the proxy",
                    Kind::Response => "external response reference is not served through the proxy",
                    _ => "external routing reference is not served through the proxy",
                };
                *value = serde_json::json!({"x-nyxid-omitted-external-ref": {
                    "reason": reason
                }});
                if kind == Kind::Response {
                    // A served inline Response Object requires a description.
                    value["description"] =
                        "External response documentation omitted by NyxID".into();
                }
                tracing::info!("Omitted external OpenAPI routing reference from proxied spec");
                continue;
            }
        }
        let Some(object) = value.as_object_mut() else {
            continue;
        };
        match kind {
            Kind::PathItem => {
                object.remove("servers");
                for method in [
                    "get", "put", "post", "delete", "patch", "head", "options", "trace",
                ] {
                    if let Some(operation) = object
                        .get_mut(method)
                        .and_then(serde_json::Value::as_object_mut)
                    {
                        operation.remove("servers");
                        if let Some(responses) = operation
                            .get("responses")
                            .and_then(serde_json::Value::as_object)
                        {
                            let parent = format!("{pointer}/{method}/responses");
                            pending.extend(
                                responses
                                    .keys()
                                    .filter(|key| !key.starts_with("x-"))
                                    .map(|key| (child_pointer(&parent, key), Kind::Response)),
                            );
                        }
                        if let Some(callbacks) = operation
                            .get("callbacks")
                            .and_then(serde_json::Value::as_object)
                        {
                            let parent = format!("{pointer}/{method}/callbacks");
                            pending.extend(
                                callbacks
                                    .keys()
                                    .map(|key| (child_pointer(&parent, key), Kind::Callback)),
                            );
                        }
                    }
                }
            }
            Kind::Callback => {
                pending.extend(
                    object
                        .keys()
                        .filter(|key| key.as_str() != "$ref" && !key.starts_with("x-"))
                        .map(|key| (child_pointer(&pointer, key), Kind::PathItem)),
                );
            }
            Kind::Response => {
                if let Some(links) = object.get("links").and_then(serde_json::Value::as_object) {
                    let parent = format!("{pointer}/links");
                    pending.extend(
                        links
                            .keys()
                            .map(|key| (child_pointer(&parent, key), Kind::Link)),
                    );
                }
            }
            Kind::Link => {
                if object.get("operationRef").is_some_and(|reference| {
                    reference
                        .as_str()
                        .is_none_or(|reference| !reference.starts_with("#/"))
                }) {
                    *value = serde_json::json!({"x-nyxid-omitted-external-ref": {
                        "reason":"external link reference is not served through the proxy"
                    }});
                    tracing::info!("Omitted external OpenAPI link reference from proxied spec");
                } else {
                    object.remove("server");
                }
            }
        }
    }
    spec["servers"] =
        serde_json::json!([{ "url": proxy_url, "description": "NyxID authenticated proxy" }]);
}

pub async fn fetch_downstream_asyncapi_spec(
    service: &DownstreamService,
    proxy_base_url: &str,
) -> AppResult<serde_json::Value> {
    let spec_url = service
        .asyncapi_spec_url
        .as_deref()
        .ok_or_else(|| AppError::NotFound("Service has no AsyncAPI spec configured".to_string()))?;

    let cached = fetch_json_spec(spec_url).await?;
    if cached.get("asyncapi").is_none() {
        return Err(AppError::BadRequest(
            "Downstream spec is not an AsyncAPI document".to_string(),
        ));
    }

    let mut spec = Arc::unwrap_or_clone(cached);
    spec["x-nyxid-service-id"] = serde_json::Value::String(service.id.clone());
    spec["x-nyxid-service-slug"] = serde_json::Value::String(service.slug.clone());
    spec["x-nyxid-proxy-base-url"] = serde_json::Value::String(format!(
        "{}/api/v1/proxy/{}/",
        proxy_base_url.trim_end_matches('/'),
        service.id
    ));

    Ok(spec)
}

pub fn render_scalar_html(title: &str, spec_url: &str) -> String {
    let escaped_title = escape_html(title);
    let escaped_spec_url = escape_html(spec_url);
    format!(
        r#"<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>{escaped_title}</title>
    <style>
      html, body, #app {{ height: 100%; margin: 0; }}
      body {{ background: #0f172a; }}
    </style>
  </head>
  <body>
    <script
      id="api-reference"
      data-url="{escaped_spec_url}"
      data-layout="modern"
      data-proxy-url=""
    ></script>
    <script src="{SCALAR_SCRIPT_URL}" integrity="{SCALAR_SCRIPT_INTEGRITY}" crossorigin="anonymous"></script>
  </body>
</html>"#
    )
}

pub fn render_catalog_html() -> &'static str {
    r#"<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <title>NyxID API Catalog</title>
    <style>
      :root {
        color-scheme: light;
        --bg: #f6efe2;
        --panel: rgba(255, 255, 255, 0.82);
        --ink: #18212f;
        --muted: #556070;
        --line: rgba(24, 33, 47, 0.12);
        --accent: #c76a34;
        --accent-soft: rgba(199, 106, 52, 0.12);
      }
      * { box-sizing: border-box; }
      body {
        margin: 0;
        font-family: "IBM Plex Sans", "Avenir Next", sans-serif;
        color: var(--ink);
        background:
          radial-gradient(circle at top left, rgba(199, 106, 52, 0.22), transparent 28%),
          radial-gradient(circle at top right, rgba(30, 97, 110, 0.18), transparent 24%),
          linear-gradient(160deg, #f7f0e4, #e6ecef);
      }
      main {
        max-width: 1100px;
        margin: 0 auto;
        padding: 40px 20px 64px;
      }
      h1 {
        margin: 0 0 8px;
        font-size: clamp(2rem, 4vw, 3rem);
        letter-spacing: -0.04em;
      }
      p {
        margin: 0;
        color: var(--muted);
        line-height: 1.6;
      }
      .panel {
        margin-top: 28px;
        background: var(--panel);
        border: 1px solid var(--line);
        border-radius: 20px;
        backdrop-filter: blur(16px);
        overflow: hidden;
        box-shadow: 0 20px 80px rgba(24, 33, 47, 0.08);
      }
      table {
        width: 100%;
        border-collapse: collapse;
      }
      th, td {
        padding: 16px 18px;
        text-align: left;
        border-bottom: 1px solid var(--line);
        vertical-align: top;
      }
      th {
        font-size: 0.78rem;
        letter-spacing: 0.08em;
        text-transform: uppercase;
        color: var(--muted);
      }
      td small {
        display: block;
        color: var(--muted);
        margin-top: 4px;
      }
      .badge {
        display: inline-flex;
        padding: 4px 10px;
        border-radius: 999px;
        background: var(--accent-soft);
        color: var(--accent);
        font-size: 0.78rem;
        font-weight: 600;
      }
      a {
        color: var(--ink);
        text-underline-offset: 0.16em;
      }
      #status {
        margin-top: 18px;
        font-size: 0.92rem;
      }
      @media (max-width: 720px) {
        th:nth-child(3), td:nth-child(3) { display: none; }
      }
    </style>
  </head>
  <body>
    <main>
      <h1>NyxID API Catalog</h1>
      <p>Discover NyxID proxy services, documentation status, and streaming capabilities from one place.</p>
      <p id="status">Loading catalog…</p>
      <div class="panel">
        <table>
          <thead>
            <tr>
              <th>Service</th>
              <th>Docs</th>
              <th>Streaming</th>
              <th>Proxy</th>
            </tr>
          </thead>
          <tbody id="catalog-body"></tbody>
        </table>
      </div>
    </main>
    <script>
      const body = document.getElementById('catalog-body');
      const status = document.getElementById('status');
      const createMessageRow = (message) => {
        const row = document.createElement('tr');
        const cell = document.createElement('td');
        cell.colSpan = 4;
        cell.textContent = message;
        row.appendChild(cell);
        return row;
      };
      const createLink = (href, label) => {
        const link = document.createElement('a');
        link.href = href;
        link.textContent = label;
        return link;
      };
      fetch('/api/v1/proxy/services', { credentials: 'include' })
        .then(async (response) => {
          if (!response.ok) {
            throw new Error(`Catalog request failed with ${response.status}`);
          }
          return response.json();
        })
        .then((payload) => {
          status.textContent = `${payload.total} services available`;
          if (!payload.services.length) {
            body.replaceChildren(createMessageRow('No proxyable services found.'));
            return;
          }
          const rows = payload.services.map((service) => {
            const row = document.createElement('tr');

            const serviceCell = document.createElement('td');
            const serviceName = document.createElement('strong');
            serviceName.textContent = service.name;
            const serviceSlug = document.createElement('small');
            serviceSlug.textContent = service.slug;
            serviceCell.append(serviceName, serviceSlug);

            const docsCell = document.createElement('td');
            if (service.docs_url) {
              docsCell.appendChild(createLink(service.docs_url, 'Scalar UI'));
            } else {
              docsCell.textContent = 'Unavailable';
            }
            if (service.openapi_url) {
              const openapi = document.createElement('small');
              openapi.appendChild(createLink(service.openapi_url, 'OpenAPI'));
              docsCell.appendChild(openapi);
            }
            if (service.asyncapi_url) {
              const asyncapi = document.createElement('small');
              asyncapi.appendChild(createLink(service.asyncapi_url, 'AsyncAPI'));
              docsCell.appendChild(asyncapi);
            }

            const streamingCell = document.createElement('td');
            if (service.streaming_supported) {
              const badge = document.createElement('span');
              badge.className = 'badge';
              badge.textContent = 'Streaming';
              streamingCell.appendChild(badge);
            } else {
              streamingCell.textContent = 'No';
            }

            const proxyCell = document.createElement('td');
            proxyCell.appendChild(
              createLink(
                service.proxy_url_slug.replace('{path}', ''),
                service.proxy_url_slug
              )
            );

            row.append(serviceCell, docsCell, streamingCell, proxyCell);
            return row;
          });
          body.replaceChildren(...rows);
        })
        .catch((error) => {
          status.textContent = error.message;
          body.replaceChildren(createMessageRow('Failed to load catalog.'));
        });
    </script>
  </body>
</html>"#
}

pub fn scalar_docs_csp() -> String {
    format!(
        "default-src 'none'; script-src '{SCALAR_SCRIPT_INTEGRITY}'; style-src 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data: https:; connect-src 'self'; frame-ancestors 'none'"
    )
}

pub fn catalog_csp() -> &'static str {
    "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data: https:; connect-src 'self'; frame-ancestors 'none'"
}

pub fn build_asyncapi_document(base_url: &str) -> serde_json::Value {
    let base = base_url.trim_end_matches('/');
    serde_json::json!({
        "asyncapi": "3.0.0",
        "info": {
            "title": "NyxID Streaming and WebSocket API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "AsyncAPI document for NyxID streaming protocols, including node agent WebSockets, SSH tunnels, MCP SSE transport, and downstream proxy streaming."
        },
        "servers": {
            "nyxid": {
                "host": base,
                "protocol": "https"
            }
        },
        "channels": {
                "nodeAgent": {
                    "address": "/api/v1/nodes/ws",
                    "messages": {
                        "register": { "$ref": "#/components/messages/Register" },
                        "auth": { "$ref": "#/components/messages/Auth" },
                        "authOk": { "$ref": "#/components/messages/AuthOk" },
                        "proxyRequest": { "$ref": "#/components/messages/ProxyRequest" },
                        "proxyResponseStart": { "$ref": "#/components/messages/ProxyResponseStart" },
                        "proxyResponseChunk": { "$ref": "#/components/messages/ProxyResponseChunk" },
                        "proxyBinaryChunkFrame": { "$ref": "#/components/messages/ProxyBinaryChunkFrame" },
                        "proxyResponseEnd": { "$ref": "#/components/messages/ProxyResponseEnd" }
                    }
                },
            "sshTunnel": {
                "address": "/api/v1/ssh/{service_id}",
                "messages": {
                    "sshBinaryFrame": { "$ref": "#/components/messages/SshBinaryFrame" }
                }
            },
            "mcpHttp": {
                "address": "/mcp",
                "messages": {
                    "streamableHttp": { "$ref": "#/components/messages/McpSseStream" }
                }
            },
            "proxySse": {
                "address": "/api/v1/proxy/{service_id}/{path}",
                "messages": {
                    "sseEvent": { "$ref": "#/components/messages/SseEvent" }
                }
            },
            "llmSse": {
                "address": "/api/v1/llm/{provider_slug}/v1/{path}",
                "messages": {
                    "sseEvent": { "$ref": "#/components/messages/SseEvent" }
                }
            }
        },
        "operations": {
            "connectNodeAgent": {
                "action": "send",
                "channel": { "$ref": "#/channels/nodeAgent" },
                "summary": "Register or authenticate a credential node over WebSocket"
            },
            "consumeNodeProxyStream": {
                "action": "receive",
                "channel": { "$ref": "#/channels/nodeAgent" },
                "summary": "Receive streaming proxy chunks from the node agent"
            },
            "openSshTunnel": {
                "action": "send",
                "channel": { "$ref": "#/channels/sshTunnel" },
                "summary": "Open an authenticated SSH-over-WebSocket tunnel"
            },
            "consumeSshTunnel": {
                "action": "receive",
                "channel": { "$ref": "#/channels/sshTunnel" },
                "summary": "Exchange raw SSH bytes over WebSocket binary frames"
            },
            "consumeMcpSse": {
                "action": "receive",
                "channel": { "$ref": "#/channels/mcpHttp" },
                "summary": "Consume MCP streamable HTTP events"
            },
            "consumeProxySse": {
                "action": "receive",
                "channel": { "$ref": "#/channels/proxySse" },
                "summary": "Consume downstream SSE through the authenticated proxy"
            }
        },
        "components": {
            "messages": {
                "Register": {
                    "name": "register",
                    "payload": {
                        "type": "object",
                        "required": ["type", "registration_token"],
                        "properties": {
                            "type": { "type": "string", "const": "register" },
                            "registration_token": { "type": "string" }
                        }
                    }
                },
                "Auth": {
                    "name": "auth",
                    "payload": {
                        "type": "object",
                        "required": ["type", "node_id", "auth_token"],
                        "properties": {
                            "type": { "type": "string", "const": "auth" },
                            "node_id": { "type": "string" },
                            "auth_token": { "type": "string" }
                        }
                    }
                },
                "AuthOk": {
                    "name": "auth_ok",
                    "payload": {
                        "type": "object",
                        "required": ["type", "node_id"],
                        "properties": {
                            "type": { "type": "string", "const": "auth_ok" },
                            "node_id": { "type": "string" },
                            "capabilities": {
                                "type": "object",
                                "properties": {
                                    "proxy_binary_chunks": {
                                        "type": "boolean",
                                        "description": "When true, the node may send streaming proxy chunks as WebSocket binary frames with a 36-byte ASCII request_id prefix."
                                    }
                                }
                            }
                        }
                    }
                },
                "ProxyRequest": {
                    "name": "proxy_request",
                    "payload": {
                        "type": "object",
                        "required": ["type", "request_id", "service_id", "path", "method"],
                        "properties": {
                            "type": { "type": "string", "const": "proxy_request" },
                            "request_id": { "type": "string" },
                            "service_id": { "type": "string" },
                            "path": { "type": "string" },
                            "method": { "type": "string" }
                        }
                    }
                },
                "ProxyResponseStart": {
                    "name": "proxy_response_start",
                    "payload": {
                        "type": "object",
                        "required": ["type", "request_id", "status"],
                        "properties": {
                            "type": { "type": "string", "const": "proxy_response_start" },
                            "request_id": { "type": "string" },
                            "status": { "type": "integer" }
                        }
                    }
                },
                "ProxyResponseChunk": {
                    "name": "proxy_response_chunk",
                    "payload": {
                        "type": "object",
                        "required": ["type", "request_id", "data"],
                        "properties": {
                            "type": { "type": "string", "const": "proxy_response_chunk" },
                            "request_id": { "type": "string" },
                            "data": {
                                "type": "string",
                                "description": "Legacy fallback: base64-encoded chunk payload used when `auth_ok.capabilities.proxy_binary_chunks` is absent or false."
                            }
                        }
                    }
                },
                "ProxyBinaryChunkFrame": {
                    "name": "proxy_binary_chunk_frame",
                    "payload": {
                        "type": "string",
                        "format": "binary",
                        "description": "Preferred streaming proxy chunk transport. WebSocket binary frame where the first 36 bytes are the ASCII request_id UUID and the remaining bytes are raw chunk data."
                    }
                },
                "ProxyResponseEnd": {
                    "name": "proxy_response_end",
                    "payload": {
                        "type": "object",
                        "required": ["type", "request_id"],
                        "properties": {
                            "type": { "type": "string", "const": "proxy_response_end" },
                            "request_id": { "type": "string" }
                        }
                    }
                },
                "SshBinaryFrame": {
                    "name": "ssh_binary_frame",
                    "payload": {
                        "type": "string",
                        "format": "binary",
                        "description": "Raw SSH TCP payload encoded as a WebSocket binary frame"
                    }
                },
                "McpSseStream": {
                    "name": "mcp_stream",
                    "payload": {
                        "type": "string",
                        "description": "Streamable HTTP payload encoded as Server-Sent Events"
                    }
                },
                "SseEvent": {
                    "name": "sse_event",
                    "payload": {
                        "type": "string",
                        "description": "UTF-8 SSE event frame"
                    }
                }
            }
        }
    })
}

async fn discover_spec_url(base_url: &str, candidate_paths: &[&str]) -> Option<String> {
    let base = base_url.trim_end_matches('/');
    for path in candidate_paths {
        let candidate = format!("{base}{path}");
        if fetch_json_spec(&candidate).await.is_ok() {
            return Some(candidate);
        }
    }
    None
}

fn is_probe_url(base_url: &str, spec_url: &str, candidate_paths: &[&str]) -> bool {
    let base = base_url.trim_end_matches('/');
    candidate_paths
        .iter()
        .any(|path| format!("{base}{path}") == spec_url)
}

async fn fetch_json_spec(url: &str) -> AppResult<Arc<serde_json::Value>> {
    Ok(fetch_json_spec_internal(url, None, SpecUse::Discovery)
        .await?
        .value)
}

/// Build the DashMap cache key. Unscoped callers share the global URL-keyed
/// cache (legacy behaviour). Scoped callers prepend a namespace so private
/// user specs don't leak between users.
fn build_cache_key(url: &str, scope: Option<&str>) -> String {
    match scope {
        Some(s) => format!("scope:{s}|{url}"),
        None => url.to_string(),
    }
}

#[derive(Clone, Copy)]
enum SpecUse<'a> {
    Discovery,
    Mcp(Option<&'a PublicSpecCache>),
}

async fn fetch_json_spec_internal(
    url: &str,
    scope: Option<&str>,
    usage: SpecUse<'_>,
) -> AppResult<FetchedSpec> {
    if let Some(spec) = hosted_catalog_spec_for_url(url)? {
        let cache_key = build_cache_key(url, scope);
        if let Some(cached) = get_cached_spec(&cache_key) {
            return Ok(cached);
        }
        let spec = FetchedSpec::from_json(spec);
        cache_spec(&cache_key, spec.clone());
        return Ok(spec);
    }

    let (url, client) = validate_spec_fetch_target(url)?;
    fetch_remote_spec(url, client, scope, usage).await
}

async fn fetch_remote_spec(
    url: url::Url,
    client: reqwest::Client,
    scope: Option<&str>,
    usage: SpecUse<'_>,
) -> AppResult<FetchedSpec> {
    if let SpecUse::Mcp(Some(cache)) = usage
        && cache.matches(&url)
    {
        return cache.fetch(url, client).await;
    }

    let cache_key = build_cache_key(url.as_ref(), scope);
    if let Some(spec) = get_cached_spec(&cache_key) {
        return Ok(spec);
    }

    if matches!(usage, SpecUse::Mcp(_)) {
        return mounted::fetch(url, client, &cache_key).await;
    }
    let log_url = crate::services::url_validation::url_host_for_logs(url.as_ref());
    load_remote_spec(url, client, &cache_key, &log_url)
        .await
        .map_err(SpecLoadError::into_error)
}

async fn load_remote_spec(
    url: url::Url,
    client: reqwest::Client,
    cache_key: &str,
    log_url: &str,
) -> Result<FetchedSpec, SpecLoadError> {
    let response = request_spec(url, client, log_url)
        .await
        .map_err(SpecLoadError::Transient)?;
    let spec = read_spec_response(response, log_url).await?;
    cache_spec(cache_key, spec.clone());
    Ok(spec)
}

async fn request_spec(
    url: url::Url,
    client: reqwest::Client,
    log_url: &str,
) -> AppResult<reqwest::Response> {
    client
        .get(url)
        .timeout(SPEC_FETCH_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            if super::proxy_destination::http::denied_address(&error) {
                return AppError::BadRequest("Spec URL must resolve to public addresses".into());
            }
            tracing::warn!(url = %log_url, "Failed to fetch downstream API spec");
            AppError::BadRequest("Failed to fetch spec".into())
        })
}

async fn read_spec_response(
    response: reqwest::Response,
    log_url: &str,
) -> Result<FetchedSpec, SpecLoadError> {
    if !response.status().is_success() {
        return Err(SpecLoadError::Http(response.status()));
    }
    let body = read_spec_body(response, log_url).await?;
    let byte_len = body.len();
    let value = parse_spec_body(body).await.map_err(SpecLoadError::parse)?;
    Ok(FetchedSpec {
        value: Arc::new(value),
        byte_len,
        mcp_endpoints: Default::default(),
    })
}

/// Read a spec response body, refusing it once it exceeds the size limit.
async fn read_spec_body(
    mut response: reqwest::Response,
    log_url: &str,
) -> Result<bytes::Bytes, SpecLoadError> {
    let mut body = BytesMut::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        tracing::warn!(url = %log_url, error = %error.without_url(), "Failed to read downstream API spec body");
        SpecLoadError::Transient(AppError::BadRequest("Failed to read spec body".to_string()))
    })? {
        if body.len() + chunk.len() > MAX_SPEC_RESPONSE_BYTES {
            tracing::warn!(
                url = %log_url,
                limit_bytes = MAX_SPEC_RESPONSE_BYTES,
                "Downstream API spec exceeded size limit"
            );
            return Err(SpecLoadError::Oversized);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

/// Parse a fetched spec body. JSON is tried first, so JSON specs behave
/// exactly as before. Anything else is read as YAML on the blocking pool,
/// because YAML parsing is roughly ten times slower than JSON.
pub(crate) async fn parse_spec_body(body: bytes::Bytes) -> AppResult<serde_json::Value> {
    parse_spec_body_with_permits(body, &YAML_PARSE_PERMITS, YAML_PARSE_QUEUE_WAIT).await
}

async fn parse_spec_body_with_permits(
    body: bytes::Bytes,
    permits: &Arc<tokio::sync::Semaphore>,
    queue_wait: Duration,
) -> AppResult<serde_json::Value> {
    let json_error = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(spec) => return Ok(spec),
        Err(error) => error,
    };
    // The permit moves into the blocking task, so it stays held until parsing
    // ends even if the caller stops waiting.
    let permit = tokio::time::timeout(queue_wait, Arc::clone(permits).acquire_owned())
        .await
        .map_err(|_| AppError::RateLimited)?
        .map_err(|_| AppError::Internal("YAML spec parsing is unavailable".into()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        parse_yaml_spec_body(&body, &json_error)
    })
    .await
    .map_err(|error| AppError::Internal(format!("YAML spec parsing task failed: {error}")))?
}

/// A YAML spec must be an OpenAPI, Swagger, or AsyncAPI mapping, so a text or
/// HTML page served at a probe path is never taken for a spec.
fn parse_yaml_spec_body(
    body: &[u8],
    json_error: &serde_json::Error,
) -> AppResult<serde_json::Value> {
    let invalid = |detail: &dyn std::fmt::Display| {
        let detail: String = detail
            .to_string()
            .chars()
            .take(MAX_SPEC_ERROR_DETAIL_CHARS)
            .collect();
        AppError::BadRequest(format!("Spec was not valid JSON or YAML: {detail}"))
    };
    match parse_yaml_spec(body) {
        Ok(spec) if is_api_description_document(&spec) => Ok(spec),
        Err(YamlSpecError::LimitExceeded) => Err(invalid(
            &"the YAML document exceeds the nesting depth, node count, text size, or alias expansion limits",
        )),
        // A body shaped like JSON was meant as JSON; its JSON error is the useful one.
        _ if looks_like_json(body) => Err(invalid(json_error)),
        Ok(_) => Err(invalid(
            &"the YAML document is not an OpenAPI, Swagger, or AsyncAPI mapping",
        )),
        Err(YamlSpecError::Invalid(detail)) => Err(invalid(&detail)),
    }
}

enum YamlSpecError {
    LimitExceeded,
    Invalid(String),
}

fn parse_yaml_spec(body: &[u8]) -> Result<serde_json::Value, YamlSpecError> {
    use std::cell::Cell;
    use std::rc::Rc;

    // A budget breach inside an alias expansion surfaces as a generic alias
    // error, so the budget report is the reliable signal that a limit was hit.
    let limit_exceeded = Rc::new(Cell::new(false));
    let report_breach = Rc::clone(&limit_exceeded);
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_depth: MAX_YAML_SPEC_DEPTH,
            max_nodes: MAX_YAML_SPEC_NODES,
            max_events: 2 * MAX_YAML_SPEC_NODES,
            max_total_scalar_bytes: MAX_YAML_SPEC_SCALAR_BYTES,
            max_recorded_anchor_events: MAX_YAML_SPEC_ANCHOR_EVENTS,
            max_recorded_anchor_bytes: MAX_SPEC_RESPONSE_BYTES,
            // Nodes and bytes already bound expansion; the alias:anchor ratio
            // would also reject a spec that reuses one anchored schema often.
            enforce_alias_anchor_ratio: false,
        },
        // Replayed events are charged to the budget, which trips first.
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 2 * MAX_YAML_SPEC_NODES,
        },
        emit_comments: false,
        // YAML 1.2 core schema, as OpenAPI specifies: `yes`/`no`/`on`/`off` stay strings.
        strict_booleans: true,
        // `.inf`/`.nan` have no JSON number form; keep them as strings.
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::AsString,
        // Errors carry a line and column, never a snippet of the fetched document.
        with_snippet: false,
    }
    .with_budget_report(move |report| {
        if report.breached.is_some() {
            report_breach.set(true);
        }
    });
    serde_saphyr::from_slice_with_options(body, options).map_err(|error| {
        use serde_saphyr::Error;
        if limit_exceeded.get()
            || matches!(
                error,
                Error::AliasReplayCounterOverflow { .. }
                    | Error::AliasReplayLimitExceeded { .. }
                    | Error::AliasExpansionLimitExceeded { .. }
                    | Error::AliasReplayStackDepthExceeded { .. }
            )
        {
            return YamlSpecError::LimitExceeded;
        }
        let mut render = serde_saphyr::RenderOptions::new(&serde_saphyr::UserMessageFormatter);
        render.snippets = serde_saphyr::SnippetMode::Off;
        YamlSpecError::Invalid(error.render_with_options(render))
    })
}

fn is_api_description_document(spec: &serde_json::Value) -> bool {
    spec.as_object().is_some_and(|document| {
        ["openapi", "swagger", "asyncapi"]
            .iter()
            .any(|field| document.contains_key(*field))
    })
}

fn looks_like_json(body: &[u8]) -> bool {
    let body = body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body);
    matches!(
        body.iter().find(|byte| !byte.is_ascii_whitespace()),
        Some(b'{' | b'[')
    )
}

/// The compiled overlay a hosted catalog spec URL names, on any host: such
/// URLs are always served from NyxID's own copy, never fetched.
pub(crate) fn hosted_catalog_spec_for_url(url: &str) -> AppResult<Option<Arc<serde_json::Value>>> {
    let parsed = url::Url::parse(url)
        .map_err(|_| AppError::BadRequest("Spec URL is invalid".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Ok(None);
    }
    Ok(crate::services::catalog_spec_registry::spec_for_url_path(
        parsed.path(),
    ))
}

fn detect_streaming_from_openapi(spec: &serde_json::Value) -> bool {
    let Some(paths) = spec.get("paths").and_then(|value| value.as_object()) else {
        return false;
    };

    for path_item in paths.values() {
        let Some(path_object) = path_item.as_object() else {
            continue;
        };

        for method in ["get", "post", "put", "patch", "delete"] {
            let Some(operation) = path_object.get(method).and_then(|value| value.as_object())
            else {
                continue;
            };

            let Some(responses) = operation
                .get("responses")
                .and_then(|value| value.as_object())
            else {
                continue;
            };

            for response in responses.values() {
                let Some(content) = response.get("content").and_then(|value| value.as_object())
                else {
                    continue;
                };

                if content.contains_key("text/event-stream") {
                    return true;
                }
            }
        }
    }

    false
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#x27;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn validate_spec_fetch_target(url: &str) -> AppResult<(url::Url, reqwest::Client)> {
    let parsed = url::Url::parse(url)
        .map_err(|_| AppError::BadRequest("Spec URL is invalid".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::BadRequest(
            "Spec URL must use http or https".to_string(),
        ));
    }

    // Reject embedded credentials. Storage-time validation
    // (`url_validation::validate_optional_spec_url`) already rejects these
    // before they land in MongoDB, but keep this belt-and-suspenders: a
    // legacy row predating that check should still be blocked from being
    // fetched.
    crate::services::url_validation::reject_url_userinfo(&parsed)?;

    let host = parsed
        .host_str()
        .ok_or_else(|| AppError::BadRequest("Spec URL must include a hostname".to_string()))?;
    let normalized_host = normalize_fetch_host(host);
    if is_blocked_fetch_hostname(&normalized_host) {
        return Err(AppError::BadRequest(
            "Spec URL must not target a private or internal hostname".to_string(),
        ));
    }

    let mut url = parsed;
    url.set_fragment(None);
    if matches!(url.host(), Some(url::Host::Domain(_))) {
        url.set_host(Some(&normalized_host))
            .map_err(|_| AppError::BadRequest("Spec URL hostname is invalid".into()))?;
    }
    let client = super::proxy_destination::http::for_url(None, "", &url, true)
        .map_err(|_| AppError::BadRequest("Spec URL must resolve to public addresses".into()))?
        .ordinary()?;
    Ok((url, client))
}

fn is_blocked_fetch_hostname(host: &str) -> bool {
    matches!(
        normalize_fetch_host(host).as_str(),
        "localhost" | "metadata.google.internal"
    )
}

fn normalize_fetch_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn get_cached_spec(url: &str) -> Option<FetchedSpec> {
    let now = Instant::now();
    let entry = SPEC_CACHE.get(url)?;
    if entry.is_fresh(now) {
        return Some(entry.spec.clone());
    }

    drop(entry);
    SPEC_CACHE.remove_if(url, |_, entry| !entry.is_fresh(now));
    None
}

fn cache_spec(url: &str, spec: FetchedSpec) {
    prune_stale_cache_entries(Instant::now());
    if !SPEC_CACHE.contains_key(url) {
        while SPEC_CACHE.len() >= MAX_SPEC_CACHE_ENTRIES && evict_oldest_cache_entry() {}
    }

    SPEC_CACHE.insert(
        url.to_string(),
        CachedSpecEntry {
            spec,
            expires_at: Instant::now() + SPEC_CACHE_TTL,
        },
    );
}

#[cfg(test)]
pub(crate) fn cache_test_spec(url: &str, scope: Option<&str>, spec: serde_json::Value) {
    let cache_key = build_cache_key(url, scope);
    cache_spec(&cache_key, FetchedSpec::from_json(Arc::new(spec)));
}

/// Serializes test access to the process-wide `SPEC_CACHE`. Tests that
/// mutate the cache or assert on its contents must acquire this guard;
/// without it, the global static races across `cargo test`'s parallel
/// runner (e.g. one test counts entries while another clears them).
#[cfg(test)]
static SPEC_CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// RAII guard giving a single test exclusive access to `SPEC_CACHE`.
///
/// The cache is cleared on acquire (so the test starts clean) and on drop
/// (so the next test isn't poisoned by leftover entries). Hold the guard
/// for the full duration of any cache interaction — including helpers like
/// `cache_test_spec` and production code paths that touch the cache.
#[cfg(test)]
pub(crate) struct SpecCacheTestGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl SpecCacheTestGuard {
    pub(crate) fn acquire() -> Self {
        let lock = SPEC_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        SPEC_CACHE.clear();
        mounted::clear();
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for SpecCacheTestGuard {
    fn drop(&mut self) {
        SPEC_CACHE.clear();
        mounted::clear();
    }
}

fn prune_stale_cache_entries(now: Instant) {
    SPEC_CACHE.retain(|_, entry| entry.is_fresh(now));
}

fn evict_oldest_cache_entry() -> bool {
    let oldest_key = SPEC_CACHE
        .iter()
        .map(|entry| (entry.key().clone(), entry.expires_at))
        .min_by_key(|(_, expires_at)| *expires_at)
        .map(|(key, _)| key);
    if let Some(oldest_key) = oldest_key {
        SPEC_CACHE.remove(&oldest_key);
        return true;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::{
        CachedSpecEntry, FetchedSpec, MAX_SPEC_CACHE_ENTRIES, MAX_SPEC_RESPONSE_BYTES,
        MAX_YAML_SPEC_DEPTH, ServiceDocumentationMetadata, SpecCacheTestGuard,
        build_asyncapi_document, cache_spec, catalog_csp, detect_streaming_from_openapi,
        discover_service_docs_for_category, fetch_spec_json, get_cached_spec, parse_spec_body,
        parse_spec_body_with_permits, read_spec_body, render_scalar_html, scalar_docs_csp,
        validate_spec_fetch_target,
    };
    use crate::errors::AppError;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    async fn parse_spec(body: &str) -> Result<serde_json::Value, AppError> {
        parse_spec_body(bytes::Bytes::copy_from_slice(body.as_bytes())).await
    }

    async fn spec_error(body: &str) -> String {
        match parse_spec(body).await {
            Err(AppError::BadRequest(message)) => message,
            other => panic!("expected a BadRequest spec error, got {other:?}"),
        }
    }

    // Shaped like n8n's Public API spec (served only as YAML at /api/v1/openapi.yml),
    // plus the YAML features a spec may use: integer response keys, anchors,
    // aliases, and merge keys.
    const N8N_STYLE_YAML_SPEC: &str = r#"openapi: 3.0.0
info:
  title: n8n Public API
  version: 1.1.1
servers:
  - url: /api/v1
x-error: &error-response
  description: Unauthorized
  content:
    application/json:
      schema:
        type: object
paths:
  /workflows:
    get:
      operationId: getWorkflows
      summary: Retrieve all workflows
      parameters:
        - name: mode
          in: query
          schema:
            type: string
            enum: [yes, no, on, off]
      responses:
        200:
          description: Operation successful.
        401: *error-response
  /workflows/{id}:
    delete:
      operationId: deleteWorkflow
      parameters:
        - name: id
          in: path
          required: true
          schema: {type: string}
      responses:
        '200':
          <<: *error-response
          description: Deleted
"#;

    #[tokio::test]
    async fn yaml_specs_parse_to_the_equivalent_json_document() {
        let spec = parse_spec(N8N_STYLE_YAML_SPEC).await.expect("YAML spec");
        let list = &spec["paths"]["/workflows"]["get"];
        assert_eq!(spec["openapi"], "3.0.0");
        assert_eq!(
            list["responses"]["200"]["description"],
            "Operation successful."
        );
        assert_eq!(list["responses"]["401"], spec["x-error"]);
        assert_eq!(
            list["parameters"][0]["schema"]["enum"],
            serde_json::json!(["yes", "no", "on", "off"])
        );
        let deleted = &spec["paths"]["/workflows/{id}"]["delete"]["responses"]["200"];
        assert_eq!(deleted["description"], "Deleted");
        assert_eq!(deleted["content"], spec["x-error"]["content"]);

        let endpoints = crate::services::openapi_parser::parse_openapi_spec_value(&spec)
            .expect("YAML spec endpoints");
        let mut operations: Vec<_> = endpoints
            .iter()
            .map(|endpoint| (endpoint.method.as_str(), endpoint.path.as_str()))
            .collect();
        operations.sort_unstable();
        assert_eq!(
            operations,
            [("DELETE", "/workflows/{id}"), ("GET", "/workflows")]
        );
    }

    #[tokio::test]
    async fn yaml_non_finite_scalars_stay_strings_including_json_fallback() {
        let spec = parse_spec(
            "openapi: 3.1.0\nx-values: [.nan, .NaN, .inf, +.INF, -.Inf, 1e999, -1e999, 1.25, '1e999']\n",
        )
        .await
        .expect("YAML spec");
        assert_eq!(
            spec["x-values"],
            serde_json::json!([
                ".nan", ".nan", ".inf", ".inf", "-.inf", ".inf", "-.inf", 1.25, "1e999"
            ])
        );
        // An overflowing JSON number sends this document through the same YAML parser.
        let fallback = parse_spec(r#"{"openapi":"3.1.0","x-value":1e999}"#)
            .await
            .expect("YAML flow mapping");
        assert_eq!(fallback["x-value"], ".inf");
    }

    #[tokio::test]
    async fn json_specs_parse_as_before() {
        let body = r#"{"openapi":"3.1.0","paths":{"/a":{"get":{"responses":{"200":{"description":"ok"}}}}}}"#;
        assert_eq!(
            parse_spec(body).await.expect("JSON spec"),
            serde_json::from_str::<serde_json::Value>(body).unwrap()
        );
        // Any JSON document is still returned as-is; callers check its kind.
        assert_eq!(
            parse_spec("[1, 2]").await.expect("JSON array"),
            serde_json::json!([1, 2])
        );
    }

    #[tokio::test]
    async fn invalid_specs_are_rejected_with_clear_errors() {
        for (body, expected) in [
            (
                "<!doctype html>\n<html><body><div id=root></div></body></html>\n",
                "not an OpenAPI, Swagger, or AsyncAPI mapping",
            ),
            (
                "Error: not found\n",
                "not an OpenAPI, Swagger, or AsyncAPI mapping",
            ),
            ("", "not an OpenAPI, Swagger, or AsyncAPI mapping"),
            (r#"{"openapi": "3.0.0","#, "EOF while parsing"),
            (r#"[1, 2,]"#, "trailing comma"),
            ("openapi: 3.0.0\npaths: : :\n", "line 2"),
            ("openapi: 3.0.0\n---\nopenapi: 3.1.0\n", "multiple"),
            ("openapi: 3.0.0\nopenapi: 3.1.0\n", "duplicate mapping key"),
        ] {
            let message = spec_error(body).await;
            assert!(
                message.starts_with("Spec was not valid JSON or YAML: "),
                "{body:?}: {message}"
            );
            assert!(message.contains(expected), "{body:?}: {message}");
        }
    }

    #[tokio::test]
    async fn yaml_parses_wait_for_a_bounded_permit_and_json_needs_none() {
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        let held = Arc::clone(&permits).acquire_owned().await.unwrap();
        let yaml = bytes::Bytes::from_static(b"openapi: 3.0.0\npaths: {}\n");
        let json = bytes::Bytes::from_static(br#"{"openapi":"3.0.0","paths":{}}"#);

        // JSON never waits for the YAML pool.
        assert!(
            parse_spec_body_with_permits(json, &permits, Duration::from_millis(50))
                .await
                .is_ok()
        );
        // YAML waits for a permit and gives up after the queue wait.
        assert!(matches!(
            parse_spec_body_with_permits(yaml.clone(), &permits, Duration::from_millis(50)).await,
            Err(AppError::RateLimited)
        ));
        drop(held);
        assert!(
            parse_spec_body_with_permits(yaml, &permits, Duration::from_millis(50))
                .await
                .is_ok()
        );
        // The permit is released when parsing finishes.
        assert_eq!(permits.available_permits(), 1);
    }

    #[tokio::test]
    async fn yaml_alias_bombs_are_rejected() {
        let mut bomb = String::from(
            "openapi: 3.0.0\nlol0: &lol0 [lol, lol, lol, lol, lol, lol, lol, lol, lol]\n",
        );
        for level in 1..10 {
            let previous = format!("*lol{}", level - 1);
            let items = [previous.as_str(); 9].join(", ");
            bomb.push_str(&format!("lol{level}: &lol{level} [{items}]\n"));
        }
        let message = spec_error(&bomb).await;
        assert!(message.contains("alias expansion limits"), "{message}");

        // A few aliases of one large scalar are bounded by expanded text size.
        let text = "x".repeat(1024 * 1024);
        let aliases = ["*text"; 12].join(", ");
        let message = spec_error(&format!(
            "openapi: 3.0.0\ntext: &text {text}\ncopies: [{aliases}]\n"
        ))
        .await;
        assert!(message.contains("alias expansion limits"), "{message}");
    }

    #[tokio::test]
    async fn yaml_nesting_is_bounded_including_through_aliases() {
        let nested = |depth: usize| format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        // The root mapping is one level.
        parse_spec(&format!(
            "openapi: 3.0.0\nx: {}\n",
            nested(MAX_YAML_SPEC_DEPTH - 1)
        ))
        .await
        .expect("nesting at the limit");
        let message = spec_error(&format!(
            "openapi: 3.0.0\nx: {}\n",
            nested(MAX_YAML_SPEC_DEPTH)
        ))
        .await;
        assert!(message.contains("nesting depth"), "{message}");

        let half = MAX_YAML_SPEC_DEPTH / 2;
        let message = spec_error(&format!(
            "openapi: 3.0.0\nbase: &base {}\nuse: {}*base{}\n",
            nested(half),
            "[".repeat(half),
            "]".repeat(half)
        ))
        .await;
        assert!(message.contains("nesting depth"), "{message}");
    }

    #[tokio::test]
    async fn spec_responses_over_the_size_limit_are_refused() {
        let server = wiremock::MockServer::start().await;
        let yaml_line = "openapi: 3.0.0\n";
        let at_limit = yaml_line.repeat(MAX_SPEC_RESPONSE_BYTES / yaml_line.len());
        for (path, body) in [
            ("/at-limit.yaml", at_limit.clone()),
            (
                "/over-limit.yaml",
                format!("{at_limit}{}", "#".repeat(yaml_line.len() + 1)),
            ),
        ] {
            wiremock::Mock::given(wiremock::matchers::path(path))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;
        }

        let response = reqwest::get(format!("{}/at-limit.yaml", server.uri()))
            .await
            .unwrap();
        let body = read_spec_body(response, "test")
            .await
            .expect("body at the limit");
        assert_eq!(body.len(), at_limit.len());

        let response = reqwest::get(format!("{}/over-limit.yaml", server.uri()))
            .await
            .unwrap();
        let err = read_spec_body(response, "test")
            .await
            .unwrap_err()
            .into_error();
        assert!(
            matches!(&err, AppError::BadRequest(message) if message.contains("byte limit")),
            "{err:?}"
        );
    }

    #[test]
    fn detects_streaming_media_type_in_openapi() {
        let spec = serde_json::json!({
            "openapi": "3.1.0",
            "paths": {
                "/stream": {
                    "get": {
                        "responses": {
                            "200": {
                                "content": {
                                    "text/event-stream": {
                                        "schema": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        assert!(detect_streaming_from_openapi(&spec));
    }

    #[test]
    fn firecrawl_overlay_declares_scrape_and_search_operations() {
        let spec = crate::services::catalog_spec_registry::spec_for_key("firecrawl")
            .expect("firecrawl overlay registered");
        let spec = spec.as_ref();
        assert_eq!(spec["openapi"], "3.1.0");
        assert_eq!(spec["servers"][0]["url"], "https://api.firecrawl.dev");
        assert_eq!(spec["paths"]["/v2/scrape"]["post"]["operationId"], "scrape");
        assert_eq!(spec["paths"]["/v2/search"]["post"]["operationId"], "search");
    }

    #[tokio::test]
    async fn hosted_firecrawl_spec_fetch_bypasses_private_target_rejection_only_for_builtin_path() {
        let _guard = SpecCacheTestGuard::acquire();

        let spec =
            fetch_spec_json("http://localhost:3001/api/v1/catalog-specs/firecrawl/openapi.json")
                .await
                .expect("built-in Firecrawl catalog spec");
        assert_eq!(spec["paths"]["/v2/scrape"]["post"]["operationId"], "scrape");

        let err = fetch_spec_json("http://localhost:3001/openapi.json")
            .await
            .expect_err("other localhost specs stay blocked");
        assert!(
            matches!(err, AppError::BadRequest(message) if message.contains("private or internal"))
        );
    }

    #[test]
    fn ignores_non_streaming_openapi_specs() {
        let spec = serde_json::json!({
            "openapi": "3.1.0",
            "paths": {
                "/users": {
                    "get": {
                        "responses": {
                            "200": {
                                "content": {
                                    "application/json": {
                                        "schema": { "type": "object" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        assert!(!detect_streaming_from_openapi(&spec));
    }

    #[test]
    fn asyncapi_document_uses_requested_base_url() {
        let doc = build_asyncapi_document("https://nyxid.example.com");
        assert_eq!(doc["servers"]["nyxid"]["host"], "https://nyxid.example.com");
        assert_eq!(
            doc["channels"]["sshTunnel"]["address"],
            "/api/v1/ssh/{service_id}"
        );
    }

    #[test]
    fn scalar_html_embeds_spec_url() {
        let html = render_scalar_html("Docs", "/api/v1/docs/openapi.json");
        assert!(html.contains("/api/v1/docs/openapi.json"));
        assert!(html.contains("@scalar/api-reference"));
    }

    #[test]
    fn scalar_html_escapes_untrusted_values() {
        let html = render_scalar_html("<Docs>", "\"/api/v1/docs/openapi.json\"");
        assert!(html.contains("&lt;Docs&gt;"));
        assert!(html.contains("&quot;/api/v1/docs/openapi.json&quot;"));
        assert!(!html.contains("<title><Docs></title>"));
    }

    #[test]
    fn documentation_metadata_serializes() {
        let metadata = ServiceDocumentationMetadata {
            openapi_spec_url: Some("https://example.com/openapi.json".to_string()),
            asyncapi_spec_url: None,
            streaming_supported: true,
        };
        let json = serde_json::to_value(metadata).expect("serialize metadata");
        assert_eq!(json["streaming_supported"], true);
    }

    #[test]
    fn scalar_docs_csp_allows_the_integrity_checked_bundle() {
        let csp = scalar_docs_csp();
        let html = render_scalar_html("Docs", "/spec.json");
        let integrity = html
            .split_once("integrity=\"")
            .expect("script integrity")
            .1
            .split_once('"')
            .unwrap()
            .0;
        assert!(integrity.starts_with("sha384-"));
        assert!(html.contains("@scalar/api-reference@1.82.1/dist/browser/standalone.js"));
        assert!(html.contains("crossorigin=\"anonymous\""));
        assert!(
            csp.split(';')
                .any(|d| d.trim() == format!("script-src '{integrity}'"))
        );
        assert!(csp.contains("connect-src 'self'"));
    }

    #[test]
    fn catalog_csp_allows_inline_script_for_embedded_catalog_page() {
        let csp = catalog_csp();
        assert!(csp.contains("script-src 'unsafe-inline'"));
    }

    #[test]
    fn spec_fetch_validation_rejects_private_targets() {
        assert!(validate_spec_fetch_target("http://100.64.0.1/openapi.json").is_err());
        assert!(validate_spec_fetch_target("http://127.0.0.1/openapi.json").is_err());
        assert!(validate_spec_fetch_target("https://[::1]/openapi.json").is_err());
        assert!(
            validate_spec_fetch_target("http://metadata.google.internal/openapi.json").is_err()
        );
    }

    #[test]
    fn cached_specs_are_returned_while_fresh() {
        let _cache_guard = super::SpecCacheTestGuard::acquire();
        let url = "https://example.com/openapi.json";
        let spec = serde_json::json!({ "openapi": "3.1.0" });
        cache_spec(url, FetchedSpec::from_json(Arc::new(spec.clone())));

        assert_eq!(
            get_cached_spec(url).map(|cached| cached.value).as_deref(),
            Some(&spec)
        );
    }

    #[test]
    fn stale_cache_entries_are_evicted() {
        let _cache_guard = super::SpecCacheTestGuard::acquire();
        let url = "https://example.com/stale-openapi.json";
        super::SPEC_CACHE.insert(
            url.to_string(),
            CachedSpecEntry {
                spec: FetchedSpec::from_json(Arc::new(serde_json::json!({ "openapi": "3.1.0" }))),
                expires_at: Instant::now() - Duration::from_secs(1),
            },
        );

        assert!(get_cached_spec(url).is_none());
        assert!(!super::SPEC_CACHE.contains_key(url));
    }

    #[test]
    fn cache_spec_evicts_oldest_entry_when_capacity_is_reached() {
        let _cache_guard = super::SpecCacheTestGuard::acquire();

        for idx in 0..MAX_SPEC_CACHE_ENTRIES {
            super::SPEC_CACHE.insert(
                format!("https://example.com/spec-{idx}.json"),
                CachedSpecEntry {
                    spec: FetchedSpec::from_json(Arc::new(
                        serde_json::json!({ "openapi": "3.1.0", "idx": idx }),
                    )),
                    expires_at: Instant::now() + Duration::from_secs(120 + idx as u64),
                },
            );
        }

        cache_spec(
            "https://example.com/spec-new.json",
            FetchedSpec::from_json(Arc::new(
                serde_json::json!({ "openapi": "3.1.0", "idx": "new" }),
            )),
        );

        assert_eq!(super::SPEC_CACHE.len(), MAX_SPEC_CACHE_ENTRIES);
        assert!(!super::SPEC_CACHE.contains_key("https://example.com/spec-0.json"));
        assert!(super::SPEC_CACHE.contains_key("https://example.com/spec-new.json"));
    }

    #[test]
    fn cache_key_is_partitioned_by_scope() {
        // Two users pointing at the same URL must not share a cached entry,
        // so their cache keys have to differ.
        let unscoped = super::build_cache_key("https://example.com/openapi.json", None);
        let user_a = super::build_cache_key("https://example.com/openapi.json", Some("user-a"));
        let user_b = super::build_cache_key("https://example.com/openapi.json", Some("user-b"));

        assert_ne!(unscoped, user_a);
        assert_ne!(user_a, user_b);
    }

    #[test]
    fn validate_rejects_urls_with_embedded_credentials() {
        assert!(validate_spec_fetch_target("https://user:pass@example.com/openapi.json").is_err());
        assert!(validate_spec_fetch_target("https://user@example.com/openapi.json").is_err());
    }

    // ---- is_auto_discovered_openapi_spec_url ----

    #[tokio::test]
    async fn internal_services_never_auto_discover_documentation() {
        let metadata =
            discover_service_docs_for_category("internal", "https://api.elevenlabs.io", None, None)
                .await;

        assert_eq!(metadata.openapi_spec_url, None);
        assert_eq!(metadata.asyncapi_spec_url, None);
        assert!(!metadata.streaming_supported);
    }

    #[test]
    fn auto_discovered_openapi_matches_probe_paths() {
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/openapi.json"
        ));
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/swagger.json"
        ));
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/docs/openapi.json"
        ));
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/.well-known/openapi"
        ));
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/openapi.yaml"
        ));
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/openapi.yml"
        ));
    }

    #[test]
    fn auto_discovered_openapi_rejects_non_probe_urls() {
        assert!(!super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/custom/spec.json"
        ));
        assert!(!super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com",
            "https://other.example.com/openapi.json"
        ));
    }

    #[test]
    fn auto_discovered_openapi_strips_trailing_slash_from_base() {
        assert!(super::is_auto_discovered_openapi_spec_url(
            "https://api.example.com/",
            "https://api.example.com/openapi.json"
        ));
    }

    // ---- is_auto_discovered_asyncapi_spec_url ----

    #[test]
    fn auto_discovered_asyncapi_matches_probe_paths() {
        assert!(super::is_auto_discovered_asyncapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/asyncapi.json"
        ));
        assert!(super::is_auto_discovered_asyncapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/.well-known/asyncapi"
        ));
    }

    #[test]
    fn auto_discovered_asyncapi_rejects_openapi_paths() {
        assert!(!super::is_auto_discovered_asyncapi_spec_url(
            "https://api.example.com",
            "https://api.example.com/openapi.json"
        ));
    }

    // ---- escape_html ----

    #[test]
    fn escape_html_handles_all_special_chars() {
        assert_eq!(super::escape_html("&<>\"'"), "&amp;&lt;&gt;&quot;&#x27;");
    }

    #[test]
    fn escape_html_passes_through_safe_text() {
        assert_eq!(super::escape_html("hello world 123"), "hello world 123");
    }

    #[test]
    fn escape_html_handles_empty_string() {
        assert_eq!(super::escape_html(""), "");
    }

    #[test]
    fn escape_html_handles_mixed_content() {
        assert_eq!(
            super::escape_html("user <script>alert('xss')</script>"),
            "user &lt;script&gt;alert(&#x27;xss&#x27;)&lt;/script&gt;"
        );
    }

    // ---- is_blocked_fetch_hostname ----

    #[test]
    fn blocked_fetch_hostname_rejects_localhost() {
        assert!(super::is_blocked_fetch_hostname("localhost"));
        assert!(super::is_blocked_fetch_hostname("LOCALHOST"));
        assert!(super::is_blocked_fetch_hostname("LocalHost."));
    }

    #[test]
    fn blocked_fetch_hostname_rejects_cloud_metadata() {
        assert!(super::is_blocked_fetch_hostname("metadata.google.internal"));
        assert!(super::is_blocked_fetch_hostname(
            "metadata.google.internal."
        ));
    }

    #[test]
    fn blocked_fetch_hostname_allows_public_hosts() {
        assert!(!super::is_blocked_fetch_hostname("api.example.com"));
        assert!(!super::is_blocked_fetch_hostname("example.com"));
    }

    // ---- normalize_fetch_host ----

    #[test]
    fn normalize_fetch_host_lowercases() {
        assert_eq!(
            super::normalize_fetch_host("API.Example.COM"),
            "api.example.com"
        );
    }

    #[test]
    fn normalize_fetch_host_strips_brackets() {
        assert_eq!(super::normalize_fetch_host("[::1]"), "::1");
    }

    #[test]
    fn normalize_fetch_host_strips_trailing_dot() {
        assert_eq!(super::normalize_fetch_host("example.com."), "example.com");
    }

    #[test]
    fn normalize_fetch_host_trims_whitespace() {
        assert_eq!(
            super::normalize_fetch_host("  example.com  "),
            "example.com"
        );
    }

    #[test]
    fn normalize_fetch_host_all_normalizations_combined() {
        assert_eq!(
            super::normalize_fetch_host("  [API.Example.COM.]  "),
            "api.example.com"
        );
    }

    // ---- is_private_or_internal_ip ----

    #[test]
    fn private_ip_detects_loopback_v4() {
        let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    #[test]
    fn private_ip_detects_rfc1918_ranges() {
        let ip_10: std::net::IpAddr = "10.0.0.1".parse().unwrap();
        let ip_172: std::net::IpAddr = "172.16.0.1".parse().unwrap();
        let ip_192: std::net::IpAddr = "192.168.1.1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip_10));
        assert!(super::is_private_or_internal_ip(ip_172));
        assert!(super::is_private_or_internal_ip(ip_192));
    }

    #[test]
    fn private_ip_detects_link_local_v4() {
        let ip: std::net::IpAddr = "169.254.1.1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    #[test]
    fn private_ip_detects_loopback_v6() {
        let ip: std::net::IpAddr = "::1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    #[test]
    fn private_ip_detects_ula_v6() {
        let ip: std::net::IpAddr = "fd00::1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    #[test]
    fn private_ip_detects_link_local_v6() {
        let ip: std::net::IpAddr = "fe80::1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    #[test]
    fn private_ip_detects_mapped_v4_in_v6() {
        // ::ffff:127.0.0.1 is an IPv4-mapped IPv6 address for loopback
        let ip: std::net::IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    #[test]
    fn private_ip_allows_public_addresses() {
        let ip: std::net::IpAddr = "8.8.8.8".parse().unwrap();
        assert!(!super::is_private_or_internal_ip(ip));
        let ip6: std::net::IpAddr = "2001:db8::1".parse().unwrap();
        assert!(!super::is_private_or_internal_ip(ip6));
    }

    #[test]
    fn private_ip_detects_unspecified() {
        let v4: std::net::IpAddr = "0.0.0.0".parse().unwrap();
        let v6: std::net::IpAddr = "::".parse().unwrap();
        assert!(super::is_private_or_internal_ip(v4));
        assert!(super::is_private_or_internal_ip(v6));
    }

    #[test]
    fn private_ip_detects_broadcast() {
        let ip: std::net::IpAddr = "255.255.255.255".parse().unwrap();
        assert!(super::is_private_or_internal_ip(ip));
    }

    // ---- is_rfc6598_cgnat ----

    #[test]
    fn rfc6598_cgnat_detects_range_boundaries() {
        assert!(super::is_private_or_internal_ip(
            "100.64.0.0".parse().unwrap()
        ));
        assert!(super::is_private_or_internal_ip(
            "100.127.255.255".parse().unwrap()
        ));
        assert!(super::is_private_or_internal_ip(
            "100.100.50.25".parse().unwrap()
        ));
    }

    #[test]
    fn rfc6598_cgnat_rejects_outside_range() {
        assert!(!super::is_private_or_internal_ip(
            "100.63.255.255".parse().unwrap()
        ));
        assert!(!super::is_private_or_internal_ip(
            "100.128.0.0".parse().unwrap()
        ));
        assert!(!super::is_private_or_internal_ip(
            "8.8.8.8".parse().unwrap()
        ));
    }

    // ---- detect_streaming_from_openapi (edge cases) ----

    #[test]
    fn detect_streaming_returns_false_for_empty_paths() {
        let spec = serde_json::json!({"openapi": "3.1.0", "paths": {}});
        assert!(!detect_streaming_from_openapi(&spec));
    }

    #[test]
    fn detect_streaming_returns_false_without_paths_key() {
        let spec = serde_json::json!({"openapi": "3.1.0"});
        assert!(!detect_streaming_from_openapi(&spec));
    }

    #[test]
    fn detect_streaming_finds_sse_in_post_method() {
        let spec = serde_json::json!({
            "openapi": "3.1.0",
            "paths": {
                "/chat/completions": {
                    "post": {
                        "responses": {
                            "200": {
                                "content": {
                                    "text/event-stream": {}
                                }
                            }
                        }
                    }
                }
            }
        });
        assert!(detect_streaming_from_openapi(&spec));
    }

    // ---- build_cache_key ----

    #[test]
    fn build_cache_key_unscoped_is_raw_url() {
        let key = super::build_cache_key("https://example.com/spec.json", None);
        assert_eq!(key, "https://example.com/spec.json");
    }

    #[test]
    fn build_cache_key_scoped_includes_prefix() {
        let key = super::build_cache_key("https://example.com/spec.json", Some("user-abc"));
        assert_eq!(key, "scope:user-abc|https://example.com/spec.json");
    }

    // ---- build_asyncapi_document ----

    #[test]
    fn asyncapi_document_strips_trailing_slash_from_base_url() {
        let doc = build_asyncapi_document("https://nyxid.example.com/");
        assert_eq!(doc["servers"]["nyxid"]["host"], "https://nyxid.example.com");
    }

    #[test]
    fn asyncapi_document_contains_all_expected_channels() {
        let doc = build_asyncapi_document("https://nyxid.example.com");
        let channels = doc["channels"].as_object().unwrap();
        assert!(channels.contains_key("nodeAgent"));
        assert!(channels.contains_key("sshTunnel"));
        assert!(channels.contains_key("mcpHttp"));
        assert!(channels.contains_key("proxySse"));
        assert!(channels.contains_key("llmSse"));
    }
}
