//! Only a live, private owner turn may originate this card. Its immutable
//! service-execution binding survives the end of that turn. Only a browser
//! can approve it, and the continued tool still needs the exact action.
use super::*;
use crate::{
    models::assistant_acknowledgement::{
        self as cards, AssistantAcknowledgement, MandatoryConfirmation,
    },
    services::{
        assistant_acknowledgement_service as acks,
        assistant_cma_gateway::{self as gateway, CatalogCmaGateway},
        assistant_continuation::canonical_digest,
        assistant_service_execution,
        assistant_workspaces::setup,
        proxy_service::ProxyTarget,
    },
};
use serde_json::{Value, json};

fn creation(op: &Value) -> bool {
    if op["kind"] != "http" || op["method"] != "POST" || !op["body"].is_string() {
        return false;
    }
    let Some(path) = op["path"].as_str() else {
        return false;
    };
    matches!(path, "/api/v1/agents" | "/api/v1/sandboxes")
        || matches!(path.split('/').collect::<Vec<_>>().as_slice(),["","api","v1","workspaces",id,"agents"] if gateway::validate_remote_id(id).is_ok())
}

fn missing_connection(service: &str) -> AppError {
    AppError::AssistantMissingAccess(Box::new(json!({
        "error":"missing_access", "scope":"service", "reason":"cma_connection_required",
        "target":service, "request_created":false,
        "instructions":format!("Tell the owner in their language that CMA needs the {service} connection. Ask them to check it in Services before continuing.")
    })))
}

pub(crate) type GatewayConfig<'a> = (
    &'a crate::crypto::jwt::JwtKeys,
    &'a crate::config::AppConfig,
);

#[allow(clippy::too_many_arguments)]
pub(crate) async fn marker(
    db: &Database,
    chat: &acks::ChatAuthority,
    target: Option<&ProxyTarget>,
    owner: &str,
    catalog: Option<&str>,
    op: &Value,
    config: Option<GatewayConfig<'_>>,
    acknowledgement: Option<&str>,
) -> AppResult<Option<String>> {
    let Some(target) = target.filter(|t| t.catalog_slug.as_deref() == Some(gateway::CMA_SLUG))
    else {
        return Ok(None);
    };
    if !creation(op)
        || owner != chat.user_id
        || !setup::private_owner(chat)
        || catalog != Some(target.service.id.as_str())
    {
        return Ok(None);
    }
    let Some(client) = cma::registration(db, &target.service.id).await? else {
        return Ok(None);
    };
    let grant = consent_service::check_consent(
        &transaction_service::durable_database(db),
        owner,
        &client,
        "",
    )
    .await?;
    if grant.as_ref().is_some_and(|g| g.allow_all_services) {
        return Ok(None);
    }
    let live = crate::services::catalog_service::get_downstream_service_by_slug(
        db,
        gateway::CMA_SLUG,
        owner,
    )
    .await?;
    if !live.identity_include_principal
        || live.id != target.service.id
        || live.base_url != target.base_url
    {
        return Err(grant_changed());
    }
    let deployment = gateway::catalog_execution_fingerprint(&live);
    let marker = identity(&client, &deployment);
    if grant.is_some_and(|g| caller::covers_scopes(&g.scopes)) {
        let (keys, config) = config.ok_or(AppError::OAuthAuthorityUnavailable)?;
        let gateway = CatalogCmaGateway::from_parts(db, keys, config, &live.id);
        let quota = gateway.creation_quota(owner).await?;
        let plan = cma::Plan::resolve_with(
            cma::Lookup::Existing(db, owner),
            live.id.clone(),
            client,
            &deployment,
            &quota,
            missing_connection,
        )
        .await?;
        if plan.covered(db, owner).await? {
            // A just-approved card still has to consume its exact action.
            // Keep its digest intact without asking for consent on a new call.
            if let Some(id) = acknowledgement
                && db
                    .collection::<Document>(assistant_service_execution::COLLECTION)
                    .find_one(doc! {"_id":id,"kind":"card_binding","user_id":owner,
                    "conversation_id":&chat.conversation_id,"api_key_id":&chat.api_key_id,
                    "catalog_service_id":&live.id,"cma_creation":&marker})
                    .projection(doc! {"_id":1})
                    .await?
                    .is_some()
            {
                return Ok(Some(marker));
            }
            return Ok(None);
        }
    }
    origin(db, chat).await?;
    Ok(Some(marker))
}

pub(crate) async fn origin(db: &Database, chat: &acks::ChatAuthority) -> AppResult<()> {
    if !setup::private_owner(chat) || !setup::live_owner(db, chat).await? {
        return Err(AppError::AssistantTurnRequired);
    }
    gateway::access::require_owner(db, chat, acks::effective_access_mode(db, chat).await?).await
}

fn identity(client: &str, deployment: &str) -> String {
    canonical_digest(&json!(["cma-owner-creation", client, deployment]))
}

async fn context(
    state: &AppState,
    browser: Browser,
    conversation: &str,
    id: &str,
    preparing: bool,
) -> AppResult<(cma::Plan, String)> {
    let db = &state.db;
    let owner = browser.user.to_string();
    let row=db.collection::<AssistantAcknowledgement>(cards::COLLECTION_NAME)
        .find_one(doc!{"_id":id,"conversation_id":conversation,"user_id":&owner,"status":"pending",
        "kind":"action","tool_name":"nyxid.service_execution","decider":"user","expires_at":{"$gt":bson::DateTime::now()}})
        .await?.filter(|r|acks::mandatory_confirmation(r)==Some(MandatoryConfirmation::CmaCreation))
        .ok_or_else(grant_changed)?;
    let turn = row.creation_turn_id.as_deref().ok_or_else(grant_changed)?;
    let binding = db
        .collection::<Document>(assistant_service_execution::COLLECTION)
        .find_one(
            doc! {"_id":id,"kind":"card_binding","user_id":&owner,"owner_id":&owner,
            "conversation_id":conversation,"api_key_id":&row.api_key_id,"turn_id":turn,
            "expires_at":{"$gt":bson::DateTime::now()}},
        )
        .await?
        .ok_or_else(grant_changed)?;
    let catalog = binding
        .get_str("catalog_service_id")
        .map_err(|_| grant_changed())?;
    let client = cma::registration(db, catalog)
        .await?
        .ok_or_else(grant_changed)?;
    let gateway = CatalogCmaGateway::for_service(state, catalog);
    let deployment = gateway::workspace::deployment(&gateway, &owner)
        .await
        .map_err(|_| grant_changed())?;
    let marker = identity(&client, &deployment);
    if binding.get_str("cma_creation").ok() != Some(marker.as_str()) {
        return Err(grant_changed());
    }
    let operation: Value = bson::from_document(
        binding
            .get_document("operation")
            .map_err(|_| grant_changed())?
            .clone(),
    )
    .map_err(|_| grant_changed())?;
    let args = json!({"operation":operation,"connection_id":binding.get_str("connection_id").map_err(|_|grant_changed())?,
        "effective_owner_id":owner,"execution_binding":binding.get_str("binding").map_err(|_|grant_changed())?,
        "cma_creation":marker});
    if !creation(&operation)
        || row.arguments_digest.as_ref() != Some(&acks::arguments_digest(&args))
    {
        return Err(grant_changed());
    }
    if !assistant_service_execution::creation_binding_matches(
        db,
        binding
            .get_str("connection_id")
            .map_err(|_| grant_changed())?,
        &row.api_key_id,
        binding.get_str("binding").map_err(|_| grant_changed())?,
    )
    .await?
    {
        return Err(grant_changed());
    }
    let parent = canonical_digest(&json!([
        "chat",
        conversation,
        id,
        turn,
        row.arguments_digest
    ]));
    let quota = gateway.creation_quota(&owner).await?;
    let lookup = if preparing {
        cma::Lookup::Review(state, browser)
    } else {
        cma::Lookup::Existing(db, &owner)
    };
    Ok((
        cma::Plan::resolve_with(
            lookup,
            catalog.into(),
            client,
            &deployment,
            &quota,
            missing_connection,
        )
        .await?,
        parent,
    ))
}

pub(crate) async fn prepare_card(
    state: &AppState,
    browser: Browser,
    conversation: &str,
    id: &str,
) -> AppResult<Review> {
    let (plan, parent) = context(state, browser, conversation, id, true).await?;
    plan.review(state, browser, &parent).await
}

pub(crate) async fn allow_card(
    state: &AppState,
    browser: Browser,
    conversation: &str,
    id: &str,
    review: &str,
    actor: &AuditActor,
) -> AppResult<(AssistantAcknowledgement, after_press::Press)> {
    let (plan, parent) = context(state, browser, conversation, id, false).await?;
    let approval = plan.verify(state, browser, &parent, review)?;
    let row = acks::approve_cma_creation(&state.db, actor, conversation, id, &approval).await?;
    Ok((row, approval.after_press()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_exact_creation_actions_have_a_review() {
        for path in [
            "/api/v1/agents",
            "/api/v1/sandboxes",
            "/api/v1/workspaces/tools/agents",
        ] {
            let mut op = json!({"method":"POST","kind":"http","path":path,"body":"digest"});
            assert!(creation(&op));
            op["method"] = json!("GET");
            assert!(!creation(&op));
        }
        for path in [
            "/api/v1/agents/worker/input",
            "/api/v1/agents/",
            "/api/v1/workspaces/../agents",
        ] {
            assert!(!creation(
                &json!({"method":"POST","kind":"http","path":path,"body":"digest"})
            ));
        }
    }
}
