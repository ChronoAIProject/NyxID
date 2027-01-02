//! Native Agent service decisions. All observations use the chat key. Only the
//! final, reviewed decision crosses the gateway as the personal owner.
use super::*;
use crate::{
    errors::AppResult,
    models::{
        assistant_agent::AssistantAgent, assistant_conversation::AssistantConversation,
        assistant_settings::AccessMode,
    },
    services::{
        assistant_account_tools::ToolResult, assistant_acknowledgement_service as acks,
        assistant_card_text as cards, assistant_cma_admission as admission,
        assistant_cma_sandbox_service as sandboxes, assistant_everyday, assistant_nyxagent,
        assistant_service_execution, assistant_team_service, identity_service::PrincipalClaims,
        mcp_service::canonical_sha256,
    },
};
use reqwest::Method;

pub(in crate::services) fn owner_turn(
    row: &AssistantConversation,
    agent: &AssistantAgent,
    chat: &acks::ChatAuthority,
) -> bool {
    crate::services::assistant_workspaces::setup::private_owner(chat)
        && chat.confirmation_policy.is_none()
        && chat.user_id == row.user_id
        && chat.conversation_id == row.id
        && chat.api_key_id == row.credential_api_key_id
        && chat.agent_id == agent.id
        && row.active_turn.as_ref().is_some_and(|turn| {
            turn.first_party_owner
                && turn.artifact_watch_id.is_none()
                && Some(&turn.turn_id) == chat.turn_id.as_ref()
        })
        && assistant_everyday::private_owner_message(row, Some(agent))
}

pub(in crate::services) async fn require_owner(
    db: &mongodb::Database,
    chat: &acks::ChatAuthority,
    mode: AccessMode,
) -> AppResult<()> {
    let live = assistant_service_execution::live_authority(db, chat, "cma_access_decision").await?;
    let row = assistant_nyxagent::get(db, &live.user_id, &live.conversation_id).await?;
    let agent = assistant_team_service::agent(db, &live.user_id, &live.agent_id).await?;
    if !owner_turn(&row, &agent, &live) || acks::effective_access_mode(db, &live).await? != mode {
        return Err(AppError::Forbidden(
            "CMA access decisions require the owner's current private NyxBot turn".into(),
        ));
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
pub(super) struct Request {
    id: String,
    agent_id: String,
    pub(super) status: String,
    services: Vec<String>,
    reason: String,
    // Bind all review context (including GitHub scope and credential revisions)
    // without returning connection identifiers or other upstream data.
    #[serde(skip)]
    revision: String,
}

fn parse_request(value: &Value, agent: &str) -> CmaResult<Request> {
    let mut row: Request =
        serde_json::from_value(value.clone()).map_err(|_| CmaGatewayError::InvalidResponse)?;
    if row.agent_id != agent
        || validate_remote_id(&row.id).is_err()
        || !matches!(
            row.status.as_str(),
            "pending" | "connecting" | "applying" | "succeeded" | "failed" | "denied"
        )
        || !admission::valid_access_services(&row.services)
        || row.reason.trim().is_empty()
        || row.reason.len() > 2048
        || row
            .reason
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(CmaGatewayError::InvalidResponse);
    }
    row.revision = canonical_sha256(value.clone());
    Ok(row)
}

pub(super) fn parse_requests(body: &Value, agent: &str) -> CmaResult<Vec<Request>> {
    let items = body["items"]
        .as_array()
        .ok_or(CmaGatewayError::InvalidResponse)?;
    let mut ids = std::collections::HashSet::new();
    items
        .iter()
        .map(|value| {
            let request = parse_request(value, agent)?;
            if !ids.insert(request.id.clone()) {
                return Err(CmaGatewayError::InvalidResponse);
            }
            Ok(request)
        })
        .collect()
}

struct Review {
    agent: String,
    label: String,
    parent: String,
    existing: Vec<String>,
    binding: String,
    requests: Vec<Request>,
}

impl Review {
    async fn read(gateway: &CatalogCmaGateway, owner: &str, agent: &str) -> AppResult<Self> {
        let (_, detail) = gateway
            .request(
                owner,
                Method::GET,
                &["api", "v1", "agents", agent],
                None,
                None,
            )
            .await?;
        let remote = parse_agent(&detail, owner, agent)?;
        let parent = remote.sandbox_id.ok_or_else(sandboxes::missing_creation)?;
        let sandbox = sandboxes::verify_linked_sandbox(gateway, owner, &parent).await?;
        if remote.status == "deleted"
            || sandbox.retired_at.is_some()
            || matches!(
                sandbox.state,
                SandboxObservationState::Retiring | SandboxObservationState::Retired
            )
        {
            return Err(sandboxes::missing_creation());
        }
        let tracked = sandboxes::find_created(&gateway.db, gateway, owner, &parent).await?;
        if let Some(row) = &tracked {
            admission::require_available_parent(row)?;
        }
        let mut existing: Vec<String> =
            serde_json::from_value(detail.get("agent").unwrap_or(&detail)["reach"].clone())
                .map_err(|_| CmaGatewayError::InvalidResponse)?;
        if !existing.is_empty() && !admission::valid_access_services(&existing) {
            return Err(CmaGatewayError::InvalidResponse.into());
        }
        existing.sort();
        let (_, body) = gateway
            .request(
                owner,
                Method::GET,
                &["api", "v1", "agents", agent, "access-requests"],
                None,
                None,
            )
            .await?;
        let requests = parse_requests(&body, agent)?;
        let deployment = gateway
            .execution_fingerprint
            .get()
            .ok_or(CmaGatewayError::ConfigurationRequired)?;
        let label = remote.name.unwrap_or_else(|| agent.into());
        let binding = canonical_sha256(json!([
            owner,
            deployment,
            parent,
            tracked.map(|r| r.generation),
            agent
        ]));
        Ok(Self {
            agent: agent.into(),
            label,
            parent,
            existing,
            binding,
            requests,
        })
    }

    // The proposal survives a decision. Pending-only context (including
    // GitHub revisions) and current reach may change as it is applied.
    fn proposal(&self, row: &Request) -> String {
        canonical_sha256(json!([self.binding, row.id, row.services, row.reason]))
    }

    fn snapshot(&self, row: &Request) -> String {
        let context = canonical_sha256(json!([self.label, self.existing, row.revision]));
        format!("{}|{context}", self.proposal(row))
    }

    fn pending(&self, args: &Value, approve: bool) -> Result<&Request, Box<ToolResult>> {
        let row = self
            .requests
            .iter()
            .find(|r| args["request_id"] == r.id)
            .ok_or_else(|| Box::new(changed()))?;
        if row.status != "pending" {
            let proposal = args["snapshot"].as_str().and_then(|s| s.split_once('|'));
            if proposal.is_some_and(|(id, _)| id == self.proposal(row)) {
                return Err(receipt(row, approve).into());
            }
            return Err(changed().into());
        }
        if args["snapshot"] != self.snapshot(row) {
            return Err(changed().into());
        }
        Ok(row)
    }

    fn list(&self) -> AppResult<ToolResult> {
        let items = self
            .requests
            .iter()
            .filter(|r| r.status == "pending")
            .map(|r| {
                let mut item = json!(r);
                item["snapshot"] = json!(self.snapshot(r));
                item
            })
            .collect::<Vec<_>>();
        let value = json!({"agent_id":self.agent,"label":self.label,"sandbox_id":self.parent,
            "existing_services":self.existing,"items":items});
        if value.to_string().len() > 64 * 1024 {
            return Err(AppError::Conflict("cma_resource_page_too_large".into()));
        }
        Ok(result(value, false))
    }
}

fn result(value: Value, is_error: bool) -> ToolResult {
    ToolResult {
        value,
        is_error,
        permission_request: None,
    }
}

fn changed() -> ToolResult {
    result(
        json!({"error":"cma_access_request_changed",
        "message":"The request changed, disappeared or was answered. List requests again before deciding."}),
        true,
    )
}

fn receipt(row: &Request, approve: bool) -> ToolResult {
    let success = if approve {
        matches!(row.status.as_str(), "connecting" | "applying" | "succeeded")
    } else {
        row.status == "denied"
    };
    if !success {
        return changed();
    }
    result(json!(row), false)
}

pub(in crate::services) async fn execute(
    gateway: &CatalogCmaGateway,
    agent: &str,
    name: &str,
    args: &Value,
) -> AppResult<ToolResult> {
    let (chat, mode) = gateway
        .native_authority
        .as_ref()
        .ok_or(CmaGatewayError::Forbidden)?;
    let db = &gateway.db;
    let owner = &chat.user_id;
    let approve = match name {
        "list_cma_access_requests" => return Review::read(gateway, owner, agent).await?.list(),
        "approve_cma_access_request" => true,
        "deny_cma_access_request" => false,
        _ => return Err(CmaGatewayError::InvalidRequest.into()),
    };
    require_owner(db, chat, *mode).await?;
    let review = Review::read(gateway, owner, agent).await?;
    let row = match review.pending(args, approve) {
        Ok(row) => row,
        Err(result) => return Ok(*result),
    };
    let action = if approve { "approve" } else { "deny" };
    let mut services = review.existing.clone();
    services.extend_from_slice(&row.services);
    services.sort();
    services.dedup();
    if approve && !admission::valid_access_services(&services) {
        return Err(CmaGatewayError::InvalidRequest.into());
    }
    let body = if approve {
        json!({"services":services})
    } else {
        json!({})
    };
    let tool = format!("nyxid__{name}");
    let mut exact = json!({"agent_id":agent,"request_id":row.id,"snapshot":args["snapshot"],
        "sandbox_id":review.parent,"services":row.services,"body":body});
    if let Some(id) = args.get("acknowledgement_id") {
        exact["acknowledgement_id"] = id.clone();
    }
    let class = acks::known_action_class(&tool, &exact).ok_or(CmaGatewayError::InvalidRequest)?;
    let gate = acks::confirmation_needed(db, chat, acks::ActionFacts::of(class), false).await?;
    let mut card = cards::identifiers(&tool, &exact);
    card.lines.push(cards::line(
        if approve {
            "Approve service access for {{name}} ({{detail}})"
        } else {
            "Deny service access for {{name}} ({{detail}})"
        },
        cards::label(&review.label),
        agent,
    ));
    card.lines.push(cards::line(
        "Requested service access for all Agents in Sandbox {{name}} — {{detail}}",
        &review.parent,
        row.services.join(", "),
    ));
    if !review.existing.is_empty() {
        card.lines.push(cards::line(
            "Existing services retained — {{name}}",
            review.existing.join(", "),
            "",
        ));
    }
    card.lines.push(cards::line(
        "Service access has no fixed expiry. The owner can remove it.",
        "",
        "",
    ));
    card.lines.push(cards::line(
        "Agent's reason — {{name}}",
        json!(cards::clean(&row.reason)).to_string(),
        "",
    ));
    let summary = cards::summary(&card);
    if let Some(need) = gate.ask() {
        if let Some(refusal) = Box::pin(acks::confirm_presented(
            db, chat, &tool, &exact, &need, &summary, &card,
        ))
        .await?
        {
            return Ok(result(refusal, true));
        }
    } else if let Some(id) = exact["acknowledgement_id"].as_str()
        && !Box::pin(acks::consume_action(db, chat, id, &tool, &exact)).await?
    {
        // A mode switch cannot turn a refused or spent answer into consent.
        return Ok(result(json!({"error":"acknowledgement_invalid"}), true));
    }

    // Send only the body reviewed above. A matching answer from CMA ends
    // the retry here, even if the card has already been consumed.
    let latest = Review::read(gateway, owner, agent).await?;
    if let Err(result) = latest.pending(args, approve) {
        return Ok(*result);
    }
    // Recheck the private owner turn after the final read and immediately
    // before constructing the person-signed request.
    require_owner(db, chat, *mode).await?;

    let key = canonical_sha256(json!([
        "nyxid-cma-access-v1",
        owner,
        review.parent,
        agent,
        row.id,
        action,
        body
    ]));
    let (response, base) = gateway
        .exchange(
            owner,
            Method::POST,
            &[
                "api",
                "v1",
                "agents",
                agent,
                "access-requests",
                &row.id,
                action,
            ],
            None,
            &[],
            Some(&key),
            Some(body.to_string().into_bytes()),
            &PrincipalClaims::person(),
        )
        .await?;
    let status = response.status().as_u16();
    let data = bounded_body(response).await;
    if status != 200 {
        return Err(map_status(status, data.as_ref().ok(), &base).into());
    }
    let decided = parse_request(&data?, agent)?;
    if decided.id != row.id || decided.services != row.services || decided.reason != row.reason {
        return Err(CmaGatewayError::InvalidResponse.into());
    }
    if let Some(auto) = gate.auto_allowed() {
        acks::record_auto_allowed(db, chat, &tool, &exact, &auto, &summary).await;
    }
    Ok(receipt(&decided, approve))
}
