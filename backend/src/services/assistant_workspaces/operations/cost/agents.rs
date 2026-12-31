//! Only a direct match to an agent identifies the source of unpriced runs.
use super::*;
use guild_client::contract::{
    runtime::AgentQuery,
    usage::{UsageBy, UsageQuery, UsageReport},
};

#[derive(Deserialize)]
pub(in crate::services::assistant_workspaces::operations) struct AgentRuntime {
    id: AgentId,
    runtime_id: RuntimeId,
}
impl Reader<'_> {
    async fn runtimes(&self, ws: &WorkspaceId) -> Result<HashMap<String, RuntimeId>> {
        let mut query = AgentQuery {
            limit: Some(PAGE_SIZE as u32),
            ..Default::default()
        };
        let mut agents = HashMap::new();
        let mut cursors = HashSet::new();
        for _ in 0..16 {
            let page: Page<AgentRuntime> = match self {
                Self::Chat(facts) => facts.cost_agents(&query).await?,
                Self::Page(state, person) => {
                    let mut request = call(state, "listAgents", Some(ws), None)?;
                    request.request = request.request.query(&query);
                    parse(&request.send(state, *person).await?)?
                }
            };
            map::check_page(
                page.items.len(),
                page.next_cursor.as_deref(),
                query.cursor.as_deref(),
            )?;
            for a in page.items {
                if agents.insert(a.id.to_string(), a.runtime_id).is_some() {
                    return Err(Error::Unavailable);
                }
            }
            let Some(next) = page.next_cursor else {
                return Ok(agents);
            };
            if !cursors.insert(next.clone()) {
                break;
            }
            query.cursor = Some(next);
        }
        Err(Error::Unavailable)
    }
    async fn credits(&self, ws: &WorkspaceId) -> Result<bool> {
        match self {
            Self::Chat(facts) => Ok(facts.info().spend_unit == "credit"),
            Self::Page(state, person) => {
                let request = call(state, "getWorkspace", Some(ws), None)?;
                let place: Workspace = parse(&request.send(state, *person).await?)?;
                Ok(place.id == *ws && place.spend_unit.as_deref() == Some("credit"))
            }
        }
    }

    pub(in crate::services::assistant_workspaces::operations) async fn report(
        &self,
        state: &AppState,
        actor: &str,
        ws: &WorkspaceId,
        query: &UsageQuery,
        page: &UsageReport,
    ) -> Result<Value> {
        let mut report = activity::usage(ws, query, page)?;
        if query.by != UsageBy::Agent {
            return Ok(report);
        }
        let rows = report["items"].as_array_mut().ok_or(Error::Unavailable)?;
        Box::pin(crate::services::guild::agent_spend(
            state, actor, ws, query, rows,
        ))
        .await?;

        let Some(config) = &state.guild else {
            return Ok(report);
        };
        let visible = |row: &Value, data: &guild_client::contract::usage::UsageRow| {
            !row["spend_micros"].is_null()
                && data.runs_of_unknown_cost > 0
                && data.runs_of_unknown_cost <= data.runs
        };
        if !rows.iter().zip(&page.items).any(|(r, d)| visible(r, d)) {
            return Ok(report);
        }
        // Only this optional lookup may fail here. Keep the person's original
        // report and neutral count on a timeout or incomplete directory.
        let lookup = async {
            if !self.credits(ws).await? {
                return Ok(HashMap::new());
            }
            self.runtimes(ws).await
        };
        if let Ok(Ok(agents)) = tokio::time::timeout(Duration::from_secs(4), Box::pin(lookup)).await
        {
            let cma = state
                .workspaces
                .as_ref()
                .and_then(|config| config.cma_runtime.as_ref());
            for (row, data) in rows.iter_mut().zip(&page.items) {
                if !visible(row, data) {
                    continue;
                }
                let Some(runtime) = agents.get(&data.id) else {
                    continue;
                };
                if runtime.as_str() == config.runtime_id {
                    row["credit_source"] = json!("pending");
                } else if Some(runtime) == cma {
                    row["credit_source"] = json!("pending");
                    row["amount_unreported"] = json!(true);
                } else {
                    row["credit_source"] = json!("own_plan");
                    let tokens = u128::from(data.input_tokens) + u128::from(data.output_tokens);
                    if tokens > 0 {
                        row["tokens"] = json!(tokens.to_string());
                    }
                }
            }
        }
        Ok(report)
    }
}
