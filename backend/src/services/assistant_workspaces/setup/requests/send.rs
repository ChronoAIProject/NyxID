use super::*;
use crate::services::{job_health::mongo::DbJob, rbac_helpers};
use guild_client::{Client, Credential, RequestToConfirm};
use mongodb::options::ReturnDocument;
use operations::Resource;

// Leave room for clock differences and transport delays before Guild forgets the key.
const REPLAY_MARGIN: Duration = Duration::hours(1);

pub(crate) async fn roles(state: &AppState, owner: &str) -> AppResult<Vec<String>> {
    let Some(role) = state
        .workspaces
        .as_ref()
        .and_then(|c| c.request_operator_role.as_ref())
    else {
        return Ok(vec![]);
    };
    let user = state
        .db
        .collection::<user::User>(user::COLLECTION_NAME)
        .find_one(doc! {"_id":owner,"is_active":true,"platform_personal_deleting":{"$ne":true}})
        .await?
        .filter(|u| u.user_type.is_person())
        .ok_or(AppError::OAuthAuthorityUnavailable)?;
    let (current, _) =
        rbac_helpers::resolve_roles_from_ids(&state.db, &user.role_ids, &user.group_ids).await?;
    Ok(current
        .into_iter()
        .find(|r| r.client_id.is_none() && &r.slug == role)
        .map(|r| r.slug)
        .into_iter()
        .collect())
}

fn runtime(entry: &Entry, prior: &[Entry], runtime_id: &RuntimeRef) -> Result<RuntimeId> {
    match runtime_id {
        RuntimeRef::Id(id) => Ok(id.clone()),
        RuntimeRef::External { external_id } => {
            let info = &entry.review["runtime"];
            let raw = match info["source"].as_str() {
                Some("owned") => &info["id"],
                Some("new") => prior
                    .iter()
                    .find_map(|e| {
                        if matches!(e.target, Target::CreateRuntime {})
                            && let Outcome::Sent { answer, .. } = &e.outcome
                            && answer["runtime"]["external_id"].as_str()
                                == Some(external_id.as_str())
                        {
                            return Some(&answer["runtime"]["id"]);
                        }
                        None
                    })
                    .ok_or(Error::Changed)?,
                _ => return Err(Error::Changed),
            };
            serde_json::from_value(raw.clone()).map_err(|_| Error::Changed)
        }
    }
}

pub(super) fn outgoing(
    state: &AppState,
    id: &str,
    data: &Payload,
    index: usize,
) -> Result<(RequestToConfirm<Box<RawValue>>, Details)> {
    let entry = data.entries.get(index).ok_or(Error::Changed)?;
    let op = entry.target.operation();
    let call = match &entry.target {
        Target::CreateRuntime {} => operations::call(state, op, None, None)?,
        Target::RotateRuntimeSecret { runtime_id } => {
            operations::call(state, op, None, Some(Resource::Runtime(runtime_id)))?
        }
        Target::PutConnection {
            workspace_id,
            runtime_id,
        } => {
            let id = runtime(entry, &data.entries[..index], runtime_id)?;
            operations::call(state, op, Some(workspace_id), Some(Resource::Runtime(&id)))?
        }
        Target::UpdateTrigger {
            workspace_id,
            trigger_id,
            ..
        } => operations::call(
            state,
            op,
            Some(workspace_id),
            Some(Resource::Trigger(trigger_id)),
        )?,
        Target::UpdateWorkspace { workspace_id, .. }
        | Target::CreateAgent { workspace_id }
        | Target::CreateTrigger { workspace_id }
        | Target::CreateDepartment { workspace_id } => {
            operations::call(state, op, Some(workspace_id), None)?
        }
        Target::UpdateDepartment {
            workspace_id,
            department_id,
            ..
        } => operations::call(
            state,
            op,
            Some(workspace_id),
            Some(Resource::Department(department_id)),
        )?,
    };
    let request = call.request.build().map_err(|_| Error::Unavailable)?;
    let base = &state.workspaces.as_ref().ok_or(Error::Missing)?.base;
    let path = request
        .url()
        .as_str()
        .strip_prefix(base)
        .filter(|p| p.starts_with("/v1/") && request.url().query().is_none())
        .ok_or(Error::Unavailable)?
        .to_owned();
    let revision = entry.target.revision();
    let request: RequestToConfirm<Box<RawValue>> = serde_json::from_value(json!({
        "operation":op, "path":path, "revision":revision, "body":entry.body
    }))
    .map_err(|_| Error::Unavailable)?;
    let detail = request.confirmed(format!("{id}-{}", index + 1));
    Ok((request, detail))
}

pub(crate) async fn confirmed(state: &AppState, owner: &str, detail: &Details) -> AppResult<bool> {
    let Some((id, n)) = detail.confirmation_id.rsplit_once('-') else {
        return Ok(false);
    };
    let Some(index) = n.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) else {
        return Ok(false);
    };
    if Uuid::parse_str(id).is_err() || index >= 10 {
        return Ok(false);
    }
    let check: Result<bool> = async {
        active(state, owner).await?;
        let row = load(state, owner, id, None).await?;
        if row.state != State::Sending {
            return Ok(false);
        }
        let data = open(state, &row).await?;
        let Some(Outcome::InProgress { until }) = data.entries.get(index).map(|e| &e.outcome)
        else {
            return Ok(false);
        };
        let (_, expected) = outgoing(state, id, &data, index)?;
        Ok(*until > Utc::now().timestamp_millis() && expected == *detail)
    }
    .await;
    match check {
        Ok(valid) => Ok(valid),
        Err(Error::Unavailable) => Err(AppError::OAuthAuthorityUnavailable),
        Err(_) => Ok(false),
    }
}

// A reader taking an earlier secret changes the generation but not the worker's
// lease, so the generation is not compared here.
pub(super) async fn preflight(state: &AppState, row: &Approval) -> Result<()> {
    active(state, &row.user_id).await?;
    if state
        .db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(
            doc! {"_id":&row.id,"user_id":&row.user_id,"state":"sending","epoch":row.epoch,
            "due_at":{"$gt":bson::DateTime::now()}},
        )
        .projection(doc! {"_id":1})
        .await?
        .is_none()
        || state.shutdown.is_draining()
        || row.due_at.is_none_or(|t| t <= bson::DateTime::now())
    {
        return Err(Error::Unavailable);
    }
    Ok(())
}

fn issue(
    state: &AppState,
    row: &Approval,
    detail: Details,
    until: i64,
) -> Result<Zeroizing<String>> {
    let config = state.workspaces.as_ref().ok_or(Error::Missing)?;
    let client = config.request_client.clone().ok_or(Error::Missing)?;
    let claims = workspaces::confirmation_claims(
        state,
        &row.user_id,
        client,
        PURPOSE,
        workspaces::Confirmation::Request(detail),
    );
    if claims.exp * 1000 > until {
        return Err(Error::Unavailable);
    }
    Ok(workspaces::sign(state, &claims)?)
}

async fn attempt(
    state: &AppState,
    row: &Approval,
    data: &Payload,
    index: usize,
    request: RequestToConfirm<Box<RawValue>>,
    detail: Details,
    first_token: Option<Zeroizing<String>>,
) -> Result<Outcome> {
    let key = detail.confirmation_id.clone();
    let config = state.workspaces.as_ref().ok_or(Error::Missing)?;
    preflight(state, row).await?;
    let Outcome::InProgress { until } = data.entries[index].outcome else {
        return Err(Error::Changed);
    };
    if until <= (Utc::now() + REPLAY_MARGIN).timestamp_millis() {
        return Err(Error::Unavailable);
    }
    let token = match first_token {
        Some(token) => token,
        None => issue(state, row, detail, until)?,
    };
    let service = Client::new(
        config.http.clone(),
        &config.base,
        Some(Credential::Bearer(token.to_string())),
    );
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        service.send_approved(&request, &key),
    )
    .await
    .map_err(|_| Error::Unavailable)?;
    let bytes = match result {
        Ok(raw) => raw,
        Err(error) => {
            if let Some(delay) = error.repeat() {
                return Err(Error::RetryAfter(
                    error
                        .status()
                        .unwrap_or(reqwest::StatusCode::SERVICE_UNAVAILABLE),
                    "unavailable",
                    delay,
                ));
            }
            if let Some(code) = error.code()
                && !error.signed_out()
                && let Some(status) = error.status()
                && status.is_client_error()
                && (code == guild_client::contract::error::ErrorCode::Unknown
                    || status.as_u16() == code.status())
            {
                return Ok(Outcome::Refused {
                    error: code.as_str().into(),
                });
            }
            return Err(Error::Unavailable);
        }
    };
    if bytes.get().len() > operations::MAX_REPLY || bytes.get().contains(token.as_str()) {
        return Err(Error::Unavailable);
    }
    let answer =
        crate::unique_json::from_slice(bytes.get().as_bytes()).map_err(|_| Error::Unavailable)?;
    let entry = &data.entries[index];
    let matches = match &entry.target {
        Target::CreateRuntime {} => {
            let body: Value = serde_json::from_str(&entry.body).map_err(|_| Error::Unavailable)?;
            serde_json::from_value::<RuntimeId>(answer["runtime"]["id"].clone()).is_ok()
                && answer["runtime"]["external_id"] == body["external_id"]
                && (body["delivery"]["type"] != "push"
                    || answer["signing_secret"]["secret"].is_string())
        }
        Target::PutConnection {
            workspace_id,
            runtime_id,
        } => {
            answer["workspace_id"] == workspace_id.as_str()
                && answer["runtime_id"]
                    == runtime(entry, &data.entries[..index], runtime_id)?.as_str()
        }
        Target::RotateRuntimeSecret { .. } => answer["secret"].is_string(),
        Target::UpdateWorkspace { workspace_id, .. } => answer["id"] == workspace_id.as_str(),
        Target::UpdateTrigger { trigger_id, .. } => answer["id"] == trigger_id.as_str(),
        Target::CreateTrigger { .. } => {
            serde_json::from_value::<TriggerId>(answer["trigger"]["id"].clone()).is_ok()
        }
        Target::CreateAgent { .. } => {
            serde_json::from_value::<AgentId>(answer["id"].clone()).is_ok()
        }
        Target::CreateDepartment { .. } => {
            serde_json::from_value::<DepartmentId>(answer["id"].clone()).is_ok()
        }
        Target::UpdateDepartment { department_id, .. } => answer["id"] == department_id.as_str(),
    };
    if !matches {
        return Err(Error::Unavailable);
    }
    let secret_until =
        secret_present(&answer).then(|| (Utc::now() + Duration::minutes(10)).timestamp_millis());
    Ok(Outcome::Sent {
        answer,
        secret_until,
    })
}

// A reader can take an earlier secret at any moment while the list is being
// sent. Keep this step and the reader's changes under the same worker lease.
pub(super) async fn save_step(
    state: &AppState,
    row: &mut Approval,
    data: &mut Payload,
    index: usize,
) -> Result<()> {
    loop {
        match save(state, row, data, None).await {
            Err(Error::Conflict) => {}
            result => return result,
        }
        let current = load(state, &row.user_id, &row.id, None).await?;
        if current.state != State::Sending || current.epoch != row.epoch {
            return Err(Error::Conflict);
        }
        let mut latest = open(state, &current).await?;
        if !matches!(
            latest.entries.get(index).map(|e| &e.outcome),
            Some(Outcome::NotSent | Outcome::InProgress { .. })
        ) {
            return Err(Error::Conflict);
        }
        row.generation = current.generation;
        data.entries[..index].swap_with_slice(&mut latest.entries[..index]);
    }
}

async fn deliver(state: &AppState, mut row: Approval) -> Result<()> {
    if row.expires_at <= Utc::now() {
        load(state, &row.user_id, &row.id, None).await?;
        return Ok(());
    }
    let mut data = open(state, &row).await?;
    for index in 0..data.entries.len() {
        if matches!(data.entries[index].outcome, Outcome::Sent { .. }) {
            continue;
        }
        let (request, detail) = outgoing(state, &row.id, &data, index)?;
        let first = matches!(data.entries[index].outcome, Outcome::NotSent);
        if first {
            preflight(state, &row).await?;
        }
        let now = Utc::now();
        if refresh_sending(&mut row, &mut data, now.timestamp_millis())? {
            return save_step(state, &mut row, &mut data, index).await;
        }
        let first_token = if first {
            // Sign under the lease. A pause during signing or a lost checkpoint
            // must discard the prepared token before any request goes out.
            let until = (now + RETENTION).timestamp_millis();
            let token = issue(state, &row, detail.clone(), until)?;
            if refresh_sending(&mut row, &mut data, Utc::now().timestamp_millis())? {
                return save_step(state, &mut row, &mut data, index).await;
            }
            data.entries[index].outcome = Outcome::InProgress { until };
            set_deadline(&mut row, now + RETENTION);
            save_step(state, &mut row, &mut data, index).await?;
            Some(token)
        } else {
            if now + REPLAY_MARGIN >= row.expires_at {
                row.due_at = Some(bson::DateTime::from_chrono(row.expires_at));
                return save_step(state, &mut row, &mut data, index).await;
            }
            None
        };
        let result = Box::pin(attempt(
            state,
            &row,
            &data,
            index,
            request,
            detail,
            first_token,
        ))
        .await;
        match &result {
            Ok(Outcome::Sent { .. }) => {
                if index + 1 == data.entries.len() {
                    finish(&mut row, State::Sent, Utc::now());
                }
            }
            Ok(Outcome::Refused { error }) => {
                data.reason_code = Some(
                    if error == "revision_mismatch" {
                        "revision_changed"
                    } else {
                        "request_refused"
                    }
                    .into(),
                );
                finish(&mut row, State::Failed, Utc::now());
            }
            Err(error) => {
                let delay = match error {
                    Error::RetryAfter(_, _, delay) => {
                        i64::try_from(delay.as_millis()).unwrap_or(i64::MAX)
                    }
                    _ => 0,
                };
                row.due_at = Some(bson::DateTime::from_millis(
                    Utc::now()
                        .timestamp_millis()
                        .saturating_add(delay.max(15000))
                        .min(row.expires_at.timestamp_millis()),
                ));
                return save_step(state, &mut row, &mut data, index).await;
            }
            _ => return Err(Error::Changed),
        }
        data.entries[index].outcome = result?;
        if row.state == State::Sending
            && refresh_sending(&mut row, &mut data, Utc::now().timestamp_millis())?
        {
            // The cutoff can lie days back. The requester gets the usual time
            // to fetch an answer that arrived just now.
            finish(&mut row, State::Failed, Utc::now());
        }
        save_step(state, &mut row, &mut data, index).await?;
        if row.state != State::Sending {
            return Ok(());
        }
    }
    Ok(())
}

pub(crate) async fn sweep(state: &AppState) -> Result<()> {
    let rows =
        transaction_service::durable_database(&state.db).collection::<Approval>(COLLECTION_NAME);
    let mut expired = rows
        .find(doc! {"secret_until":{"$lte":bson::DateTime::now()}})
        .limit(50)
        .await?;
    while let Some(mut row) = expired.try_next().await? {
        let _ = purge_secrets(state, &mut row).await;
    }
    rows.update_many(
        doc! {"state":"waiting","expires_at":{"$lte":bson::DateTime::now()}},
        doc! {"$set":{"state":"expired"}},
    )
    .await?;
    let now = bson::DateTime::now();
    let mut overdue = rows
        .find(doc! {"state":"sending","expires_at":{"$lte":now},
        "purge_at":{"$gt":now}})
        .limit(50)
        .await?;
    while let Some(row) = overdue.try_next().await? {
        let _ = load(state, &row.user_id, &row.id, None).await;
    }
    process(state, None).await
}

pub(super) fn kick(state: &AppState, id: &str) {
    let state = state.clone();
    let id = id.to_owned();
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::WorkspaceSetup, async move {
        if let Some(_work) = state.shutdown.background() {
            let _ = Box::pin(process(&state, Some(&id))).await;
        }
    });
}

async fn process(state: &AppState, id: Option<&str>) -> Result<()> {
    if deployment(state).is_err() || state.shutdown.is_draining() {
        return Ok(());
    }
    let now = bson::DateTime::now();
    let rows =
        transaction_service::durable_database(&state.db).collection::<Approval>(COLLECTION_NAME);
    let mut due = doc! {"state":"sending","due_at":{"$lte":now},"expires_at":{"$gt":now}};
    if let Some(id) = id {
        due.insert("_id", id);
    }
    let lease = bson::DateTime::from_chrono(Utc::now() + Duration::seconds(120));
    if let Some(row) = rows
        .find_one_and_update(due, doc! {"$inc":{"epoch":1_i64},"$set":{"due_at":lease}})
        .sort(doc! {"due_at":1})
        .return_document(ReturnDocument::After)
        .await?
    {
        Box::pin(deliver(state, row)).await?;
    }
    Ok(())
}
