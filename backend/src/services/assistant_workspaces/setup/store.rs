use super::*;
use crate::{
    crypto::aes::RecordContext,
    models::{
        assistant_conversation,
        workspace_proposal::{COLLECTION_NAME, Proposal},
    },
    services::{
        assistant_continuation::canonical_digest, audit_service, erasure_admission, guild::record,
        transaction_service,
    },
};
use crate::{models::session, services::session_authority};
use mongodb::{ClientSession, IndexModel, options::IndexOptions};
use zeroize::Zeroizing;

pub(super) const MAX_OPEN: u64 = 8;
pub(super) const MAX_VERSIONS: i64 = 32;
pub(super) const MAX_LIST: i64 = 50;

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let index = |keys| IndexModel::builder().keys(keys).build();
    db.collection::<Document>(crate::models::workspace_github_hook::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"scope":1,"trigger_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::workspace_cma_link::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"share_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::workspace_template::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"template_id":1,"generation":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            index(doc! {"user_id":1,"current":1,"template_id":1}),
            index(doc! {"shares.id":1}),
            index(doc! {"shares.secret_hash":1}),
            index(doc! {"shares.organization_id":1}),
        ])
        .await?;
    db.collection::<Document>(crate::models::workspace_request::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"client":1,"key":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            index(doc! {"user_id":1,"created_at":-1}),
            index(doc! {"state":1,"due_at":1}),
            index(doc! {"state":1,"expires_at":1}),
            index(doc! {"secret_until":1}),
            IndexModel::builder()
                .keys(doc! {"purge_at":1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        ])
        .await?;
    db.collection::<Proposal>(COLLECTION_NAME)
        .create_indexes([
            index(doc! {"user_id":1,"_id":1}),
            index(doc! {"user_id":1,"cma.workspace":1,"created_at":-1,"_id":-1}),
            IndexModel::builder()
                .keys(doc! {"user_id":1,"plan_client":1,"plan_key":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"plan_key":{"$exists":true}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"user_id":1,"created_at":-1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"plan_client":{"$exists":true}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"reconnect.due_at":1})
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
            index(doc! {"creation.paused":1,"creation.complete":1,"creation.due_at":1}),
            index(doc! {"user_id":1,"conversation_id":1,"phase":1,"created_at":-1}),
            IndexModel::builder()
                .keys(doc! {"user_id":1,"proposal_id":1,"phase":1,"generation":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        ])
        .await?;
    Ok(())
}

impl From<mongodb::error::Error> for Error {
    fn from(_: mongodb::error::Error) -> Self {
        Error::Unavailable
    }
}

pub(super) fn reference(head: &Proposal) -> Value {
    json!({"proposal_id":head.proposal_id,"version":head.generation,"conversation_id":head.conversation_id,
        "turn_id":head.turn_id,"digest":head.digest,"creating":head.creation.is_some(),"expires_at":head.expires_at,
        "setup_status":head.creation.as_ref().map(apply::status),
        "status":if head.approved_at.is_some(){"approved"}else{"draft"}})
}

pub(super) async fn list(db: &Database, owner: &str, conversation: &str) -> Result<Value> {
    let proposals: Vec<_> = db.collection::<Proposal>(COLLECTION_NAME)
        .find(doc!{"user_id":owner,"conversation_id":conversation,"phase":"head","expires_at":{"$gt":bson::DateTime::now()}})
        .sort(doc!{"created_at":-1,"_id":-1}).limit(MAX_LIST).await?.try_collect().await?;
    let mut proposals = proposals;
    filter_visible(db, owner, &mut proposals).await;
    Ok(json!({"proposals":proposals.iter().map(reference).collect::<Vec<_>>()}))
}

pub(super) async fn filter_visible(db: &Database, owner: &str, rows: &mut Vec<Proposal>) {
    if rows.iter().any(|r| r.from_template == Some(true)) && !templates::visible(db, owner).await {
        rows.retain(|r| r.from_template != Some(true));
    }
}

pub(super) async fn current(db: &Database, owner: &str, id: &str) -> Result<Proposal> {
    let head = db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {"user_id":owner,"_id":id,"phase":"head"})
        .await?
        .ok_or(Error::Missing)?;
    if head.expires_at <= Utc::now() {
        return Err(Error::Reason(reqwest::StatusCode::GONE, "expired"));
    }
    Ok(head)
}

pub(super) fn digest(row: &Proposal, payload: &Value) -> String {
    canonical_digest(&json!([
        row.user_id,
        row.proposal_id,
        row.conversation_id,
        row.turn_id,
        row.generation,
        row.draft_expires_at
            .unwrap_or(row.expires_at)
            .timestamp_millis(),
        payload
    ]))
}

pub(super) async fn open(
    state: &AppState,
    head: &Proposal,
    version: i64,
) -> Result<(Proposal, Value)> {
    if version < 1 || version > head.generation {
        return Err(Error::Missing);
    }
    let row = state.db.collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc!{"user_id":&head.user_id,"proposal_id":&head.id,"phase":"proposal","generation":version})
        .await?.ok_or(Error::Missing)?;
    if row.conversation_id != head.conversation_id
        || row.turn_id != head.turn_id
        || row.draft_expires_at.unwrap_or(row.expires_at)
            != head.draft_expires_at.unwrap_or(head.expires_at)
        || (version == head.generation && head.digest != row.digest)
    {
        return Err(Error::Unavailable);
    }
    let mut payload = version_payload(state, &row).await?;
    if let Some(links) = payload.as_object_mut().and_then(|p| p.remove("role_links")) {
        if head.creation.is_none() {
            return Err(Error::Unavailable);
        }
        let discarded = payload
            .as_object_mut()
            .ok_or(Error::Unavailable)?
            .remove("discarded_instructions")
            .is_some();
        if templates::role::restore(state, &row.user_id, &links, &mut payload).await?
            && !discarded
            && digest(&row, &payload) != row.digest
        {
            return Err(Error::Unavailable);
        }
    }
    Ok((row, payload))
}

async fn version_payload(state: &AppState, row: &Proposal) -> Result<Value> {
    let mut payload = unseal(state, row).await?;
    let fields = payload.as_object_mut().ok_or(Error::Unavailable)?;
    if let Some(binding) = fields.remove("role_binding") {
        if !fields.contains_key("role_links")
            || binding != digest(row, &json!([row.digest, payload]))
        {
            return Err(Error::Unavailable);
        }
    } else if fields.contains_key("role_links") || digest(row, &payload) != row.digest {
        return Err(Error::Unavailable);
    }
    Ok(payload)
}

fn origin<'a>(payload: &'a Value, reference: &'a str) -> &'a str {
    payload["role_origins"][reference]
        .as_str()
        .unwrap_or(reference)
}

pub(super) fn carry_roles(payload: &mut Value, previous: &Value) -> Result<()> {
    let old = previous["plan"]["agents"]
        .as_array()
        .ok_or(Error::Unavailable)?;
    let agents = payload["plan"]["agents"]
        .as_array()
        .ok_or(Error::Unavailable)?;
    let mut origins = serde_json::Map::new();
    let matches = |a: &Value, b: &Value| {
        a["kind"] == b["kind"]
            && ["id", "name", "job"]
                .iter()
                .any(|&key| a[key].is_string() && a[key] == b[key])
    };
    for agent in agents {
        let reference = agent["ref"].as_str().ok_or(Error::Unavailable)?;
        let same_ref = old.iter().find(|other| other["ref"] == reference);
        let prior = same_ref.or_else(|| {
            let mut candidates = old.iter().filter(|a| matches(agent, a));
            let candidate = candidates.next()?;
            if candidates.next().is_some()
                || agents.iter().any(|other| {
                    other["ref"] == candidate["ref"]
                        || (other["ref"] != reference && matches(candidate, other))
                })
            {
                return None;
            }
            Some(candidate)
        });
        if let Some(prior) = prior {
            let original = origin(previous, prior["ref"].as_str().ok_or(Error::Unavailable)?);
            if original != reference {
                origins.insert(reference.to_owned(), json!(original));
            }
        } else {
            origins.insert(reference.to_owned(), json!(Uuid::new_v4()));
        }
    }
    if !origins.is_empty() {
        payload["role_origins"] = Value::Object(origins);
    }
    Ok(())
}

#[derive(Clone, Default)]
pub(super) struct RoleLinks {
    versions: Vec<(String, bson::Binary)>,
    history: Option<Proposal>,
}

impl RoleLinks {
    async fn bind(
        &mut self,
        state: &AppState,
        mut row: Proposal,
        mut payload: Value,
    ) -> Result<()> {
        payload["role_binding"] = json!(digest(&row, &json!([row.digest, payload])));
        seal(state, &mut row, &payload).await?;
        self.versions
            .push((row.id, row.sealed.ok_or(Error::Unavailable)?));
        Ok(())
    }

    pub(super) async fn persist(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        owner: &str,
    ) -> AppResult<()> {
        let rows = db.collection::<Proposal>(COLLECTION_NAME);
        if let Some(history) = &self.history {
            rows.insert_one(history).session(&mut *tx).await?;
        }
        for (version, sealed) in &self.versions {
            let write = rows
                .update_one(
                    doc! {"_id":version, "user_id":owner, "phase":"proposal"},
                    doc! {"$set":{"sealed":sealed}},
                )
                .session(&mut *tx)
                .await?;
            if write.matched_count != 1 {
                return Err(AppError::Conflict("Review changed".into()));
            }
        }
        Ok(())
    }
}

const ROLE_TEXTS: [(&str, &str); 3] = [
    ("/plan/agents", "instructions"),
    ("/template/plan/agents", "instructions"),
    ("/resolved/agents", "template_instructions"),
];

fn remove_text(entry: &mut Value, path: &str, field: &str) -> Result<()> {
    if path == "/template/plan/agents" {
        entry[field] = json!("");
    } else {
        entry
            .as_object_mut()
            .ok_or(Error::Unavailable)?
            .remove(field);
    }
    Ok(())
}

async fn discard_unmatched(state: &AppState, head: &Proposal) -> Result<RoleLinks> {
    let (_, approved) = open(state, head, head.generation).await?;
    let live: std::collections::HashSet<_> = approved["plan"]["agents"]
        .as_array()
        .ok_or(Error::Unavailable)?
        .iter()
        .filter_map(|a| a["ref"].as_str())
        .map(|r| origin(&approved, r))
        .collect();
    let mut rows = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find(doc! {"user_id":&head.user_id, "proposal_id":&head.id, "phase":"proposal"})
        .await?;
    let mut links = RoleLinks::default();
    while let Some(row) = rows.try_next().await? {
        let mut payload = version_payload(state, &row).await?;
        let mut changed = false;
        let origins = payload["role_origins"].clone();
        for (path, field) in ROLE_TEXTS {
            let Some(entries) = payload.pointer_mut(path).and_then(Value::as_array_mut) else {
                continue;
            };
            for entry in entries {
                if entry[field].as_str().is_none_or(str::is_empty) {
                    continue;
                }
                let reference = entry["ref"].as_str().ok_or(Error::Unavailable)?;
                let original = if path == "/template/plan/agents" {
                    reference
                } else {
                    origins[reference].as_str().unwrap_or(reference)
                };
                if !live.contains(original) {
                    remove_text(entry, path, field)?;
                    changed = true;
                }
            }
        }
        if changed {
            payload["role_links"] = json!({});
            payload["discarded_instructions"] = json!(true);
            links.bind(state, row, payload).await?;
        }
    }
    Ok(links)
}

pub(super) async fn link_role(
    state: &AppState,
    head: &Proposal,
    approved: &Value,
    agent: &schema::Agent,
    role: &crate::models::workspace_template::Template,
    consent: &str,
) -> Result<RoleLinks> {
    let original = origin(approved, &agent.reference);
    let mut history = initial_for(&head.user_id, &head.conversation_id, &head.turn_id)?;
    history.id = consent.to_owned();
    history.expires_at = head.expires_at;
    history.draft_expires_at = Some(head.expires_at);
    history.phase = "proposal".into();
    history.proposal_id = role.template_id.clone();
    history.generation = role.generation;
    let mut texts: Vec<String> = Vec::new();
    let mut versions = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find(doc! {"user_id":&head.user_id, "proposal_id":&head.id, "phase":"proposal"})
        .await?;
    let mut links = RoleLinks::default();
    let mut current = false;
    while let Some(row) = versions.try_next().await? {
        let mut payload = version_payload(state, &row).await?;
        let mut paths = vec![];
        let mut earlier = serde_json::Map::new();
        for (path, field) in ROLE_TEXTS {
            let Some(agents) = payload.pointer(path).and_then(Value::as_array) else {
                continue;
            };
            let Some(i) = agents.iter().position(|a| {
                a["ref"].as_str().is_some_and(|r| {
                    if path == "/template/plan/agents" {
                        r == original
                    } else {
                        origin(&payload, r) == original
                    }
                })
            }) else {
                continue;
            };
            let path_to_agent = format!("{path}/{i}");
            let entry = payload
                .pointer_mut(&path_to_agent)
                .ok_or(Error::Unavailable)?;
            let Some(text) = entry[field].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            if field == "instructions" && Some(text) == agent.instructions.as_deref() {
                current |= path == "/plan/agents"
                    && row.generation == head.generation
                    && row.digest == head.digest
                    && entry["ref"] == agent.reference;
                paths.push(path_to_agent);
            } else {
                let index = texts.iter().position(|s| s == text).unwrap_or_else(|| {
                    texts.push(text.to_owned());
                    texts.len() - 1
                });
                earlier.insert(format!("{path_to_agent}/{field}"), json!(index));
            }
            remove_text(entry, path, field)?;
        }
        if paths.is_empty() && earlier.is_empty() {
            continue;
        }
        if !paths.is_empty() {
            payload["role_links"][&role.id] = json!(paths);
        }
        if !earlier.is_empty() {
            payload["role_links"][&history.id] = Value::Object(earlier);
        }
        links.bind(state, row, payload).await?;
    }
    if !texts.is_empty() {
        let content = json!(texts);
        bind_intent(&mut history, &content);
        seal(state, &mut history, &content).await?;
        links.history = Some(history);
    }
    (current || agent.instructions.is_none())
        .then_some(links)
        .ok_or(Error::Changed)
}

// A stand-alone, short-lived intent has no mutable creation head.
pub(super) fn bind_intent(row: &mut Proposal, payload: &Value) {
    row.digest = digest(row, payload);
}

pub(super) async fn open_intent(state: &AppState, row: &Proposal) -> Result<Value> {
    let payload = unseal(state, row).await?;
    if digest(row, &payload) != row.digest {
        return Err(Error::Changed);
    }
    Ok(payload)
}

pub(super) async fn seal(state: &AppState, row: &mut Proposal, payload: &Value) -> Result<()> {
    let plain = Zeroizing::new(serde_json::to_vec(payload).map_err(|_| Error::Invalid)?);
    if plain.len() > 2 * 1024 * 1024 {
        return Err(Error::Invalid);
    }
    row.sealed = Some(bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: state
            .encryption_keys
            .encrypt_record(
                &plain,
                &RecordContext::new(
                    COLLECTION_NAME,
                    &row.id,
                    &row.user_id,
                    &record::path("proposal", &row.generation.to_string()),
                )?,
            )
            .await?,
    });
    Ok(())
}

pub(super) async fn unseal(state: &AppState, row: &Proposal) -> Result<Value> {
    let sealed = row.sealed.as_ref().ok_or(Error::Unavailable)?;
    let plain = state
        .encryption_keys
        .decrypt_record(
            &sealed.bytes,
            &RecordContext::new(
                COLLECTION_NAME,
                &row.id,
                &row.user_id,
                &record::path("proposal", &row.generation.to_string()),
            )?,
        )
        .await?;
    let payload = serde_json::from_slice(&plain).map_err(|_| Error::Unavailable)?;
    Ok(payload)
}

pub(super) fn initial(chat: &ChatAuthority) -> Result<Proposal> {
    initial_for(
        &chat.user_id,
        &chat.conversation_id,
        chat.turn_id.as_deref().ok_or(Error::Refused)?,
    )
}
pub(super) fn initial_for(owner: &str, conversation: &str, turn: &str) -> Result<Proposal> {
    let id = Uuid::new_v4().to_string();
    let now = bson::DateTime::now().to_chrono();
    Ok(Proposal {
        id: id.clone(),
        proposal_id: id,
        user_id: owner.to_owned(),
        conversation_id: conversation.to_owned(),
        turn_id: turn.to_owned(),
        phase: "head".into(),
        generation: 0,
        digest: String::new(),
        sealed: None,
        confirmed: vec![],
        draft_expires_at: None,
        creation: None,
        write_attempts: Default::default(),
        reconnect: None,
        app_plan: None,
        from_template: None,
        cma: None,
        approved_at: None,
        created_at: now,
        expires_at: now + chrono::Duration::days(7),
    })
}

pub(super) enum Write<'a> {
    Revision(&'a Value),
    TemplateThread(
        &'a Value,
        &'a str,
        &'a crate::models::assistant_agent::AssistantAgent,
    ),
    Confirm(i32),
    Approve,
    Decline(crate::models::workspace_proposal::Creation),
    Create(crate::models::workspace_proposal::Creation),
    CreateTeam(crate::models::workspace_proposal::Creation, usize),
}

pub(super) async fn save(
    state: &AppState,
    actor: Actor<'_>,
    old: &Proposal,
    write: Write<'_>,
) -> Result<Proposal> {
    let mut next = old.clone();
    let mut version = None;
    let mut discarded = RoleLinks::default();
    if let Write::CreateTeam(_, size) = &write {
        next.confirmed = (0..*size as i32).collect();
    }
    let thread = if let Write::TemplateThread(_, title, bot) = &write {
        Some((*bot, *title))
    } else {
        None
    };
    let event = match write {
        Write::Revision(payload) | Write::TemplateThread(payload, ..) => {
            if payload.get("template").is_some() {
                if !templates::visible(&state.db, &old.user_id).await {
                    return Err(Error::Missing);
                }
                next.from_template = Some(true);
            }
            if next.generation >= MAX_VERSIONS {
                return Err(schema::issue("version", "version_limit"));
            }
            if payload["plan"]["departments"]
                .as_array()
                .is_some_and(|rows| {
                    rows.iter()
                        .any(|d| d.get("instructions").is_some() || d.get("description").is_some())
                })
                || payload["plan"]["goal"] == ""
                || old.app_plan.is_some()
            {
                security_readiness_service::require_serving(&state.db, plans::READY).await?;
            }
            let mut plan: Plan =
                serde_json::from_value(payload["plan"].clone()).map_err(|_| Error::Invalid)?;
            templates::skills::restore(&mut plan, &payload["resolved"])?;
            templates::review_ready(state, &plan, &old.user_id).await?;
            if old.generation > 0 && payload["receipt"].is_null() {
                // A private edit is a new plan. Never send its results to the app.
                next.app_plan = None;
            }
            next.generation += 1;
            next.confirmed.clear();
            next.digest = digest(&next, payload);
            let mut row = next.clone();
            row.id = Uuid::new_v4().to_string();
            row.phase = "proposal".into();
            row.app_plan = None;
            row.created_at = bson::DateTime::now().to_chrono();
            seal(state, &mut row, payload).await?;
            version = Some(row);
            if old.generation == 0 {
                "workspace_proposal_drafted"
            } else {
                "workspace_proposal_revised"
            }
        }
        Write::Confirm(index) => {
            if !next.confirmed.contains(&index) {
                next.confirmed.push(index);
            }
            "workspace_access_confirmed"
        }
        Write::Create(run) | Write::CreateTeam(run, _) => {
            security_readiness_service::require_serving(&state.db, CREATE_READY).await?;
            next.approved_at = Some(bson::DateTime::now().to_chrono());
            if old.generation > 1 {
                discarded = Box::pin(discard_unmatched(state, old)).await?;
            }
            next.draft_expires_at = Some(next.expires_at);
            next.expires_at =
                chrono::DateTime::from_timestamp(253402300799, 0).ok_or(Error::Unavailable)?;
            next.creation = Some(run);
            "workspace_creation_approved"
        }
        Write::Decline(run) => {
            next.approved_at = Some(bson::DateTime::now().to_chrono());
            next.creation = Some(run);
            "workspace_proposal_declined"
        }
        Write::Approve => {
            next.approved_at = Some(bson::DateTime::now().to_chrono());
            "workspace_proposal_approved"
        }
    };
    actor.check(state, true).await?;
    let db = &state.db;

    let inputs = (
        state, actor, old, &next, &version, event, &thread, &discarded,
    );
    transaction_service::run_db_only(
        db,
        &inputs,
        |tx, &(state, actor, old, next, version, event, thread, discarded)| {
            Box::pin(async move {
                if let Some((bot, title)) = thread {
                    Box::pin(plans::chat(state, tx, old, bot, title, "NyxBot")).await?;
                }
                discarded.persist(&state.db, tx, &old.user_id).await?;
                Box::pin(persist(
                    tx,
                    &state.db,
                    actor,
                    old,
                    next,
                    version.as_ref(),
                    event,
                ))
                .await
            })
        },
    )
    .await
    .map_err(|e| match e {
        AppError::Conflict(_) if old.generation == 0 => schema::issue("plan", "draft_limit"),
        AppError::Conflict(_) => Error::Changed,
        other => other.into(),
    })?;
    Ok(next)
}

// Check the live credential again inside each transaction attempt. Updating
// the conversation serializes a tool write with stop and turn replacement.
pub(super) async fn recheck(
    tx: &mut ClientSession,
    db: &Database,
    owner: &str,
    actor: Actor<'_>,
) -> AppResult<()> {
    let refused = super::super::refused;
    let account = db
        .collection::<user::User>(user::COLLECTION_NAME)
        .find_one(doc! {"_id":owner,"is_active":true,"platform_personal_deleting":{"$ne":true}})
        .session(&mut *tx)
        .await?
        .filter(|p| p.user_type.is_person())
        .ok_or_else(refused)?;
    match actor {
        Actor::Human(person) => {
            erasure_admission::fence_in_session(db, owner, tx).await?;
            let filter = session_authority::authenticated(doc! {
                "_id":person.sid.to_string(), "user_id":owner,"revoked":false,
                "expires_at":{"$gt":bson::DateTime::now()}
            });
            let session = db
                .collection::<session::Session>(session::COLLECTION_NAME)
                .find_one(filter)
                .session(&mut *tx)
                .await?
                .ok_or_else(refused)?;
            if account.mfa_enabled && !session_authority::satisfies_mfa(&session) {
                return Err(refused());
            }
        }
        Actor::Chat(chat) => {
            let (_, _, access) = Box::pin(
                crate::services::assistant_acknowledgement_service::fence(db, chat, tx),
            )
            .await?;
            let live = db
                .collection::<Document>(assistant_conversation::COLLECTION_NAME)
                .find_one(source_filter(chat))
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?;
            let owner_agent = db
                .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                .find_one(owner_agent(chat))
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?;
            if live.is_none() || access.is_some() || owner_agent.is_none() {
                return Err(refused());
            }
        }
    }
    Ok(())
}

async fn persist(
    tx: &mut ClientSession,
    db: &Database,
    actor: Actor<'_>,
    old: &Proposal,
    next: &Proposal,
    version: Option<&Proposal>,
    event: &str,
) -> AppResult<()> {
    let owner = &old.user_id;
    recheck(tx, db, owner, actor).await?;
    let rows = db.collection::<Proposal>(COLLECTION_NAME);
    if next.generation == 0 {
        // One replaceable sealed suggestion. There is no approvable head.
        rows.delete_one(sharing_filter(owner, &next.conversation_id))
            .session(&mut *tx)
            .await?;
        rows.insert_one(next).session(&mut *tx).await?;
    } else if old.generation == 0 {
        if matches!(actor, Actor::Human(_)) && old.app_plan.is_none() {
            let thread=db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
                .find_one(doc!{"_id":&old.conversation_id,"user_id":owner,"role":"orchestrator",
                "guest_turn":{"$ne":true},"shared_agent_thread":{"$ne":true},"automation_thread":{"$ne":true},
                "invocation_controlled":{"$ne":true},"guest_model_setup":{"$ne":true},"platform_thread":null,
                "collaboration":null,"group_id":null,"agent_owner_id":{"$in":[null,owner]},"deliver_also.0":{"$exists":false},
                "guild_run_id":null,"guild_continuation":null,"channel":null,"reply_channel":null,
                "voice_parent_conversation_id":null,"credential_invocation_id":null,"report_to":null})
                .projection(doc!{"agent_id":1}).session(&mut *tx).await?.ok_or_else(super::super::refused)?;
            let bot = thread
                .get_str("agent_id")
                .map_err(|_| super::super::refused())?;
            db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                .find_one(doc! {"_id":bot,"user_id":owner,"kind":"nyxbot","destroyed_at":null})
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?
                .ok_or_else(super::super::refused)?;
        }
        // The chat fence above serializes admissions from all replicas.
        let open = rows
            .count_documents(doc! {
                "user_id":owner,"conversation_id":&old.conversation_id,"phase":"head",
                "approved_at":null,"expires_at":{"$gt":bson::DateTime::now()}
            })
            .limit(MAX_OPEN)
            .session(&mut *tx)
            .await?;
        if open >= MAX_OPEN {
            return Err(AppError::Conflict("Too many open proposals".into()));
        }
        if old.app_plan.is_some() {
            // Replace the unreviewed sealed request with the first real snapshot.
            let saved = rows.replace_one(doc!{"_id":&old.id,"user_id":owner,"phase":"proposal",
                "app_plan":&old.app_plan,"digest":&old.digest,"expires_at":{"$gt":bson::DateTime::now()}},next)
                .session(&mut *tx).await?;
            if saved.matched_count != 1 {
                return Err(AppError::Conflict("Review changed".into()));
            }
        } else {
            rows.insert_one(next).session(&mut *tx).await?;
        }
    } else {
        // Compare confirmations too, so a concurrent confirmation cannot
        // be silently dropped by another decision for the same digest.
        let mut filter = doc! {
            "_id":&old.id,"user_id":owner,"phase":"head","generation":old.generation,
            "digest":&old.digest,"approved_at":null,"expires_at":{"$gt":bson::DateTime::now()}
        };
        if old.confirmed.is_empty() {
            filter.insert("confirmed", doc! {"$exists":false});
        } else {
            filter.insert("confirmed", old.confirmed.clone());
        }
        let saved = rows.replace_one(filter, next).session(&mut *tx).await?;
        if saved.matched_count != 1 {
            return Err(AppError::Conflict("Workspace proposal changed".into()));
        }
    }
    if old.app_plan.is_some() && (next.creation.is_some() || next.app_plan.is_none()) {
        plans::decided(
            db,
            tx,
            old,
            next.app_plan.is_none() || next.creation.as_ref().is_some_and(|r| r.stopped),
        )
        .await?;
    }
    if next.creation.as_ref().is_some_and(|r| !r.stopped) {
        let kept=rows.update_one(doc!{"proposal_id":&old.id,"phase":"proposal","user_id":owner,
            "generation":old.generation,"digest":&old.digest,"expires_at":bson::DateTime::from_chrono(old.expires_at)},
            doc!{"$set":{"draft_expires_at":bson::DateTime::from_chrono(old.expires_at),
                "expires_at":bson::DateTime::from_chrono(next.expires_at)}}).session(&mut *tx).await?;
        if kept.matched_count != 1 {
            return Err(AppError::Conflict("Review expired".into()));
        }
    }
    if let Some(row) = version {
        rows.insert_one(row).session(&mut *tx).await?;
    }
    audit(tx, db, actor, next, event).await
}

pub(super) async fn audit(
    tx: &mut ClientSession,
    db: &Database,
    actor: Actor<'_>,
    next: &Proposal,
    event: &str,
) -> AppResult<()> {
    let key_id = match actor {
        Actor::Chat(chat) => Some(chat.api_key_id.clone()),
        _ => None,
    };
    audit_plan(tx, db, key_id, next, event).await
}

pub(super) async fn audit_plan(
    tx: &mut ClientSession,
    db: &Database,
    key_id: Option<String>,
    next: &Proposal,
    event: &str,
) -> AppResult<()> {
    let owner = &next.user_id;
    let audit = audit_service::AuditActor {
        user_id: owner.clone(),
        ip_address: None,
        user_agent: None,
        api_key_id: key_id,
        api_key_name: None,
    };
    let key = audit_service::audit_chain_hmac_key().ok_or_else(super::super::refused)?;
    let details = json!({"proposal_id":next.id,"version":next.generation,"conversation_id":next.conversation_id,
        "turn_id":next.turn_id,"confirmed_indices":next.confirmed,"start_goal":next.creation.as_ref().map(|c|c.start_goal)});
    audit_service::log_actor_event_in_session(db, tx, key, &audit, event, details).await
}

// Ordinary immutable plan versions start at one and always have a separate
// head. Generation zero keeps this draft invisible to older proposal readers.
fn sharing_filter(owner: &str, conversation: &str) -> Document {
    doc! {"user_id":owner,"conversation_id":conversation,"phase":"proposal","generation":0_i64}
}

pub(super) async fn draft_share(
    state: &AppState,
    chat: &ChatAuthority,
    args: &Value,
) -> Result<Value> {
    use crate::services::guild::registration;
    use guild_client::contract::ids::WorkspaceId;
    let owner = &chat.user_id;
    let db = &state.db;
    let id = args["agent_id"].as_str().ok_or(Error::Invalid)?;
    let description = args["description"].as_str();
    if let Some(choice) = args.get("access")
        && (!matches!(choice.as_str(), Some("owner" | "workspace"))
            || !registration::assignment_ready(db).await?)
    {
        return Err(schema::issue("access", "invalid_value"));
    }
    let reconnect = args["reconnect"] == true;
    if reconnect
        && (args["workspace_id"].as_str().is_none()
            || args.as_object().is_none_or(|v| v.len() != 3))
    {
        return Err(Error::Invalid);
    }
    if !reconnect
        && description.is_none()
        && args.get("access").is_none()
        && args.get("mode").is_none()
        && args.get("tools").is_none()
        && args.get("show_model").is_none()
        && args.get("show_skills").is_none()
    {
        return Err(Error::Invalid);
    }
    if description.is_some_and(|text| !registration::valid_description(text)) {
        return Err(schema::issue("description", "invalid_value"));
    }
    let workspace = args["workspace_id"].as_str();
    if workspace.is_some_and(|s| WorkspaceId::try_from(s.to_owned()).is_err()) {
        return Err(schema::issue("workspace_id", "invalid_value"));
    }
    if state.guild.is_none() || !registration::can_draft(db, owner).await? {
        return Err(Error::Refused);
    }
    let (name, policy) = if let Some(local) = registration::agent(db, owner, id).await? {
        if let Some(field) = ["tools", "mode"]
            .into_iter()
            .find(|f| args.get(f).is_some())
        {
            return Err(Error::Plan {
                path: field.into(),
                reason: "organization_agents_only",
                hint: Some(
                    "Leave this out for a personal agent. Its owner chooses it in the sharing dialog."
                        .into(),
                ),
            });
        }
        (local.name, None)
    } else {
        let (agent, policy) = registration::governance::draft(db, owner, id)
            .await?
            .ok_or(Error::Refused)?;
        (agent.name, Some(policy))
    };
    let principal = policy.as_ref().map_or(owner.as_str(), |p| p.id.as_str());
    let shares = registration::all(db, principal, id).await?;
    let mut active = shares.iter().filter(|s| s.desired);
    let directory;
    let workspace = if let Some(name) = args["workspace_name"].as_str() {
        if workspace.is_some() {
            return Err(schema::issue("workspace_id", "choose_workspace"));
        }
        directory =
            super::super::operations::setup_directory(state, Actor::Chat(chat), true).await?;
        // A missing page can contain another workspace with the same name.
        if directory["partial"] == true {
            return Err(Error::Unavailable);
        }
        let mut matches = directory["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|p| p["name"] == name)
            .filter(|p| {
                policy.as_ref().is_none_or(|org| {
                    p["owner"]["type"] == "organization" && p["owner"]["id"] == org.id
                })
            })
            .filter_map(|p| p["id"].as_str())
            .filter(|ws| {
                policy.is_some() || shares.iter().any(|s| s.desired && s.workspace_id == *ws)
            });
        match (matches.next(), matches.next()) {
            (Some(ws), None) => Some(ws),
            _ => return Err(schema::issue("workspace_id", "choose_workspace")),
        }
    } else if workspace.is_some() {
        workspace
    } else {
        let first = active.next();
        if active.next().is_some() {
            return Err(schema::issue("workspace_id", "choose_workspace"));
        }
        first.map(|s| s.workspace_id.as_str())
    };
    // A disconnected destination can still have a private draft. No draft
    // grants access, and saving always requires fresh runtime verification.
    if !reconnect
        && let Some(id) = workspace
        && let Ok(status) = super::super::operations::setup_status(
            state,
            Actor::Chat(chat),
            WorkspaceId::try_from(id.to_owned()).map_err(|_| Error::Invalid)?,
        )
        .await
        && status["stopped"] == true
    {
        return Ok(status);
    }
    let existing = shares
        .iter()
        .find(|s| Some(s.workspace_id.as_str()) == workspace);
    if reconnect {
        let share = existing.filter(|s| s.desired).ok_or(Error::Changed)?;
        let issue = reconnect::issues(state, chat, vec![share], vec![])
            .await?
            .pop()
            .ok_or(Error::Changed)?;
        if issue["reconnect"] != true {
            return Ok(issue);
        }
    }
    let mut row = initial(chat)?;
    row.phase = "proposal".into();
    let mut payload = json!({"id":row.id,"agent_id":id,"agent_name":name,
        "workspace_id":workspace,
        "description":description.map(str::trim),
        "generation":existing.map_or(0,|s|s.generation),"expires_at":row.expires_at});
    if reconnect {
        payload["reconnect"] = json!(true);
        payload["source_agent"] = json!(chat.agent_id);
    }
    if let Some(policy) = &policy {
        payload["organization_id"] = json!(policy.id);
        payload["policy_version"] = json!(policy.version);
        payload["restricted_chat"] = json!(policy.restricted_chat);
        payload["unavailable_skills"] = json!(policy.unavailable_skills);
        for key in ["mode", "tools"] {
            if let Some(value) = args.get(key) {
                payload[key] = value.clone();
            }
        }
    }
    if let Some(choice) = args.get("access") {
        payload["access"] = choice.clone();
    }
    for key in ["show_skills", "show_model"] {
        if let Some(value) = args[key].as_bool() {
            payload[key] = json!(value);
        }
    }
    row.digest = digest(&row, &payload);
    seal(state, &mut row, &payload).await?;
    let actor = Actor::Chat(chat);
    actor.check(state, true).await?;
    let inputs = (db, actor, &row);
    transaction_service::run_db_only(db, &inputs, |tx, &(db, actor, row)| {
        Box::pin(persist(
            tx,
            db,
            actor,
            row,
            row,
            None,
            "workspace_sharing_drafted",
        ))
    })
    .await?;
    let mut answer =
        json!({"draft_id":row.id,"owner_review_required":true,"continue_after_save":reconnect});
    if let Some(policy) = policy {
        answer["organization_pays"] = json!(true);
        answer["administrator_required_for_publication"] = json!(true);
        answer["restricted_chat"] = json!(policy.restricted_chat);
    }
    Ok(answer)
}

pub(super) async fn sharing(
    state: &AppState,
    owner: &str,
    conversation: &str,
) -> Result<Option<Value>> {
    use crate::services::guild::registration;
    let mut filter = sharing_filter(owner, conversation);
    filter.insert("expires_at", doc! {"$gt":bson::DateTime::now()});
    let Some(row) = state
        .db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(filter)
        .await?
    else {
        return Ok(None);
    };
    if state.guild.is_none() || !registration::can_draft(&state.db, owner).await? {
        return Ok(None);
    }
    let mut draft = unseal(state, &row).await?;
    if digest(&row, &draft) != row.digest {
        return Err(Error::Unavailable);
    }
    let id = draft["agent_id"].as_str().ok_or(Error::Unavailable)?;
    let principal = if let Some(org) = draft["organization_id"].as_str() {
        let Some((_, policy)) = registration::governance::draft(&state.db, owner, id).await? else {
            return Ok(None);
        };
        if policy.id != org
            || draft["policy_version"] != policy.version
            || (draft["reconnect"] == true && !policy.can_publish)
        {
            return Ok(None);
        }
        org
    } else if registration::agent(&state.db, owner, id).await?.is_some() {
        owner
    } else {
        return Ok(None);
    };
    let current = match draft["workspace_id"].as_str() {
        Some(ws) => registration::current(&state.db, principal, id, ws).await?,
        None => None,
    };
    if draft["generation"] != current.map_or(0, |s| s.generation) {
        return Ok(None);
    }
    if draft["reconnect"] == true
        && (row.reconnect.is_some() || !reconnect::latest(&state.db, &row).await?)
    {
        return Ok(None);
    }
    if let Some(object) = draft.as_object_mut() {
        object.remove("source_agent");
    }
    Ok(Some(draft))
}
