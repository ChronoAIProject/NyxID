use super::*;
use crate::{
    models::{
        assistant_agent::{self, AgentKind, AssistantAgent},
        consent::{self, ProtectedConsentRef},
        guild_share::{self, PendingRequest, Share, Status},
        oauth_client,
    },
    services::{consent_service, guild::registration},
};

pub(crate) const SHARE_READY: &str = "assistant:workspace-share-specialist-v1";
pub(crate) const TOOLS_READY: &str = "assistant:workspace-change-specialist-tools-v1";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Operation {
    ShareSpecialist,
    ChangeSpecialistTools,
}

impl Operation {
    async fn ready(self, db: &Database) -> AppResult<()> {
        security_readiness_service::require_serving(
            db,
            match self {
                Self::ShareSpecialist => SHARE_READY,
                Self::ChangeSpecialistTools => TOOLS_READY,
            },
        )
        .await
    }
}

pub(super) fn operation(value: &Value) -> bool {
    matches!(
        value["operation"].as_str(),
        Some("shareSpecialist" | "changeSpecialistTools")
    )
}

// A legacy reader can decode the envelope but will not open it as a delivery list.
pub(super) fn deployment(base: &str) -> String {
    canonical_digest(&json!([base, "specialist"]))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    tools: Tools,
    #[serde(skip_serializing_if = "Option::is_none")]
    access: Option<Assignment>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    operation: Operation,
    workspace_id: WorkspaceId,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    body: Body,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Request {
    proposal: Proposal,
    consent: ProtectedConsentRef,
    initial: Facts,
    reviewed: Option<Facts>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Workspace {
    pub name: String,
    pub member: String,
    pub runtime: String,
    pub binding: String,
    pub listed: Option<Listing>,
    #[serde(skip)]
    pub roster: std::collections::HashMap<String, Listing>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Listing {
    pub id: String,
    pub revision: u64,
    pub active: bool,
    pub access: guild_client::contract::runtime::AgentAccess,
}

#[derive(Clone, Serialize, Deserialize)]
struct Facts {
    workspace: Workspace,
    selection: Option<Selection>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Selection {
    pub id: String,
    name: String,
    pub generation: i64,
    current: Option<Grant>,
    authority: String,
    resources: String,
    model: String,
    mode: crate::models::assistant_settings::AccessMode,
}

#[derive(Clone, Serialize, Deserialize)]
struct Grant {
    tools: Tools,
    access: Assignment,
    remote: String,
}

impl Request {
    pub(super) fn operation(&self) -> Operation {
        self.proposal.operation
    }
    pub(super) fn audit_target(&self) -> Value {
        let facts = self.reviewed.as_ref().unwrap_or(&self.initial);
        json!({"operation":self.operation(),"workspace_id":self.proposal.workspace_id,
               "agent_id":facts.selection.as_ref().map(|s|&s.id)})
    }
    pub(super) fn status(&self, view: &mut Value, state: State, failure: Option<&str>) {
        let (status, reason) = match state {
            State::Waiting => ("waiting", None),
            State::Sending => ("saved", None),
            State::Sent => ("active", None),
            State::Failed => ("failed", failure),
            State::Declined => ("declined", Some("decision_declined")),
            State::Expired => ("expired", Some("review_expired")),
        };
        view["status"] = json!(status);
        if let Some(reason) = reason {
            view["reason_code"] = json!(reason);
        }
    }
}

fn specialist(agent: &AssistantAgent) -> bool {
    agent.kind == AgentKind::Specialist
        && team::valid_name(&agent.name)
        && schema::visible_name(&agent.name, 100)
}

fn live_share(share: &Share, workspace: &Workspace) -> bool {
    share.organization.is_none()
        && share.member_id == workspace.member
        && share.runtime_id == workspace.runtime
        && share.remote_id.is_some()
        && share.status == Status::Active
        && share.observed_generation == Some(share.generation)
        && share.ended_generation != Some(share.generation)
}

async fn resolve(
    state: &AppState,
    owner: &str,
    proposal: &Proposal,
    original: Option<&Facts>,
    preview: Option<&str>,
) -> Result<Facts> {
    let named = proposal.agent_id.as_deref();
    let mut workspace = registration::request_target(
        state,
        owner,
        &proposal.workspace_id,
        named,
        original.is_some() && named.is_none(),
    )
    .await?
    .ok_or(Error::Missing)?;
    if !schema::visible_name(&workspace.name, 100) {
        return Err(Error::Unavailable);
    }
    let prior = original.and_then(|facts| facts.selection.as_ref());
    let selected = named.or(preview).or_else(|| prior.map(|s| s.id.as_str()));
    let selection = if let Some(id) = selected {
        if named.is_none() {
            workspace.listed = workspace.roster.get(id).cloned();
        }
        let require_share = proposal.operation == Operation::ChangeSpecialistTools
            || (preview.is_none() && prior.is_some_and(|s| s.current.is_some()));
        match Box::pin(select(
            state,
            owner,
            &proposal.workspace_id,
            &workspace,
            id,
            require_share,
        ))
        .await
        {
            Err(Error::Missing | Error::Unavailable | Error::Refused) if named.is_none() => None,
            other => other?,
        }
    } else {
        None
    };
    Ok(Facts {
        workspace,
        selection,
    })
}

async fn select(
    state: &AppState,
    owner: &str,
    workspace_id: &WorkspaceId,
    workspace: &Workspace,
    id: &str,
    require_share: bool,
) -> Result<Option<Selection>> {
    let db = &state.db;
    let agent = db
        .collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":id,"user_id":owner,"kind":"specialist","destroyed_at":null})
        .await?
        .filter(specialist)
        .ok_or(Error::Missing)?;
    let previous = registration::current(db, owner, id, workspace_id.as_str()).await?;
    let generation = previous.as_ref().map_or(0, |s| s.generation);
    let existing = previous.filter(|s| s.desired);
    if require_share && existing.is_none() {
        return Err(Error::Missing);
    }
    if workspace
        .listed
        .as_ref()
        .is_some_and(|listing| !listing.active)
    {
        return Ok(None);
    }
    let current = if let Some(s) = existing {
        if matches!(s.status, Status::Disabled | Status::Paused) {
            return Ok(None);
        }
        if matches!(s.status, Status::Pending | Status::Retrying) {
            return Err(Error::Unavailable);
        }
        if !live_share(&s, workspace) {
            return Err(Error::Missing);
        }
        let remote = s.remote_id.ok_or(Error::Missing)?;
        let listing = workspace.listed.as_ref().ok_or(Error::Missing)?;
        if listing.id != remote {
            return Err(Error::Missing);
        }
        if listing.access != crate::services::guild::assignment::remote(s.access) {
            return Err(Error::Unavailable);
        }
        Some(Grant {
            tools: s.tools,
            access: s.access,
            remote,
        })
    } else {
        None
    };
    let (model, mode, resources) = Box::pin(inventory::sharing_resources(state, &agent)).await?;
    Ok(Some(Selection {
        authority: authority(&agent),
        id: agent.id,
        name: agent.name,
        generation,
        current,
        model,
        mode,
        resources,
    }))
}

fn authority(agent: &AssistantAgent) -> String {
    canonical_digest(&json!([
        inventory::authority(agent),
        agent.owner_model_route
    ]))
}

pub(super) async fn prepare(
    state: &AppState,
    owner: &str,
    requester: &Requester,
    mut requests: Vec<Value>,
) -> Result<Request> {
    if requests.len() != 1 {
        return Err(Error::Invalid);
    }
    let raw = requests.remove(0);
    if !raw["body"].is_object()
        || raw.get("agent_id").is_some_and(Value::is_null)
        || raw["body"].get("access").is_some_and(Value::is_null)
    {
        return Err(Error::Invalid);
    }
    let proposal: Proposal = serde_json::from_value(raw).map_err(|_| Error::Invalid)?;
    if proposal
        .agent_id
        .as_deref()
        .is_some_and(|id| !schema::visible_name(id, 256))
        || match proposal.operation {
            Operation::ShareSpecialist => proposal.body.access.is_none(),
            Operation::ChangeSpecialistTools => {
                proposal.body.access.is_some() || proposal.agent_id.is_none()
            }
        }
    {
        return Err(Error::Invalid);
    }
    proposal.operation.ready(&state.db).await?;
    let consent = consent_service::check_consent(&state.db, owner, &requester.id, PROXY_SCOPE)
        .await?
        .ok_or(Error::Refused)?;
    let consent = consent_service::protected_reference(&consent)?;
    let initial = resolve(state, owner, &proposal, None, None).await?;
    if proposal.agent_id.is_some() && initial.selection.is_none() {
        return Err(Error::Missing);
    }
    Ok(Request {
        proposal,
        consent,
        initial,
        reviewed: None,
    })
}

fn request(data: &Payload) -> Result<&Request> {
    data.sharing.as_ref().ok_or(Error::Unavailable)
}

async fn view(
    state: &AppState,
    row: &Approval,
    data: &Payload,
    facts: &Facts,
    complete: bool,
) -> Result<Value> {
    let sharing = request(data)?;
    let mut entry = json!(sharing.proposal);
    entry["workspace_name"] = json!(facts.workspace.name);
    if data.reason_code.as_deref() == Some("registration_refused")
        && let Some((tools, access)) = sharing.rollback()
    {
        entry["retained"] = json!({"tools":tools, "access":access});
    }
    if let Some(s) = &facts.selection {
        entry["agent_id"] = json!(s.id);
        entry["agent_name"] = json!(s.name);
        entry["model"] = json!(s.model);
        entry["mode"] = json!(s.mode);
        entry["current"] = s
            .current
            .as_ref()
            .map_or(Value::Null, |g| json!({"tools":g.tools,"access":g.access}));
    }
    if row.state == State::Waiting && complete && sharing.proposal.agent_id.is_none() {
        let workspace_id = sharing.proposal.workspace_id.as_str();
        let mut shares = state
            .db
            .collection::<Share>(guild_share::COLLECTION_NAME)
            .find(doc! {"user_id":&row.user_id,"workspace_id":workspace_id,"desired":true})
            .await?;
        let mut unavailable = std::collections::HashSet::new();
        while let Some(share) = shares.try_next().await? {
            if !live_share(&share, &facts.workspace) {
                unavailable.insert(share.agent_id);
            }
        }
        let mut choices = state
            .db
            .collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
            .find(doc! {"user_id":&row.user_id,"kind":"specialist","destroyed_at":null})
            .sort(doc! {"name":1,"_id":1})
            .await?
            .try_collect::<Vec<_>>()
            .await?;
        choices.retain(|a| specialist(a) && !unavailable.contains(&a.id));
        let missing = Box::pin(inventory::missing_sharing_models(
            &state.db,
            &row.user_id,
            &choices,
        ))
        .await?;
        entry["choices"] = json!(
            choices
                .iter()
                .map(|a| {
                    let mut choice = json!({"id":a.id,"name":a.name});
                    if facts.workspace.roster.get(&a.id).is_some_and(|l| !l.active) {
                        choice["unavailable"] = json!(true);
                    } else if missing.contains(&a.id) {
                        choice["unavailable"] = json!(true);
                        choice["reason_code"] = json!("model_unavailable");
                    }
                    choice
                })
                .collect::<Vec<_>>()
        );
    }
    let mut view = json!({"id":row.id,"requester":data.requester,"expires_at":row.expires_at,"requests":[entry]});
    sharing.status(&mut view, row.state, data.reason_code.as_deref());
    if let Some(uri) = &data.return_to {
        if plans::registered(&state.db, &data.requester.id, uri)
            .await
            .is_err()
        {
            return Ok(view);
        }
        view["return_to"] = json!(uri);
    }
    if row.state == State::Waiting
        && complete
        && let Some(selected) = &facts.selection
    {
        if let Some(choices) = view["requests"][0]["choices"].as_array()
            && !choices.iter().any(|c| {
                c["id"] == selected.id && c["name"] == selected.name && c["unavailable"] != true
            })
        {
            return Ok(view);
        }
        let consent = consent_service::check_consent(
            &state.db,
            &row.user_id,
            &data.requester.id,
            PROXY_SCOPE,
        )
        .await?;
        if consent
            .as_ref()
            .and_then(|c| consent_service::protected_reference(c).ok())
            .as_ref()
            != Some(&sharing.consent)
        {
            return Ok(view);
        }
        let initial = sharing.reviewed.as_ref().unwrap_or(&sharing.initial);
        if json!(initial) != json!(facts) {
            view["requests"][0]["changed"] = json!(true);
        }
        view["digest"] = json!(canonical_digest(&json!([
            row.generation,
            row.digest,
            view,
            facts,
            "owner_pays",
            "child_work"
        ])));
    }
    Ok(view)
}

pub(super) async fn decide(
    state: &AppState,
    person: Person,
    mut row: Approval,
    mut data: Payload,
    decision: Option<Decision>,
) -> Result<Value> {
    let sharing = request(&data)?;
    let original = sharing.reviewed.as_ref().unwrap_or(&sharing.initial);
    if row.state != State::Waiting {
        return view(state, &row, &data, original, false).await;
    }
    if matches!(decision, Some(Decision::Decline)) {
        finish(&mut row, State::Declined, Utc::now());
        save(
            state,
            &mut row,
            &data,
            Some((person, "workspace_request_declined")),
        )
        .await?;
        return view(state, &row, &data, original, false).await;
    }
    let proposal = &sharing.proposal;
    let preview = match &decision {
        Some(Decision::Preview { agent_id }) => {
            if proposal.agent_id.is_some() || !schema::visible_name(agent_id, 256) {
                return Err(Error::Invalid);
            }
            Some(agent_id.as_str())
        }
        _ => None,
    };
    if let Err(error) = sharing.operation().ready(&state.db).await {
        if decision.is_none() {
            return view(state, &row, &data, original, false).await;
        }
        return Err(error.into());
    }
    let facts = match Box::pin(resolve(
        state,
        &row.user_id,
        proposal,
        Some(original),
        preview,
    ))
    .await
    {
        Ok(facts) if preview.is_some() && facts.selection.is_none() => return Err(Error::Changed),
        Ok(facts) if proposal.agent_id.is_some() && facts.selection.is_none() => {
            if decision.is_some() {
                return Err(Error::Changed);
            }
            let mut paused = view(state, &row, &data, original, false).await?;
            paused["requests"][0]["unavailable"] = json!(true);
            return Ok(paused);
        }
        Ok(facts) => facts,
        Err(Error::Missing) => {
            let original = original.clone();
            data.reason_code = Some("selection_unavailable".into());
            finish(&mut row, State::Failed, Utc::now());
            save(
                state,
                &mut row,
                &data,
                Some((person, "workspace_request_unavailable")),
            )
            .await?;
            return view(state, &row, &data, &original, false).await;
        }
        Err(_) if decision.is_none() => return view(state, &row, &data, original, false).await,
        Err(error) => return Err(error),
    };
    let lost_pick = sharing.reviewed.is_some() && facts.selection.is_none();
    data.requester.name = plans::app_name(&state.db, Some(&data.requester.id)).await?;
    let sharing = data.sharing.as_mut().ok_or(Error::Unavailable)?;
    if preview.is_some() || lost_pick {
        let event = if lost_pick {
            sharing.reviewed = None;
            "workspace_request_selection_cleared"
        } else {
            sharing.reviewed = Some(facts.clone());
            "workspace_request_selected"
        };
        save(state, &mut row, &data, Some((person, event))).await?;
        if lost_pick && decision.is_some() {
            return Err(Error::Changed);
        }
        return view(state, &row, &data, &facts, true).await;
    }
    let review = view(state, &row, &data, &facts, true).await?;
    let Some(Decision::Approve { digest }) = decision else {
        return Ok(review);
    };
    if review["digest"].as_str() != Some(digest.as_str()) {
        return Err(Error::Changed);
    }
    let selected = facts.selection.as_ref().ok_or(Error::Changed)?;
    active(state, &row.user_id).await?;
    let sharing = data.sharing.as_mut().ok_or(Error::Unavailable)?;
    sharing.reviewed = Some(facts.clone());
    row.state = State::Sending;
    set_deadline(&mut row, Utc::now() + RETENTION);
    seal(state, &mut row, &data).await?;
    let proposal = &request(&data)?.proposal;
    let ticket = ApprovalReview {
        person,
        row: &row,
        data: &data,
        workspace: &proposal.workspace_id,
        selection: selected,
        tools: proposal.body.tools,
        access: proposal.body.access,
        binding: &facts.workspace.binding,
    };
    Box::pin(registration::save_request(state, &ticket))
        .await
        .map_err(|e| match e {
            AppError::Conflict(_) | AppError::NotFound(_) | AppError::BadRequest(_) => {
                Error::Changed
            }
            other => other.into(),
        })?;
    let mut saved = view(state, &row, &data, &facts, false).await?;
    saved["approved_digest"] = json!(digest);
    Ok(saved)
}

pub(crate) struct ApprovalReview<'a> {
    person: Person,
    row: &'a Approval,
    data: &'a Payload,
    pub workspace: &'a WorkspaceId,
    pub selection: &'a Selection,
    pub tools: Tools,
    pub access: Option<Assignment>,
    pub binding: &'a str,
}

fn changed() -> AppError {
    AppError::Conflict("Sharing details changed".into())
}

impl ApprovalReview<'_> {
    pub(crate) fn actor(&self) -> audit_service::AuditActor {
        audit_service::AuditActor {
            user_id: self.row.user_id.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        }
    }

    pub(crate) fn check_agent(&self, agent: &AssistantAgent) -> AppResult<()> {
        if !specialist(agent) || authority(agent) != self.selection.authority {
            return Err(changed());
        }
        Ok(())
    }

    pub(crate) fn check_current(&self, old: Option<&Share>) -> AppResult<()> {
        match (old.filter(|s| s.desired), &self.selection.current) {
            (None, None) => Ok(()),
            (Some(s), Some(g))
                if s.status == Status::Active
                    && s.observed_generation == Some(s.generation)
                    && s.ended_generation != Some(s.generation)
                    && s.remote_id.as_ref() == Some(&g.remote)
                    && s.tools == g.tools
                    && s.access == g.access =>
            {
                Ok(())
            }
            _ => Err(changed()),
        }
    }

    pub(crate) async fn commit(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        share: &Share,
    ) -> AppResult<PendingRequest> {
        let row = self.row;
        let client = &self.data.requester;
        let request = self.data.sharing.as_ref().ok_or_else(changed)?;
        if !request.matches(share) {
            return Err(changed());
        }
        request.operation().ready(db).await?;
        store::recheck(tx, db, &row.user_id, Actor::Human(self.person)).await?;
        let mut app = doc! {"_id":&client.id,"is_active":true};
        if let Some(uri) = &self.data.return_to {
            app.insert("redirect_uris", uri);
        }
        db.collection::<Document>(oauth_client::COLLECTION_NAME)
            .find_one(app)
            .projection(doc! {"client_name":1})
            .session(&mut *tx)
            .await?
            .filter(|app| plans::display_name(app) == client.name)
            .ok_or_else(changed)?;
        let filter = doc! {
            "_id":&request.consent.consent_id, "revision":&request.consent.consent_revision,
            "client_id":&client.id, "user_id":&row.user_id,
            "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]
        };
        let consent = db
            .collection::<consent::Consent>(consent::COLLECTION_NAME)
            .find_one_and_update(
                filter,
                doc! {"$set":{"issuance_fence":Uuid::new_v4().to_string()}},
            )
            .session(&mut *tx)
            .await?
            .ok_or_else(changed)?;
        if !consent.scopes.split_whitespace().any(|s| s == PROXY_SCOPE) {
            return Err(changed());
        }
        let guard = doc! {
            "_id":&row.id, "user_id":&row.user_id, "client":&row.client,
            "state":"waiting", "generation":row.generation-1, "epoch":row.epoch,
            "$expr":{"$gt":["$expires_at","$$NOW"]}
        };
        if db
            .collection::<Approval>(COLLECTION_NAME)
            .replace_one(guard, row)
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(changed());
        }
        audit(tx, db, row, self.data, "workspace_request_approved").await?;
        Ok(PendingRequest {
            id: row.id.clone(),
            deadline: bson::DateTime::from_chrono(row.expires_at),
        })
    }
}

impl Request {
    fn rollback(&self) -> Option<(Tools, Assignment)> {
        let old = self
            .reviewed
            .as_ref()?
            .selection
            .as_ref()?
            .current
            .as_ref()?;
        let tools = self.proposal.body.tools;
        let access = self.proposal.body.access.unwrap_or(old.access);
        (tools > old.tools || access > old.access)
            .then_some((tools.min(old.tools), access.min(old.access)))
    }

    pub(super) fn expiry_reason(&self) -> &'static str {
        if self.rollback().is_some()
            || self
                .reviewed
                .as_ref()
                .and_then(|f| f.selection.as_ref())
                .is_some_and(|s| s.current.is_none())
        {
            "registration_refused"
        } else {
            "outcome_unknown"
        }
    }

    fn matches(&self, share: &Share) -> bool {
        let Some(facts) = &self.reviewed else {
            return false;
        };
        let Some(selection) = &facts.selection else {
            return false;
        };
        let proposed = &self.proposal;
        let access = proposed
            .body
            .access
            .or_else(|| selection.current.as_ref().map(|s| s.access));
        share.desired
            && share.organization.is_none()
            && share.workspace_id == proposed.workspace_id.as_str()
            && share.agent_id == selection.id
            && share.generation == selection.generation + 1
            && share.runtime_id == facts.workspace.runtime
            && share.member_id == facts.workspace.member
            && share.tools == proposed.body.tools
            && Some(share.access) == access
            && selection
                .current
                .as_ref()
                .is_none_or(|g| share.remote_id.as_ref() == Some(&g.remote))
    }
}

pub(super) async fn pending(db: &Database, row: &Approval, request: &Request) -> Result<bool> {
    let selection = request
        .reviewed
        .as_ref()
        .and_then(|f| f.selection.as_ref())
        .ok_or(Error::Unavailable)?;
    let share = registration::current(
        db,
        &row.user_id,
        &selection.id,
        request.proposal.workspace_id.as_str(),
    )
    .await?;
    Ok(share.is_some_and(|s| {
        s.pending_request.as_ref().is_some_and(|p| p.id == row.id) && request.matches(&s)
    }))
}

pub(crate) async fn settle(
    state: &AppState,
    share: &Share,
    mut fence: Document,
    mut set: Document,
    confirmed: bool,
    retry_at: bson::DateTime,
) -> AppResult<bool> {
    let db = &state.db;
    let pending = share.pending_request.as_ref().ok_or_else(changed)?;
    let row = db
        .collection::<Approval>(COLLECTION_NAME)
        .find_one(doc! {"_id":&pending.id,"user_id":&share.user_id,"due_at":null})
        .await?;
    let mut active = false;
    let mut previous = None;
    let mut rollback = None;
    let mut retry = false;
    let mut replacement = None;
    if let Some(mut row) = row {
        let mut data = unseal(state, &row).await.map_err(|_| changed())?;
        let request = data.sharing.as_ref().ok_or_else(changed)?;
        let facts = request.reviewed.as_ref().ok_or_else(changed)?;
        previous = facts
            .selection
            .as_ref()
            .and_then(|s| s.current.as_ref())
            .map(|g| g.remote.clone());
        rollback = request.rollback();
        let deadline = row.expires_at;
        let now = Utc::now();
        let reason =
            if !request.matches(share) {
                Some("superseded")
            } else if now >= deadline {
                Some(request.expiry_reason())
            } else if !confirmed
                || facts.workspace.listed.as_ref().is_some_and(|listing| {
                    set.get_str("remote_id").ok() != Some(listing.id.as_str())
                })
            {
                retry = previous.is_some() && rollback.is_none() && row.state == State::Sending;
                Some("registration_refused")
            } else {
                None
            };
        if row.state == State::Sending && !retry {
            active = reason.is_none();
            data.reason_code = reason.map(str::to_owned);
            finish(
                &mut row,
                if active { State::Sent } else { State::Failed },
                now.min(deadline),
            );
            seal(state, &mut row, &data).await.map_err(|_| changed())?;
            replacement = Some(row);
        }
    }
    fence.extend(doc! {
        "pending_request.id":&pending.id, "desired":true,
        "tools":bson::to_bson(&share.tools).map_err(|_|changed())?,
        "access":bson::to_bson(&share.access).map_err(|_|changed())?,
        "user_id":&share.user_id, "agent_id":&share.agent_id, "runtime_id":&share.runtime_id,
        "member_id":&share.member_id, "workspace_id":&share.workspace_id
    });
    if active {
        fence.insert(
            "pending_request.deadline",
            doc! {"$gt":bson::DateTime::now()},
        );
    } else if let Some(remote) = previous {
        let generation = share.generation + i64::from(rollback.is_some());
        if let Some((tools, access)) = rollback {
            set.extend(doc! {
                "tools":bson::to_bson(&tools).map_err(|_|changed())?,
                "access":bson::to_bson(&access).map_err(|_|changed())?,
                "generation":generation,
            });
        }
        set.insert("remote_id", remote);
        if set.contains_key("ended_generation") || share.ended_generation == Some(share.generation)
        {
            set.insert("ended_generation", generation);
            set.insert("status", "blocked");
        } else if retry {
            set.insert("status", "retrying");
            set.remove("observed_generation");
        } else {
            set.extend(doc! {"observed_generation":generation,"status":"pending","due_at":bson::DateTime::now()});
        }
        if retry {
            set.insert("due_at", retry_at);
        }
    } else {
        set.extend(
            doc! {"desired":false,"tools":"off","access":"owner","observed_generation":null,
            "status":"archiving","due_at":bson::DateTime::now()},
        );
    }
    let mut update = doc! {"$set":set,"$currentDate":{"updated_at":true}};
    if !retry {
        update.insert("$unset", doc! {"pending_request":""});
    }
    let transfer = rollback
        .filter(|_| !active && share.continues_registration())
        .map(|(tools, _)| tools);
    let args = (db, &fence, &update, &replacement, share, transfer);
    transaction_service::run_db_only(
        db,
        &args,
        |tx, &(db, fence, update, replacement, share, transfer)| {
            Box::pin(async move {
                let result = db
                    .collection::<Share>(guild_share::COLLECTION_NAME)
                    .update_one(fence.clone(), update.clone())
                    .session(&mut *tx)
                    .await?;
                if result.matched_count == 0 {
                    return Ok(false);
                }
                if let Some(tools) = transfer {
                    Box::pin(registration::resume_request(db, tx, share, tools)).await?;
                }
                if let Some(row) = replacement {
                    let mut guard = doc! {
                        "_id": &row.id, "user_id": &row.user_id, "state": "sending",
                        "generation": row.generation - 1, "epoch": row.epoch
                    };
                    if row.state == State::Sent {
                        guard.insert("$expr", doc! {"$gt":["$expires_at","$$NOW"]});
                    }
                    let written = db
                        .collection::<Approval>(COLLECTION_NAME)
                        .replace_one(guard, row)
                        .session(tx)
                        .await?;
                    if written.matched_count != 1 {
                        return Err(changed());
                    }
                }
                Ok(true)
            })
        },
    )
    .await
}
