use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        approval_grant::ApprovalGrant,
        notification_channel::{self, NotificationChannel},
        session::{self, Session},
        user::{self, User},
    },
    mw::auth::AuthUser,
    services::{
        approval_service as approvals, assistant_action_receipts::fingerprint_canonical,
        assistant_notification_service, assistant_settings_service, audit_service, auth_service,
        login_client_context, notification_service, org_service, session_authority, token_service,
    },
};
use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::Database;
use serde_json::{Value, json};

const SIZE: u64 = 20;
fn stale() -> AppError {
    AppError::NotFound("No longer available. Read the owner's current list again.".into())
}

fn label(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(120).collect()
}

// A page is only a lookup hint. Never address a resource by position or by a supplied database ID.
fn reference(
    page: u64,
    owner: &str,
    kind: &str,
    id: &str,
    created: chrono::DateTime<Utc>,
) -> AppResult<String> {
    Ok(format!(
        "{page}.{}",
        fingerprint_canonical(&(owner, kind, id, created))?
    ))
}
fn reference_page(reference: &str) -> AppResult<u64> {
    reference
        .split_once('.')
        .and_then(|(p, _)| p.parse::<u64>().ok())
        .filter(|p| (1..=10000).contains(p))
        .ok_or_else(stale)
}

async fn sessions(db: &Database, owner: &str, page: u64) -> AppResult<Vec<Session>> {
    Ok(db
        .collection::<Session>(session::COLLECTION_NAME)
        .find(session_authority::authenticated(
            doc! {"user_id":owner,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
        ))
        .sort(doc! {"created_at":-1,"_id":-1})
        .skip((page - 1) * SIZE)
        .limit((SIZE + 1) as i64)
        .await?
        .try_collect()
        .await?)
}

fn device(s: &Session) -> String {
    let ua = login_client_context::parse_client_user_agent(s.user_agent.as_deref());
    format!(
        "{} ({})",
        ua.app.as_deref().unwrap_or(ua.kind),
        ua.platform.as_deref().unwrap_or("unknown platform")
    )
}

async fn grants(db: &Database, owner: &str, page: u64) -> AppResult<(Vec<ApprovalGrant>, u64)> {
    approvals::list_visible_grants(db, owner, &[], page, SIZE, None).await
}

fn grant_ref(g: &ApprovalGrant, page: u64) -> AppResult<String> {
    reference(page, &g.user_id, "grant", &g.id, g.granted_at)
}

// Legacy scopes may include a URL or a command. Describe the permission
// without projecting that resource or any reviewed request inputs.
fn grant_scope(g: &ApprovalGrant) -> Value {
    if let Some(permission) = &g.execution {
        use crate::models::execution_permission::{VERSION, Validity};
        let Some(c) = permission
            .v1
            .as_ref()
            .filter(|_| permission.version == VERSION)
        else {
            return json!({"type":"unsupported"});
        };
        let (kind, end) = match &c.validity {
            Validity::Operation { expires_at, .. } => ("operation", Some(expires_at)),
            Validity::Task { hard_deadline, .. } => ("task", Some(hard_deadline)),
            Validity::Window { ends_at, .. } => ("window", Some(ends_at)),
            Validity::Persistent => ("persistent", None),
        };
        return json!({"type":"execution","validity":kind,"expires_at":end,
            "operation":g.execution_review.as_ref().map(|review| label(&review.operation))});
    }
    let Some(scope) = &g.scope else {
        return json!({"type":"service","expires_at":g.expires_at});
    };
    let verbs = scope
        .strip_prefix("v1:")
        .and_then(|s| s.split(':').nth(2))
        .filter(|set| {
            set.split(',')
                .all(|v| matches!(v, "read" | "write" | "destructive" | "*"))
        });
    json!({"type":"restricted","verbs":verbs,"expires_at":g.expires_at})
}

async fn permissions(db: &Database, owner: &str, page: u64) -> AppResult<Value> {
    let (grants, total) = grants(db, owner, page).await?;
    let (history, count) =
        approvals::list_requests(db, owner, &[], &["approved", "denied"], page, SIZE).await?;
    let mut standing = Vec::new();
    for g in grants {
        if g.user_id != owner || g.org_scoped || g.revoked {
            continue;
        }
        standing.push(
            json!({"grant_ref":grant_ref(&g,page)?,"service":label(&g.service_name),
            "requester":g.requester_label.as_deref().map(label),"requester_type":g.requester_type,
            "scope":grant_scope(&g),"granted_at":g.granted_at}),
        );
    }
    let mut decisions = Vec::new();
    for r in history.into_iter().filter(|r| r.user_id == owner) {
        decisions.push(json!({
            "service":label(&r.service_name), "requester":r.requester_label.as_deref().map(label),
            "decision":r.status, "method":r.http_method, "decided_at":r.decided_at
        }));
    }
    Ok(json!({"standing":standing,"decisions":decisions,"more":total.max(count)>page*SIZE}))
}

async fn organizations(
    db: &Database,
    owner: &str,
    org: Option<&str>,
    page: u64,
) -> AppResult<Value> {
    let mut rows = vec![];
    let offset = ((page - 1) * SIZE) as usize;
    let more = if let Some(id) = org {
        let (org, _) = org_service::get_org_for_read(db, owner, id)
            .await
            .map_err(|_| stale())?;
        if !org.is_active {
            return Err(stale());
        }
        let members = org_service::list_members_for_org(db, id, false).await?;
        let more = members.len() > offset + SIZE as usize;
        for m in members.into_iter().skip(offset).take(SIZE as usize) {
            if let Some(person) = db
                .collection::<User>(user::COLLECTION_NAME)
                .find_one(auth_service::active_person_filter(&m.member_user_id))
                .await?
            {
                let name = person
                    .display_name
                    .as_deref()
                    .filter(|n| !n.is_empty())
                    .unwrap_or(&person.email);
                rows.push(json!({"name":label(name), "role":m.role}));
            }
        }
        more
    } else {
        let memberships = org_service::list_memberships_for_member(db, owner, false).await?;
        let more = memberships.len() > offset + SIZE as usize;
        for m in memberships.into_iter().skip(offset).take(SIZE as usize) {
            let org = match org_service::get_org_user(db, &m.org_user_id).await {
                Ok(org) if org.is_active => org,
                Ok(_) | Err(AppError::OrgNotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            rows.push(json!({
                "name":org.display_name.as_deref().map(label), "org_id":org.id,
                "slug":org.slug, "your_role":m.role
            }));
        }
        more
    };
    Ok(json!({"items":rows,"more":more}))
}

fn preferences(c: &NotificationChannel) -> Value {
    json!({"push_enabled":c.push_enabled,"device_registered":!c.push_devices.is_empty(),"telegram_enabled":c.telegram_enabled,
        "telegram_linked":c.telegram_chat_id.is_some(),"group_mentions_enabled":c.group_mentions_enabled,"email_switch_available":false})
}

pub(crate) async fn read(db: &Database, owner: &str, args: &Value) -> AppResult<Value> {
    let page = args["page"].as_u64().unwrap_or(1);
    match args["what"].as_str().unwrap_or_default() {
        "profile" => {
            let user = db
                .collection::<User>(user::COLLECTION_NAME)
                .find_one(auth_service::active_person_filter(owner))
                .await?
                .ok_or_else(stale)?;
            Ok(json!({"display_name":user.display_name}))
        }
        "organizations" => organizations(db, owner, args["org_id"].as_str(), page).await,
        "permissions" => permissions(db, owner, page).await,
        "sessions" => {
            let list = sessions(db, owner, page).await?;
            let mut rows = vec![];
            for s in list.iter().take(SIZE as usize) {
                rows.push(json!({"session_ref":reference(page,owner,"session",&s.id,s.created_at)?,"device":device(s),
                    "signed_in":s.created_at,"last_used":s.last_active_at,"expires_at":s.expires_at}));
            }
            Ok(
                json!({"sessions":rows,"more":list.len()>SIZE as usize,"instructions":"Chat cannot identify this browser. Warn that ending a session may sign out this device. Ask if ambiguous."}),
            )
        }
        "notifications" => {
            let mut value =
                preferences(&notification_service::get_or_create_channel(db, owner).await?);
            if assistant_notification_service::enabled(db, owner).await? {
                value["nyxbot_push"] = json!(
                    assistant_settings_service::get(db, owner)
                        .await?
                        .notifications
                        .push
                );
            }
            Ok(value)
        }
        _ => Err(stale()),
    }
}

pub(crate) enum Action {
    Name(String),
    Delivery {
        telegram: Option<bool>,
        push: Option<bool>,
        mentions: Option<bool>,
    },
    Session {
        id: String,
        summary: String,
    },
    Grant {
        id: String,
        summary: String,
    },
}

pub(crate) async fn prepare(
    db: &Database,
    owner: &str,
    name: &str,
    args: &Value,
) -> AppResult<Action> {
    match name {
        "change_display_name" => {
            let value = args["display_name"].as_str().ok_or_else(stale)?;
            auth_service::set_display_name(&mut doc! {}, Some(value))?;
            if value.trim().is_empty() || value.chars().any(char::is_control) {
                return Err(AppError::ValidationError(
                    "Use a nonempty display name on one line.".into(),
                ));
            }
            Ok(Action::Name(value.into()))
        }
        "update_notifications" => {
            let (telegram, push, mentions) = (
                args["telegram_enabled"].as_bool(),
                args["push_enabled"].as_bool(),
                args["group_mentions_enabled"].as_bool(),
            );
            let channel = notification_service::get_or_create_channel(db, owner).await?;
            notification_service::delivery_update(&channel, telegram, push, mentions)?;
            Ok(Action::Delivery {
                telegram,
                push,
                mentions,
            })
        }
        "end_session" => {
            let key = args["session_ref"].as_str().ok_or_else(stale)?;
            let page = reference_page(key)?;
            for s in sessions(db, owner, page).await? {
                if reference(page, owner, "session", &s.id, s.created_at)? == key {
                    return Ok(Action::Session {
                        summary: format!(
                            "Sign out {} signed in {}. This may sign out this device.",
                            device(&s),
                            s.created_at
                        ),
                        id: s.id,
                    });
                }
            }
            Err(stale())
        }
        "revoke_permission" => {
            let key = args["grant_ref"].as_str().ok_or_else(stale)?;
            let page = reference_page(key)?;
            for g in grants(db, owner, page).await?.0 {
                if !g.revoked && !g.org_scoped && g.user_id == owner && grant_ref(&g, page)? == key
                {
                    return Ok(Action::Grant {
                        summary: format!(
                            "Revoke {} access for {} granted {}.",
                            label(&g.service_name),
                            label(g.requester_label.as_deref().unwrap_or(&g.requester_type)),
                            g.granted_at
                        ),
                        id: g.id,
                    });
                }
            }
            Err(stale())
        }
        _ => Err(stale()),
    }
}

impl Action {
    pub(crate) fn summary(&self) -> String {
        match self {
            Self::Name(name) => format!("Change display name to “{name}”"),
            Self::Delivery {
                telegram,
                push,
                mentions,
            } => [
                ("Telegram", telegram),
                ("Push", push),
                ("Group mentions", mentions),
            ]
            .into_iter()
            .filter_map(|(name, v)| v.map(|on| format!("{name} {}", if on { "on" } else { "off" })))
            .collect::<Vec<_>>()
            .join(", "),
            Self::Session { summary, .. } | Self::Grant { summary, .. } => summary.clone(),
        }
    }
    pub(crate) async fn apply(self, state: &AppState, user: &AuthUser) -> AppResult<Value> {
        let db = &state.db;
        let owner = user.user_id.to_string();
        match self {
            Self::Name(name) => {
                let mut fields = doc! {"updated_at":bson::DateTime::from_chrono(Utc::now())};
                auth_service::set_display_name(&mut fields, Some(&name))?;
                let result = db
                    .collection::<Document>(user::COLLECTION_NAME)
                    .update_one(
                        auth_service::active_person_filter(&owner),
                        doc! {"$set":fields},
                    )
                    .await?;
                if result.matched_count != 1 {
                    return Err(stale());
                }
                Ok(json!({"display_name":name}))
            }
            Self::Delivery {
                telegram,
                push,
                mentions,
            } => {
                let c = notification_service::get_or_create_channel(db, &owner).await?;
                let update = notification_service::delivery_update(&c, telegram, push, mentions)?;
                let mut filter = doc! {"_id":c.id,"user_id":&owner};
                if telegram == Some(true) {
                    filter.insert("telegram_chat_id", c.telegram_chat_id);
                }
                if push == Some(true) {
                    filter.insert("push_devices.0", doc! {"$exists":true});
                }
                let updated = db
                    .collection::<NotificationChannel>(notification_channel::COLLECTION_NAME)
                    .find_one_and_update(filter, doc! {"$set":update})
                    .return_document(mongodb::options::ReturnDocument::After)
                    .await?
                    .ok_or_else(stale)?;
                Ok(preferences(&updated))
            }
            Self::Session { id, .. } => {
                token_service::revoke_session(
                    db,
                    &id,
                    token_service::RevocationReason::Security,
                    Some(&state.mcp_sessions),
                )
                .await?;
                audit_service::log_for_user(
                    db.clone(),
                    user,
                    "user.session.revoked",
                    Some(json!({"assistant_action":true})),
                );
                Ok(json!({"signed_out":true}))
            }
            Self::Grant { id, .. } => {
                approvals::revoke_grant_with_audit(
                    db,
                    &owner,
                    &id,
                    &audit_service::AuditActor::from_auth_user(user),
                    approvals::GrantRevokeSource::AssistantAction,
                )
                .await?;
                Ok(json!({"revoked":true}))
            }
        }
    }
}
