//! Personal inference metadata. Only the ordinary exact-service proxy may materialize a key.
use super::{AppError, AppResult, AssistantAgent, Database, Digest, Sha256, doc, unavailable};
use crate::{
    models::{
        downstream_service::{DownstreamService, InferenceWireProtocol as Wire},
        user_endpoint::UserEndpoint,
        user_service::UserService,
    },
    services::{
        assistant_model_policy, feature_flag_service as flags,
        security_readiness_service as readiness,
    },
};
use bson::Document;
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};

pub const FLAG: &str = "assistant:own-model-keys";
const PREFIX: &str = "nyxid/own-";

pub fn is_own(id: &str) -> bool {
    id.starts_with(PREFIX)
}

pub async fn require_ready(db: &Database) -> AppResult<()> {
    super::require_ready(db).await?;
    for gate in [
        FLAG,
        super::execution::certification::READINESS,
        flags::HOSTED_CONNECT_INTENT_FLAG_KEY,
    ] {
        readiness::require_serving(db, gate).await?;
    }
    Ok(())
}

pub(crate) const REQUIRED_FLAGS: [&str; 3] = [
    FLAG,
    super::registry::FLAG,
    flags::HOSTED_CONNECT_INTENT_FLAG_KEY,
];

pub async fn enabled(db: &Database, actor: &str) -> AppResult<bool> {
    for flag in REQUIRED_FLAGS {
        if !flags::personal_flag_enabled(db, actor, flag).await? {
            return Ok(false);
        }
    }
    serving(db).await
}

/// Prompt visibility only. Execution uses fresh flag reads above.
pub(crate) async fn prompt_enabled(db: &Database, actor: &str, keys: &[String]) -> AppResult<bool> {
    for flag in REQUIRED_FLAGS {
        if !flags::snapshot_flag_enabled(db, actor, keys, flag).await {
            return Ok(false);
        }
    }
    serving(db).await
}

async fn serving(db: &Database) -> AppResult<bool> {
    match require_ready(db).await {
        Ok(()) => Ok(true),
        Err(AppError::SecurityReadinessUnavailable) => Ok(false),
        Err(e) => Err(e),
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub protocol: Wire,
    pub models: Vec<String>,
    #[serde(default = "context_default")]
    pub context: u32,
    #[serde(default = "output_default")]
    pub output: u32,
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub images: bool,
}
fn context_default() -> u32 {
    16384
}
fn output_default() -> u32 {
    2048
}

impl Declaration {
    fn valid(&self) -> bool {
        (1..=32).contains(&self.models.len())
            && (4096..=128000).contains(&self.context)
            && (16..=8192).contains(&self.output)
            && self.output < self.context
            && self
                .models
                .iter()
                .all(|m| crate::services::llm_usage_service::valid_model_identifier(m))
            && self
                .models
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == self.models.len()
    }
}

// Presets are suggestions only. Eligible services can use a declaration.
fn presets(slug: &str, protocol: Wire) -> Declaration {
    let ids: &[&str] = match slug {
        "llm-openai" | "llm-openai-codex" => &["gpt-6.1-sol", "gpt-6-astra"],
        "llm-anthropic" => &["claude-sonnet-5-5", "claude-opus-5-5"],
        "llm-deepseek" => &["deepseek-flash"],
        "llm-mistral" => &["mistral-large-latest", "mistral-small-latest"],
        "llm-openrouter" => &["openai/gpt-6.1-sol", "anthropic/claude-sonnet-5-5"],
        "llm-xai" => &["grok-4.1-fast"],
        _ => &[],
    };
    let images = matches!(
        (slug, protocol),
        ("llm-openai" | "llm-openai-codex", Wire::OpenaiResponses)
            | ("llm-anthropic", Wire::AnthropicMessages)
    );
    Declaration {
        protocol,
        models: ids.iter().map(|s| s.to_string()).collect(),
        context: if images { 128000 } else { context_default() },
        output: if images { 8192 } else { output_default() },
        tools: true,
        images,
    }
}

#[derive(Deserialize)]
struct Connection {
    #[serde(flatten)]
    service: UserService,
    #[serde(default)]
    own_model: Option<Declaration>,
}

fn eligible(s: &UserService, actor: &str) -> bool {
    s.user_id == actor
        && s.deleted_at.is_none()
        && s.is_active
        && s.service_type == "http"
        && matches!(s.credential_binding.as_deref(), None | Some("user"))
        && !s.forward_access_token
        && !s.inject_delegation_token
        && s.identity_propagation_mode == "none"
        && (s.api_key_id.is_some() || (s.catalog_service_id.is_none() && s.auth_method == "none"))
}

fn catalog_filter() -> Document {
    doc! {
        "is_active": true,
        "visibility": "public",
        "inference.wire_protocol": {"$exists": true},
        "inference.accepts_own_keys": {"$ne": false},
        "platform_key.purpose": {"$nin": ["model_route", "model_offering"]},
    }
}

pub async fn save(db: &Database, actor: &str, id: &str, declaration: Declaration) -> AppResult<()> {
    if !enabled(db, actor).await? || !declaration.valid() {
        return Err(unavailable());
    }
    let services = db.collection::<UserService>("user_services");
    let service = services
        .find_one(doc! {"_id":id,"user_id":actor})
        .await?
        .filter(|s| eligible(s, actor))
        .ok_or_else(unavailable)?;
    if let Some(catalog) = &service.catalog_service_id {
        let mut filter = catalog_filter();
        filter.insert("_id", catalog);
        let provider = db
            .collection::<DownstreamService>("downstream_services")
            .find_one(filter)
            .await?
            .ok_or_else(unavailable)?;
        if provider.inference.map(|i| i.wire_protocol) != Some(declaration.protocol) {
            return Err(unavailable());
        }
    }
    let endpoint = endpoint(db, &service).await?.ok_or_else(unavailable)?;
    if service.node_id.is_none() {
        crate::services::url_validation::validate_user_endpoint_url(
            &endpoint.url,
            true,
            "endpoint_url",
        )
        .await?;
    }
    let stored = bson::to_bson(&declaration).map_err(|_| unavailable())?;
    let result = services.update_one(doc!{"_id":id,"user_id":actor,"is_active":true,"deleted_at":null,
        "endpoint_id":service.endpoint_id, "updated_at":bson::DateTime::from_chrono(service.updated_at)},
        doc!{"$set":{"own_model":stored,"updated_at":bson::DateTime::now()},"$inc":{"state_version":1_i64}}).await?;
    if result.matched_count != 1 {
        return Err(unavailable());
    }
    Ok(())
}

async fn endpoint(db: &Database, s: &UserService) -> AppResult<Option<UserEndpoint>> {
    let ep = db
        .collection::<UserEndpoint>("user_endpoints")
        .find_one(doc! {
            "_id":&s.endpoint_id,"user_id":&s.user_id,"catalog_service_id":&s.catalog_service_id
        })
        .await?;
    Ok(ep.filter(|e| {
        url::Url::parse(&e.url).is_ok_and(|u| {
            (u.scheme() == "https"
                || (s.node_id.is_some() && u.scheme() == "http")
                || (cfg!(test) && u.scheme() == "http" && u.host_str() == Some("127.0.0.1")))
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
    }))
}

#[derive(Serialize)]
pub struct Provider {
    slug: Option<String>,
    name: String,
    protocol: Option<Wire>,
    connections: Vec<Choice>,
}
#[derive(Serialize)]
struct Choice {
    id: String,
    label: String,
    granted: bool,
    declaration: Option<Declaration>,
    models: Vec<Model>,
}
#[derive(Serialize)]
struct Model {
    id: String,
    name: String,
}

#[derive(Clone)]
pub(crate) struct Bound {
    pub connection: String,
    pub slug: String,
    pub url: String,
    pub node: Option<String>,
    pub key: Option<String>,
    pub epoch: i64,
    pub revision: i64,
    pub catalog: Option<String>,
    pub declaration: Declaration,
    pub native: String,
}

#[derive(Clone)]
pub(crate) struct Dispatch {
    pub bound: Bound,
    pub handle: String,
    pub images: std::collections::HashSet<String>,
}
impl Dispatch {
    pub async fn revalidate(
        &self,
        state: &crate::AppState,
        auth: &crate::mw::auth::AuthUser,
    ) -> AppResult<()> {
        let (admitted, live) = super::live(state, auth, &self.handle).await?;
        if admitted.offering != self.bound.connection
            || admitted.revision != self.bound.revision
            || admitted.model != self.bound.id(&self.bound.native)
        {
            return Err(unavailable());
        }
        super::check_images(
            &state.db,
            live.assistant_chat.as_deref().ok_or_else(unavailable)?,
            &self.handle,
            &self.images,
        )
        .await
    }
}

impl Bound {
    pub(crate) fn is_chatgpt(&self) -> bool {
        self.catalog.as_deref() == Some("llm-openai-codex")
            && self.declaration.protocol == Wire::OpenaiResponses
    }

    pub fn id(&self, name: &str) -> String {
        let d = &self.declaration;
        let hash = Sha256::digest(
            serde_json::to_vec(&(
                &self.url,
                &self.node,
                &self.catalog,
                name,
                d.protocol,
                d.context,
                d.output,
                d.tools,
                d.images,
            ))
            .expect("primitive metadata"),
        );
        let provider = self.catalog.as_deref().unwrap_or("custom");
        format!(
            "{PREFIX}{}.{:.32}.{:.36}",
            self.connection,
            hex::encode(hash),
            provider
        )
    }

    pub fn verify(
        &self,
        r: &crate::services::proxy_service::UserServiceResolution,
    ) -> AppResult<()> {
        if r.user_service_id != self.connection
            || r.target.base_url != self.url
            || r.api_key_id != self.key
            || (self.key.is_some() && r.credential_epoch != self.epoch)
            || r.node_id != self.node
            || r.catalog_service_slug != self.catalog
            || r.master_credential
            || r.org_routing.is_some()
            || r.pool_selection.is_some()
            || r.target.service.forward_access_token
            || r.target.service.inject_delegation_token
            || r.target.service.identity_propagation_mode != "none"
            || !r.target.service.destination_targets.is_empty()
            || (self.catalog.is_some()
                && !r.target.service.inference.as_ref().is_some_and(|i| {
                    i.accepts_own_keys && i.wire_protocol == self.declaration.protocol
                }))
        {
            return Err(unavailable());
        }
        Ok(())
    }
}

async fn load(
    db: &Database,
    actor: &str,
    row: Connection,
    provider: Option<&DownstreamService>,
) -> AppResult<Option<Bound>> {
    let s = row.service;
    if !eligible(&s, actor) || provider.map(|p| &p.id) != s.catalog_service_id.as_ref() {
        return Ok(None);
    }
    let Some(ep) = endpoint(db, &s).await? else {
        return Ok(None);
    };
    if provider.is_some_and(|p| p.slug == "llm-openai-codex")
        && (s.node_id.is_some()
            || s.auth_method != "bearer"
            || !super::super::chatgpt_translator::subscription_endpoint(&ep.url))
    {
        return Ok(None);
    }
    let epoch = if let Some(id) = &s.api_key_id {
        let mut valid_until = vec![
            doc! {"expires_at":null},
            doc! {"expires_at":{"$gt":bson::DateTime::now()}},
        ];
        // The exact proxy refreshes an expired subscription under its existing lease.
        if let Some(p) = provider.filter(|p| p.slug == "llm-openai-codex")
            && let Some(provider_id) = &p.provider_config_id
        {
            valid_until.push(doc! {
                "provider_config_id":provider_id,"credential_type":"oauth2",
                "refresh_token_encrypted":{"$type":"binData"}
            });
        }
        let Some(k) = db
            .collection::<Document>("user_api_keys")
            .find_one(doc! {
                "_id":id,"user_id":actor,"status":"active",
                "$or":valid_until
            })
            .projection(doc! {"credential_epoch":1})
            .await?
        else {
            return Ok(None);
        };
        k.get_i64("credential_epoch").unwrap_or(1)
    } else {
        0
    };
    let declaration = match provider {
        Some(p) => {
            let Some(inference) = &p.inference else {
                return Ok(None);
            };
            let wire = inference.wire_protocol;
            match row.own_model {
                Some(d) if d.valid() && d.protocol == wire => d,
                Some(_) => return Ok(None),
                None => presets(&p.slug, wire),
            }
        }
        None => row
            .own_model
            .filter(Declaration::valid)
            .unwrap_or_else(|| presets("", Wire::OpenaiCompletions)),
    };
    let digest = Sha256::digest(
        serde_json::to_vec(&(
            &s.api_key_id,
            s.state_version,
            epoch,
            provider.map(|p| p.updated_at.timestamp_millis()),
            &s.auth_method,
            &s.auth_key_name,
        ))
        .map_err(|_| unavailable())?,
    );
    Ok(Some(Bound {
        connection: s.id,
        slug: s.slug,
        url: ep.url,
        node: s.node_id,
        key: s.api_key_id,
        epoch,
        revision: i64::from_be_bytes(digest[..8].try_into().unwrap()),
        catalog: provider.map(|p| p.slug.clone()),
        declaration,
        native: String::new(),
    }))
}

pub(crate) async fn resolve(db: &Database, actor: &str, model: &str) -> AppResult<Bound> {
    let (id, _) = model
        .strip_prefix(PREFIX)
        .and_then(|s| s.split_once('.'))
        .ok_or_else(unavailable)?;
    if uuid::Uuid::parse_str(id).is_err() || !enabled(db, actor).await? {
        return Err(unavailable());
    }
    let row = db
        .collection::<Connection>("user_services")
        .find_one(doc! {"_id":id,"user_id":actor})
        .await?
        .ok_or_else(unavailable)?;
    let provider = if let Some(id) = &row.service.catalog_service_id {
        let mut filter = catalog_filter();
        filter.insert("_id", id);
        db.collection::<DownstreamService>("downstream_services")
            .find_one(filter)
            .await?
    } else {
        None
    };
    let mut bound = load(db, actor, row, provider.as_ref())
        .await?
        .ok_or_else(unavailable)?;
    bound.native = bound
        .declaration
        .models
        .iter()
        .find(|name| bound.id(name) == model)
        .cloned()
        .ok_or_else(unavailable)?;
    assistant_model_policy::check_pick(db, actor, actor, model).await?;
    Ok(bound)
}

pub(crate) fn granted(agent: &AssistantAgent, actor: &str, connection: &str) -> bool {
    agent.user_id == actor
        && agent.destroyed_at.is_none()
        && (agent.is_nyxbot() || agent.grants.service_ids.iter().any(|s| s == connection))
}

/// The owner's roster needs only the selectable IDs and labels, never the
/// endpoint, credentials or complete model declaration.
pub(crate) async fn specialist_choices(
    db: &Database,
    actor: &str,
    agent: &AssistantAgent,
    allowed: Option<&[String]>,
) -> AppResult<Option<serde_json::Value>> {
    if !agent.is_nyxbot() || agent.user_id != actor {
        return Ok(None);
    }
    let Some(providers) = list(db, actor, agent, allowed).await? else {
        return Ok(None);
    };
    let connections = providers
        .into_iter()
        .flat_map(|p| p.connections)
        .filter(|c| !c.models.is_empty())
        .map(|c| serde_json::json!({"connection_id":c.id,"label":c.label,"models":c.models}))
        .collect();
    Ok(Some(serde_json::Value::Array(connections)))
}

pub(crate) async fn list(
    db: &Database,
    actor: &str,
    agent: &AssistantAgent,
    allowed: Option<&[String]>,
) -> AppResult<Option<Vec<Provider>>> {
    if actor != agent.user_id || !enabled(db, actor).await? {
        return Ok(None);
    }
    let providers: Vec<_> = db
        .collection::<DownstreamService>("downstream_services")
        .find(catalog_filter())
        .sort(doc! {"name":1,"_id":1})
        .await?
        .try_collect()
        .await?;
    let mut out: Vec<_> = providers
        .iter()
        .map(|p| Provider {
            slug: Some(p.slug.clone()),
            name: p.name.clone(),
            protocol: p.inference.as_ref().map(|i| i.wire_protocol),
            connections: vec![],
        })
        .collect();
    out.push(Provider {
        slug: None,
        name: String::new(),
        protocol: None,
        connections: vec![],
    });
    let mut cursor=db.collection::<Connection>("user_services").find(doc!{"user_id":actor,"deleted_at":null,"is_active":true,
        "$or":[{"catalog_service_id":{"$in":providers.iter().map(|p|&p.id).collect::<Vec<_>>()}},{"catalog_service_id":null}]}).sort(doc!{"slug":1}).await?;
    while let Some(row) = cursor.try_next().await? {
        let index = providers
            .iter()
            .position(|p| Some(&p.id) == row.service.catalog_service_id.as_ref())
            .unwrap_or(providers.len());
        let Some(b) = load(db, actor, row, providers.get(index)).await? else {
            continue;
        };
        let granted = granted(agent, actor, &b.connection);
        let models = b
            .declaration
            .models
            .iter()
            .filter_map(|name| {
                let id = b.id(name);
                (granted && allowed.is_none_or(|ids| ids.contains(&id))).then(|| Model {
                    id,
                    name: name.clone(),
                })
            })
            .collect();
        out[index].connections.push(Choice {
            id: b.connection,
            label: b.slug,
            granted,
            models,
            declaration: (!b.declaration.models.is_empty()).then_some(b.declaration),
        });
    }
    Ok(Some(out))
}
