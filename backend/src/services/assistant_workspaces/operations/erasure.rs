//! Personal deletion is independent of the receiver. A live person can
//! leave or archive before acceptance. Only a separately authorized operator
//! can request erasure afterwards. No credential is persisted.
use super::super::{Claims, secret_header, sign};
use super::*;
use crate::{
    models::{personal_erasure::COLLECTION_NAME as JOBS, user},
    services::{rbac_helpers, role_service},
};
use bson::{Document, doc};
use chrono::{DateTime, Utc};
use guild_client::contract::{
    erasure::{CreateErasure, Erasure, ErasureNeed, ErasureState, FindPersonRecords, PersonRecord},
    ids::ErasureId,
};

mod queue;
pub(crate) use queue::{Request, admin, list, purge};
#[cfg(test)]
mod tests;

const PURPOSE: &str = "workspace_erasure";
const SECONDS: i64 = 20;

/// Workspace erasure is an opt-in deployment feature. Personal account deletion
/// remains available when the operator role is unset.
pub(crate) fn enabled(state: &AppState) -> bool {
    state
        .workspaces
        .as_ref()
        .is_some_and(|config| config.operator_role.is_some())
}

async fn operator_role(
    state: &AppState,
    person: Person,
) -> crate::errors::AppResult<Option<String>> {
    let Some(role) = state
        .workspaces
        .as_ref()
        .and_then(|c| c.operator_role.as_ref())
    else {
        return Ok(None);
    };
    if person.live(state, false).await?.is_none() {
        return Ok(None);
    }
    let id = person.user.to_string();
    let Some(user) = state
        .db
        .collection::<user::User>(user::COLLECTION_NAME)
        .find_one(doc! {"_id":&id,"is_active":true})
        .await?
    else {
        return Ok(None);
    };
    if (state.config.admin_mfa_enforcement == crate::config::AdminMfaEnforcement::Enforce
        && !user.mfa_enabled)
        || !role_service::resolve_platform_role(&state.db, &user)
            .await?
            .is_admin()
        || !rbac_helpers::resolve_rbac_from_ids(&state.db, &user.role_ids, &user.group_ids)
            .await?
            .role_slugs
            .contains(role)
    {
        return Ok(None);
    }
    Ok(Some(role.clone()))
}

pub(in crate::services::assistant_workspaces) async fn introspect(
    state: &AppState,
    c: &Claims,
    user: Uuid,
) -> crate::errors::AppResult<bool> {
    if c.purpose != PURPOSE
        || c.exp.saturating_sub(c.iat) > SECONDS
        || c.name.is_some()
        || c.delegated.is_some()
    {
        return Ok(false);
    }
    let (Some(sid), Some([role])) = (c.sid, &c.roles) else {
        return Ok(false);
    };
    Ok(operator_role(state, Person { user, sid }).await?.as_ref() == Some(role))
}

#[derive(Clone, Copy)]
enum Operation<'a> {
    Find(&'a FindPersonRecords),
    Create(&'a CreateErasure, &'a str),
    Status(&'a ErasureId),
}

// Keep the bearer local to this closed set of operations. Other workspace
// profiles, including an administrator's regular profile, carry no roles.
async fn send<T: DeserializeOwned>(
    state: &AppState,
    person: Person,
    operation: Operation<'_>,
) -> Result<T> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let mut req = match operation {
        Operation::Find(body) => {
            let mut req = call(state, "findPersonRecords", None, None)?;
            req.request = req.request.json(body);
            req
        }
        Operation::Create(body, key) => {
            let mut req = call(state, "createErasure", None, None)?;
            req.request = req.request.header("Idempotency-Key", key).json(body);
            req
        }
        Operation::Status(id) => call(state, "getErasure", None, Some(Resource::Erasure(id)))?,
    };
    let role = operator_role(state, person).await?.ok_or(Error::Refused)?;
    if state.shutdown.is_draining() {
        return Err(Error::Unavailable);
    }
    let iat = Utc::now().timestamp();
    let token = sign(
        state,
        &Claims {
            iss: state.config.jwt_issuer.clone(),
            aud: state.config.jwt_audience().to_owned(),
            sub: person.user.to_string(),
            name: None,
            sid: Some(person.sid),
            delegated: None,
            client_id: config.client_id.clone(),
            iat,
            exp: iat + SECONDS,
            jti: Uuid::new_v4(),
            token_type: "access".into(),
            purpose: PURPOSE.into(),
            roles: Some([role]),
            authorization_details: None,
        },
    )?;
    req.request = req.request.header(header::CACHE_CONTROL, "no-store");
    parse(&req.send_with(secret_header(token)?).await?)
}

async fn records(state: &AppState, person: Person, subject: &str) -> Result<Vec<PersonRecord>> {
    let mut q = FindPersonRecords {
        subject: subject.to_owned(),
        limit: Some(200),
        cursor: None,
    };
    let mut seen = std::collections::HashSet::new();
    let mut members = std::collections::HashSet::new();
    let mut result = Vec::new();
    for _ in 0..32 {
        let page: Page<PersonRecord> = send(state, person, Operation::Find(&q)).await?;
        if page.items.len() > 200
            || page.items.iter().any(|m| {
                !seen.insert(m.workspace_id.clone()) || !members.insert(m.member_id.clone())
            })
        {
            return Err(Error::Changed);
        }
        result.extend(page.items);
        let Some(next) = page.next_cursor else {
            return Ok(result);
        };
        if next.is_empty() || next.len() > 512 || Some(&next) == q.cursor.as_ref() {
            return Err(Error::Unavailable);
        }
        q.cursor = Some(next);
    }
    Err(Error::Unavailable)
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Choice {
    Leave,
    Handover,
    Decide,
    Erase,
    Archive,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(untagged)]
enum Nominee {
    Member(MemberId),
    Account(Uuid),
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Decision {
    workspace: WorkspaceId,
    member: MemberId,
    choice: Choice,
    new_owner: Option<Nominee>,
    #[serde(default, skip_serializing)]
    review: String,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Default, Deserialize)]
pub(crate) struct Plan {
    #[serde(default)]
    partial: bool,
    #[serde(default)]
    evidence: bool,
    choices: Vec<Decision>,
}

// Parse only bounded, typed IDs. A missing or broken optional review can
// never reject account deletion or authorize a write.
pub(crate) fn plan(body: &[u8], administrator: bool) -> Plan {
    #[derive(Deserialize)]
    struct Request {
        workspaces: Plan,
    }
    if body.is_empty() {
        return Plan {
            partial: administrator,
            ..Plan::default()
        };
    }
    let mut ids = std::collections::HashSet::new();
    if body.len() <= 512 * 1024
        && let Ok(Request { workspaces: mut p }) = serde_json::from_slice(body)
        && p.choices.len() <= 1000
        && p.choices.iter().all(|c| {
            ids.insert(c.workspace.clone())
                && c.review.len() <= 64
                && match (&c.new_owner, administrator) {
                    (Some(Nominee::Account(_)), true) | (None, true) => c.choice == Choice::Decide,
                    (Some(Nominee::Member(_)), false) => {
                        matches!(c.choice, Choice::Leave | Choice::Handover)
                    }
                    (None, false) => c.choice != Choice::Handover,
                    _ => false,
                }
        })
    {
        for d in &mut p.choices {
            d.confirmed = false;
        }
        return p;
    }
    Plan {
        partial: true,
        ..Plan::default()
    }
}

impl Plan {
    pub(crate) fn attach(
        &self,
        receipt: &mut Document,
        at: DateTime<Utc>,
        local: bool,
    ) -> crate::errors::AppResult<()> {
        if local || self.evidence || self.partial || !self.choices.is_empty() {
            queue::open(receipt, at, self)?;
        }
        Ok(())
    }
}

pub(crate) async fn preview(state: &AppState, person: Person) -> Result<Value> {
    if !enabled(state) {
        return Err(Error::Refused);
    }
    let mut items = Vec::new();
    let load = async {
        let me: Me = parse(
            &call(state, "getMe", None, None)?
                .send(state, person)
                .await?,
        )?;
        if !me.person_present || me.subject != person.user.to_string() {
            return Err(Error::Refused);
        }
        let mut partial = me.partial || me.memberships.len() > 1000;
        for place in me.memberships.into_iter().take(1000) {
            let ws = place.workspace_id;
            let Ok(roster) = roles::Roster::load(state, person, &ws, true).await else {
                partial = true;
                continue;
            };
            if roster.me != place.member_id {
                partial = true;
                continue;
            }
            let Ok(v) = leave::preview(&roster, person, None) else {
                partial = true;
                continue;
            };
            let (group, candidates) = if v.alone {
                ("alone", vec![])
            } else if v.last_owner {
                ("handover", v.candidates)
            } else {
                ("leave", v.owners)
            };
            items.push(
                json!({"workspace":ws,"member":roster.me,"name":v.name,"review":v.review,
                "group":group,"candidates":candidates,"archive":v.archive}),
            );
        }
        Ok(partial)
    };
    let partial = match tokio::time::timeout(Duration::from_secs(9), Box::pin(load)).await {
        Ok(Ok(partial)) => partial,
        Ok(Err(Error::Refused)) => return Err(Error::Refused),
        _ => true,
    };
    Ok(json!({"items":items,"partial":partial}))
}

async fn apply(state: &AppState, person: Person, d: &mut Decision) -> Result<()> {
    let ws = &d.workspace;
    let roster = roles::Roster::load(state, person, ws, true).await?;
    let v = leave::preview(&roster, person, None)?;
    if d.review != v.review || roster.me != d.member {
        return Err(Error::Changed);
    }
    let heir = match &d.new_owner {
        Some(Nominee::Member(id)) => Some(id.clone()),
        None => None,
        _ => return Err(Error::Invalid),
    };
    match d.choice {
        Choice::Leave
            if !v.last_owner
                && !v.alone
                && heir
                    .as_ref()
                    .is_none_or(|id| v.owners.iter().any(|o| *id == o.id)) => {}
        Choice::Handover
            if v.last_owner
                && !v.alone
                && heir
                    .as_ref()
                    .is_some_and(|id| v.candidates.iter().any(|o| *id == o.id)) => {}
        Choice::Archive if enabled(state) && v.archive && !v.alone && v.last_owner => {
            Box::pin(actions::lifecycle(
                state,
                person,
                ws,
                roster.workspace.revision,
                true,
                Uuid::new_v4(),
            ))
            .await?;
            return Ok(());
        }
        Choice::Erase if v.alone => {
            d.confirmed = true;
            return Ok(());
        }
        Choice::Decide => return Ok(()),
        _ => return Err(Error::Changed),
    }
    d.confirmed = true;
    Box::pin(leave::review(
        state,
        person,
        Some(ws.clone()),
        None,
        Some((d.review.clone(), heir, None)),
    ))
    .await?;
    Ok(())
}

impl Plan {
    // One budget across the entire list. Retain all choices, including those
    // skipped on timeout. An unchecked decision is only a hint to an operator.
    pub(crate) async fn prepare(
        &mut self,
        session: Option<(&AppState, Person)>,
        subject: &str,
        actor: &str,
    ) {
        let Some((state, person)) = session.filter(|(_, p)| p.user.to_string() == actor) else {
            self.partial |= actor != subject || !self.choices.is_empty();
            return;
        };
        let process = async {
            if actor == subject {
                for d in &mut self.choices {
                    if d.choice != Choice::Decide
                        && Box::pin(apply(state, person, d)).await.is_err()
                    {
                        self.partial = true
                    }
                }
            } else if !self.choices.is_empty() {
                // An administrator's nominations are never sent with the
                // deleted person's authority. Recheck against the receiver.
                let Ok(current) = records(state, person, subject).await else {
                    self.partial = true;
                    return;
                };
                for d in &mut self.choices {
                    d.confirmed = current.iter().any(|m| {
                        m.workspace_id == d.workspace
                            && m.member_id == d.member
                            && m.needs == Some(ErasureNeed::NewOwner)
                    });
                    self.partial |= !d.confirmed;
                }
            }
        };
        if tokio::time::timeout(Duration::from_secs(10), Box::pin(process))
            .await
            .is_err()
        {
            self.partial = true
        }
    }
}
