//! Workspace reviewers act as themselves. The worker never adopts a
//! reviewer's account and the reviewer cannot enter the worker's thread.
use super::*;
use crate::{
    crypto::aes::RecordContext,
    models::{
        assistant_agent::{self, AssistantAgent},
        guild_review::{COLLECTION_NAME as REVIEWS, Decision, Review},
        org_membership::{self, OrgMembership},
    },
    mw::auth::{AuthUser, require_first_party_human},
    services::{
        assistant_continuation::canonical_digest,
        audit_service::{self, AuditActor},
        guild::record as envelope,
        org_agent_service::{self as acl, MemberFence},
        security_effect_service,
    },
};
use futures::TryStreamExt;
use mongodb::{IndexModel, options::IndexOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(in crate::services::guild) async fn ensure_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
    db.collection::<Review>(REVIEWS)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"phase":1,"_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"user_id":1,"agent_id":1,"workspace_id":1,"phase":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

fn hidden() -> AppError {
    AppError::NotFound("Workspace request not found".into())
}
fn stale() -> AppError {
    AppError::Conflict("This workspace request changed. Review it again.".into())
}

pub(super) fn reviewable(value: &Value) -> bool {
    // Never substitute a partial preview for a request we cannot display.
    use crate::services::assistant_team_service::looks_secret;
    match value {
        Value::String(s) => !looks_secret(s),
        Value::Array(items) => items.iter().all(reviewable),
        Value::Object(fields) => fields.iter().all(|(k, v)| {
            let field = k
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            !matches!(
                field.as_str(),
                "authorization"
                    | "cookie"
                    | "password"
                    | "apikey"
                    | "accesstoken"
                    | "refreshtoken"
                    | "clientsecret"
                    | "privatekey"
                    | "credential"
                    | "secret"
            ) && !looks_secret(k)
                && reviewable(v)
        }),
        _ => true,
    }
}

tokio::task_local! {
    static SERVICE: Value;
}

/// Include the resolved operation only inside the sealed record. The
/// reviewer still sees the original callable request, never routing metadata.
pub(crate) async fn service_card<T>(
    chat: &acks::ChatAuthority,
    args: &Value,
    input: Option<(&[u8], Option<&str>)>,
    confirm: impl std::future::Future<Output = AppResult<T>>,
) -> AppResult<T> {
    if !chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some())
    {
        return confirm.await;
    }
    let (body, content_type) = input.unwrap_or_default();
    if body.len() > limits::MAX_INPUT_BYTES {
        return Err(AppError::ApprovalUnsupported);
    }
    let data = json!({"connection":args["connection_id"],"binding":args["execution_binding"],
        "operation":args["operation"],"body":std::str::from_utf8(body).map_err(|_|AppError::ApprovalUnsupported)?,
        "content_type":content_type});
    SERVICE.scope(data, confirm).await
}

pub(super) fn service_data() -> Option<Value> {
    SERVICE.try_with(Clone::clone).ok()
}

pub(super) async fn record(
    db: &Database,
    tx: &mut ClientSession,
    row: &Run,
    card: &Card,
) -> AppResult<()> {
    let (state, request) = CALL
        .try_with(|c| c.request.clone())
        .ok()
        .flatten()
        .ok_or(AppError::ApprovalUnsupported)?;
    if card.kind != "action"
        || card.arguments_digest.is_none()
        || card.tool_name.is_none()
        || card.machine_context.is_some()
        || !card.org_maintenance_targets.is_empty()
        || card.automation_update.is_some()
        || card
            .confirmation
            .as_ref()
            .is_some_and(|c| c.image_publication.is_some() || c.key_request.is_some())
        || request["name"].as_str().is_none_or(str::is_empty)
        || !request["arguments"].is_object()
        || !reviewable(&request)
        || crate::services::assistant_team_service::looks_secret(&card.summary)
        || row.pending_call.as_ref() != Some(&canonical_digest(&request))
    {
        return Err(AppError::ApprovalUnsupported);
    }
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&request).map_err(|_| invalid())?);
    if bytes.len() > limits::MAX_INPUT_BYTES {
        return Err(AppError::ApprovalUnsupported);
    }
    let generation = row.record_generation.unwrap_or(row.generation).to_string();
    let path = envelope::path("review", &generation);
    let context = RecordContext::new(REVIEWS, &card.id, &row.user_id, &path)?;
    let sealed = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(&bytes, &context)
            .await?,
    };
    db.collection::<Review>(REVIEWS)
        .insert_one(Review {
            id: card.id.clone(),
            user_id: row.user_id.clone(),
            agent_id: row.agent_id.clone(),
            workspace_id: row.workspace_id.clone(),
            run: row.id.clone(),
            item: row.item.clone(),
            generation: row.generation,
            record_generation: row.record_generation,
            phase: "pending".into(),
            expires_at: DateTime::from_chrono(card.created_at + limits::RECEIPT_TTL),
            sealed: Some(sealed),
            decision: None,
        })
        .session(&mut *tx)
        .await?;
    crate::services::guild::capacity::review_notice(db, tx, row, &card.id).await
}

pub(super) async fn retire(db: &Database, row: &Run) -> AppResult<()> {
    db.collection::<Review>(REVIEWS)
        .delete_one(doc! {"_id":&row.card,"user_id":&row.user_id,"run":&row.id})
        .await?;
    Ok(())
}

async fn participant(
    directory: &Directory,
    row: &Review,
    actor: &str,
) -> AppResult<(String, String)> {
    let ws = WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| hidden())?;
    let binding = directory
        .binding(
            ws.clone(),
            &row.user_id,
            guild_share::OwnerKind::Organization,
        )
        .await
        .map_err(|_| stale())?
        .filter(|b| b.publish && !b.stopped)
        .ok_or_else(hidden)?;
    let id = directory
        .participant(&ws, actor)
        .await
        .map_err(|_| stale())?
        .ok_or_else(hidden)?;
    Ok((id, binding.info.name))
}

struct Candidate {
    workspace_name: String,
    remote: AgentId,
    row: Review,
    thread: Box<AssistantConversation>,
    card: Card,
    agent: String,
    decision: Decision,
    version: String,
    request: Value,
}

#[derive(Serialize)]
pub(crate) struct Details {
    id: String,
    workspace_id: String,
    item: String,
    agent_id: String,
    agent: String,
    organization_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    belongs_to: Option<String>,
    summary: String,
    pub version: String,
    pub request: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    confirmation: Option<ConfirmationDetails>,
}

#[derive(Serialize)]
struct ConfirmationDetails {
    risk: String,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    access_mode: Option<crate::models::assistant_settings::AccessMode>,
}

async fn check(
    state: &AppState,
    actor: &str,
    row: Review,
    directory: &Directory,
) -> AppResult<Candidate> {
    let db = &state.db;
    if !registration::actor_enabled(db, actor).await? {
        return Err(hidden());
    }
    let (agent, rights) = registration::manager(db, actor, &row.agent_id).await?;
    if agent.user_id != row.user_id {
        return Err(hidden());
    }
    let member = db
        .collection::<OrgMembership>(org_membership::COLLECTION_NAME)
        .find_one(doc! {
        "org_user_id":&row.user_id,"member_user_id":actor,"revoked_at":null})
        .await?
        .ok_or_else(hidden)?;
    let run=jobs(db).find_one(doc!{"_id":&row.run,"card":&row.id,"user_id":&row.user_id,"agent_id":&row.agent_id,
        "workspace_id":&row.workspace_id,"item":&row.item,"generation":row.generation,"owner_kind":"organization",
        "reason":WAIT,"revoked":{"$ne":true},"answered":{"$ne":true}}).await?.ok_or_else(hidden)?;
    let thread=Box::new(db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc!{"_id":&run.conversation_id,"user_id":&row.user_id,"guild_run_id":&run.id,"agent_id":&row.agent_id}).await?.ok_or_else(hidden)?);
    let card = Box::pin(super::review(db, &thread, &row.id))
        .await?
        .filter(|c| c.status == "pending" && c.kind == "action" && c.expires_at > Utc::now())
        .ok_or_else(hidden)?;
    let (participant, workspace_name) = participant(directory, &row, actor).await?;
    let decision = Decision {
        membership: member.id,
        eligibility: rights.eligibility_revision,
        maintenance: agent.org_maintain_revision,
        participant,
    };
    let generation = row.record_generation.unwrap_or(row.generation).to_string();
    let path = envelope::path("review", &generation);
    let context = RecordContext::new(REVIEWS, &row.id, &row.user_id, &path)?;
    let bytes = state
        .encryption_keys
        .decrypt_record(&row.sealed.as_ref().ok_or_else(hidden)?.bytes, &context)
        .await?;
    let request: Value = serde_json::from_slice(&bytes).map_err(|_| hidden())?;
    if run.pending_call.as_ref() != Some(&canonical_digest(&request)) || !reviewable(&request) {
        return Err(hidden());
    }
    let version = canonical_digest(&json!([
        actor,
        row.id,
        row.generation,
        decision,
        run.pending_call,
        card.arguments_digest,
        card.summary
    ]));
    Ok(Candidate {
        remote: AgentId::try_from(run.remote_id).map_err(|_| hidden())?,
        workspace_name,
        row,
        thread,
        card,
        agent: agent.name,
        decision,
        version,
        request,
    })
}

pub(crate) async fn details(state: &AppState, auth: &AuthUser, id: &str) -> AppResult<Details> {
    require_first_party_human(auth)?;
    let review = load(state, &auth.user_id.to_string(), id).await?;
    Ok(Details {
        id: review.row.id,
        workspace_id: review.row.workspace_id,
        item: review.row.item,
        agent_id: review.row.agent_id,
        agent: review.agent,
        belongs_to: crate::services::guild::owners::visible_organization(
            &state.db,
            &auth.user_id.to_string(),
            &review.row.user_id,
        )
        .await,
        organization_id: review.row.user_id,
        summary: review.card.summary,
        version: review.version,
        // Keep large integer identifiers exact when the browser displays the JSON.
        request: serde_json::to_string_pretty(&review.request).map_err(|_| hidden())?,
        confirmation: review
            .card
            .confirmation
            .map(|confirmation| ConfirmationDetails {
                risk: confirmation.risk,
                reason: confirmation.reason,
                access_mode: confirmation.access_mode,
            }),
    })
}

pub(in crate::services::guild) async fn can_review(
    state: &AppState,
    actor: &str,
    card: &str,
) -> bool {
    Box::pin(load(state, actor, card)).await.is_ok()
}

async fn load(state: &AppState, actor: &str, id: &str) -> AppResult<Candidate> {
    let row = state
        .db
        .collection::<Review>(REVIEWS)
        .find_one(doc! {"_id":id,"phase":"pending","expires_at":{"$gt":DateTime::now()}})
        .await?
        .ok_or_else(hidden)?;
    tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
        let directory = Directory::connect(state).await.map_err(|_| stale())?;
        Box::pin(check(state, actor, row, &directory)).await
    })
    .await
    .map_err(|_| stale())?
}

pub(in crate::services::guild) async fn recipient(
    state: &AppState,
    actor: &str,
    card: &str,
) -> AppResult<()> {
    Box::pin(load(state, actor, card)).await.map(|_| ())
}

#[derive(Serialize)]
pub(crate) struct Summary {
    workspace_name: String,
    item_title: String,
    id: String,
    workspace_id: String,
    item: String,
    agent: String,
    agent_id: String,
    organization_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    belongs_to: Option<String>,
}
#[derive(Serialize)]
pub(crate) struct Page {
    partial: bool,
    items: Vec<Summary>,
    next: Option<String>,
}

pub(crate) async fn list(
    state: &AppState,
    auth: &AuthUser,
    after: Option<String>,
) -> AppResult<Page> {
    require_first_party_human(auth)?;
    let actor = auth.user_id.to_string();
    let db = &state.db;
    if !registration::actor_enabled(db, &actor).await? {
        return Ok(Page {
            partial: false,
            items: vec![],
            next: None,
        });
    }
    let orgs = db
        .collection::<OrgMembership>(org_membership::COLLECTION_NAME)
        .distinct(
            "org_user_id",
            doc! {"member_user_id":&actor,"role":{"$in":["member","admin"]},"revoked_at":null},
        )
        .await?;
    let mut filter =
        doc! {"user_id":{"$in":orgs},"phase":"pending","expires_at":{"$gt":DateTime::now()}};
    if let Some(after) = after {
        uuid::Uuid::parse_str(&after).map_err(|_| hidden())?;
        filter.insert("_id", doc! {"$gt":after});
    }
    let mut rows: Vec<Review> = db
        .collection(REVIEWS)
        .find(filter)
        .sort(doc! {"_id":1})
        .limit(21)
        .await?
        .try_collect()
        .await?;
    let next = (rows.len() == 21).then(|| rows[19].id.clone());
    rows.truncate(20);
    let mut page = Page {
        items: vec![],
        next,
        partial: false,
    };
    if rows.is_empty() {
        return Ok(page);
    }
    let deadline = tokio::time::Instant::now() + limits::DIRECTORY_TIMEOUT;
    let Ok(Ok(directory)) = tokio::time::timeout_at(deadline, Directory::connect(state)).await
    else {
        page.partial = true;
        return Ok(page);
    };
    // An unavailable workspace cannot spend a fresh timeout on each row.
    use futures::{StreamExt, stream};
    let checks = stream::iter(rows)
        .map(|row| async {
            let review = Box::pin(check(state, &actor, row, &directory)).await?;
            let row = review.row;
            let ws = WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| hidden())?;
            let item = directory
                .client
                .as_agent(&review.remote)
                .get_work_item(&ws, &row.item)
                .await
                .map_err(|_| stale())?;
            if item.id.as_str() != row.item || item.workspace_id != ws {
                return Err(stale());
            }
            Ok(Summary {
                workspace_name: review.workspace_name,
                item_title: item.title,
                id: row.id,
                workspace_id: row.workspace_id,
                item: row.item,
                agent: review.agent,
                agent_id: row.agent_id,
                belongs_to: crate::services::guild::owners::visible_organization(
                    db,
                    &actor,
                    &row.user_id,
                )
                .await,
                organization_id: row.user_id,
            })
        })
        .buffer_unordered(4);
    tokio::pin!(checks);
    loop {
        match tokio::time::timeout_at(deadline, checks.next()).await {
            Ok(None) => break,
            Ok(Some(Ok(item))) => page.items.push(item),
            Ok(Some(Err(AppError::NotFound(_) | AppError::Forbidden(_)))) => {}
            Ok(Some(Err(_))) => page.partial = true,
            Err(_) => {
                page.partial = true;
                break;
            }
        }
    }
    page.items.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(page)
}

async fn fence(
    db: &Database,
    tx: &mut ClientSession,
    row: &Review,
    decision: &Decision,
) -> AppResult<String> {
    let member = db
        .collection::<OrgMembership>(org_membership::COLLECTION_NAME)
        .find_one(doc! {
        "_id":&decision.membership,"org_user_id":&row.user_id,"revoked_at":null})
        .session(&mut *tx)
        .await?
        .ok_or_else(stale)?;
    let actor = member.member_user_id;
    let agent=db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME).find_one_and_update(
        doc!{"_id":&row.agent_id,"user_id":&row.user_id,"kind":"specialist","destroyed_at":null},
        doc!{"$inc":{"thread_fence":1_i64}}
    ).session(&mut *tx).await?.ok_or_else(stale)?;
    let rights =
        acl::member_rights_in_session(db, tx, &actor, &agent, MemberFence::MemberAndOrg).await?;
    if !(rights.can_govern || rights.can_maintain)
        || rights.eligibility_revision != decision.eligibility
        || agent.org_maintain_revision != decision.maintenance
        || !registration::actor_enabled(db, &actor).await?
    {
        return Err(stale());
    }
    let digest = crate::services::guild::organization::grant_digest(&agent)?;
    if db.collection::<Share>(guild_share::COLLECTION_NAME).update_one(
        doc!{"agent_id":&row.agent_id,"workspace_id":&row.workspace_id,"user_id":&row.user_id,"status":"active",
            "generation":row.generation,"desired":true,"organization.requires_confirmation":false,"organization.grant_digest":digest},
        doc!{"$inc":{"work_revision":1_i64}}).session(tx).await?.matched_count!=1 {return Err(stale())}
    Ok(actor)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Answer {
    pub version: String,
    pub allow: bool,
}

pub(crate) async fn decide(
    state: &AppState,
    auth: &AuthUser,
    id: &str,
    answer: Answer,
) -> AppResult<()> {
    require_first_party_human(auth)?;
    let db = &state.db;
    let actor = AuditActor::from_auth_user(auth);
    let candidate = Box::pin(load(state, &actor.user_id, id)).await?;
    if candidate.version != answer.version {
        return Err(stale());
    }
    transaction_service::run_db_only(db,&(db,actor,candidate,answer.allow), |tx,(db,actor,c,allow)| Box::pin(async move{
        let row=&c.row;
        if fence(db,tx,row,&c.decision).await?!=actor.user_id {return Err(stale())}
        let decision=if *allow{bson::to_bson(&c.decision).map_err(|_|invalid())?}else{bson::Bson::Null};
        if db.collection::<Review>(REVIEWS).update_one(doc!{"_id":&row.id,"run":&row.run,"phase":"pending","expires_at":{"$gt":DateTime::now()}},
            doc!{"$set":{"phase":"decided","sealed":null,"decision":decision}}).session(&mut *tx).await?.matched_count!=1{return Err(stale())}
        let status=if *allow{"allowed"}else{"denied"};
        if db.collection::<Card>(ACKS).update_one(doc!{"_id":&row.id,"user_id":&row.user_id,"conversation_id":&c.thread.id,
            "api_key_id":&c.card.api_key_id,"arguments_digest":&c.card.arguments_digest,
            "continuation_receipt_id":&row.run,"status":"pending","decider":"user","kind":"action","expires_at":{"$gt":DateTime::now()}},
            doc!{"$set":{"status":status,"decided_by":"user"},"$currentDate":{"decided_at":true}})
            .session(&mut *tx).await?.matched_count!=1{return Err(stale())}
        let mut decided=c.card.clone();
        decided.status=status.into();
        super::decide(db,tx,&c.thread,&decided).await?;
        let intent=audit_service::required::intent(Some(actor),"assistant.workspace.decision",Some(json!({
            "owner_id":row.user_id,"agent_id":row.agent_id,"workspace_id":row.workspace_id,"run_id":row.run,"card_id":row.id,"decision":status
        })))?;
        security_effect_service::enqueue_in_session(db,tx,&[intent]).await
    })).await?;
    if let Some(config) = &state.guild {
        let _ = config.wake.send(());
    }
    Ok(())
}

pub(crate) async fn bind(
    state: &AppState,
    chat: &acks::ChatAuthority,
    mut call: Call,
    request: Value,
    card: Option<&str>,
) -> AppResult<Call> {
    if canonical_digest(&request) != call.identity {
        return Err(invalid());
    }
    if call.retry {
        let id = card.ok_or_else(invalid)?;
        let mut row = state
            .db
            .collection::<Review>(REVIEWS)
            .find_one(
                doc! {"_id":id,"phase":"decided","user_id":&chat.user_id,"agent_id":&chat.agent_id},
            )
            .await?
            .ok_or_else(stale)?;
        let proof = row.decision.take().ok_or_else(stale)?;
        let member = state
            .db
            .collection::<OrgMembership>(org_membership::COLLECTION_NAME)
            .find_one(doc! {
            "_id":&proof.membership,"org_user_id":&row.user_id,"revoked_at":null})
            .await?
            .ok_or_else(stale)?;
        let (current, _) = tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
            let directory = Directory::connect(state).await.map_err(|_| stale())?;
            participant(&directory, &row, &member.member_user_id).await
        })
        .await
        .map_err(|_| stale())??;
        if current != proof.participant {
            return Err(stale());
        }
        call.proof = Some(proof);
    }
    call.request = Some((state.clone(), request));
    Ok(call)
}

// Transfer only the original unused decision, never a grant inferred from
// funding. Keep its expiry, exact call and reviewer through key rotation.
pub(super) async fn carry(
    db: &Database,
    tx: &mut ClientSession,
    prior: &Run,
    next: &str,
    thread: &AssistantConversation,
    identity: &str,
) -> AppResult<Option<String>> {
    let id = prior.resumed_card.as_ref().ok_or_else(invalid)?;
    let receipt = prior
        .approval_receipt
        .as_ref()
        .or(prior.checkpoint.as_ref())
        .ok_or_else(invalid)?;
    let filter = doc! {"_id":id,"user_id":&prior.user_id,"conversation_id":&thread.id,
    "requester_agent_id":&prior.agent_id,"api_key_id":&thread.credential_api_key_id,
    "kind":"action","decider":"user","decided_by":"user","status":"allowed",
    "continuation_receipt_id":receipt,"expires_at":{"$gt":DateTime::now()}};
    if db
        .collection::<Card>(ACKS)
        .update_one(filter, doc! {"$set":{"api_key_id":next,"status":"binding"}})
        .session(&mut *tx)
        .await?
        .matched_count
        == 0
    {
        return Ok(None);
    }
    let mut original = doc! {"user_id":&prior.user_id,"agent_id":&prior.agent_id,
    "workspace_id":&prior.workspace_id,"item":&prior.item,"generation":prior.generation};
    let mut review = original.clone();
    review.extend(doc! {"_id":id,"run":receipt,"phase":"decided","decision":{"$type":"object"}});
    original.extend(
        doc! {"_id":receipt,"card":id,"pending_call":identity,"answered":true,
        "owner_kind":"organization","runtime_id":&prior.runtime_id,"remote_id":&prior.remote_id,
        "conversation_id":&thread.id,"reason":"continued","revoked":{"$ne":true}},
    );
    if jobs(db)
        .find_one(original)
        .session(&mut *tx)
        .await?
        .is_none()
        || db
            .collection::<Review>(REVIEWS)
            .find_one(review)
            .session(tx)
            .await?
            .is_none()
    {
        return Err(stale());
    }
    Ok(Some(receipt.clone()))
}

pub(super) async fn consume(
    db: &Database,
    tx: &mut ClientSession,
    run: &Run,
    id: &str,
) -> AppResult<()> {
    let row=db.collection::<Review>(REVIEWS).find_one_and_delete(doc!{"_id":id,"phase":"decided",
        "user_id":&run.user_id,"workspace_id":&run.workspace_id,"agent_id":&run.agent_id,"item":&run.item,
        "generation":run.generation,"run":run.approval_receipt.as_ref().or(run.checkpoint.as_ref())}).session(&mut *tx).await?.ok_or_else(stale)?;
    let proof = row.decision.as_ref().ok_or_else(stale)?;
    if !CALL
        .try_with(|c| {
            c.proof.as_ref() == Some(proof) && run.approved_call.as_ref() == Some(&c.identity)
        })
        .unwrap_or(false)
    {
        return Err(stale());
    }
    fence(db, tx, &row, proof).await?;
    Ok(())
}

pub(crate) async fn rebind(
    db: &Database,
    tx: &mut ClientSession,
    claim: &ClaimInput,
    thread: &AssistantConversation,
    key: &str,
) -> AppResult<()> {
    let row = jobs(db)
        .find_one(
            doc! {"_id":&claim.marker.run_id,"checkpoint":&claim.checkpoint,
            "conversation_id":&thread.id,"owner_kind":"organization","phase":"running"},
        )
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    // A nonblocking question can be awaiting its answer without any children.
    // Unsent calls retain the original run in their digest, checked at dispatch.
    if row.has_children || row.communication_revision > 0 {
        db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME).update_many(
            doc!{"parent.run":&row.id,"user_id":&row.user_id,"agent_id":&row.agent_id,"workspace_id":&row.workspace_id,
                "generation":row.generation,"owner_kind":"organization","conversation_id":&thread.id,"credential_id":&thread.credential_api_key_id},
            doc!{"$set":{"credential_id":key}}
        ).session(&mut *tx).await?;
    }
    if row.approved_call.is_some() && db.collection::<Card>(ACKS).update_one(
        doc!{"_id":row.resumed_card.as_ref().ok_or_else(invalid)?,"user_id":&row.user_id,"conversation_id":&thread.id,
            "api_key_id":&row.id,"status":"binding","continuation_receipt_id":row.approval_receipt.as_ref().or(row.checkpoint.as_ref()),"kind":"action","decided_by":"user"},
        doc!{"$set":{"api_key_id":key,"status":"allowed"}}
    ).session(tx).await?.matched_count!=1 {return Err(invalid())}
    Ok(())
}
