//! Only for a person's reads. Never reconstruct a hidden amount by subtracting totals.
use super::*;
use guild_client::contract::{common::Used, work::WorkItemQuery};
use std::collections::{HashMap, HashSet};

mod agents;
pub(super) use agents::AgentRuntime;

fn amount(spend: Option<u64>, unknown: Option<u64>) -> Value {
    match (spend, unknown) {
        (None, _) => json!({"status":"hidden"}),
        (Some(v), Some(0)) => json!({"status":"reported", "spend_micros":v.to_string()}),
        (Some(0), _) => json!({"status":"unknown"}),
        (Some(v), _) => json!({"status":"incomplete","spend_micros":v.to_string()}),
    }
}

// Preserve the legacy status, including "unknown" for an unpriced zero.
// A credit reader can show the reported portion with the count beside it.
fn with_count(spend: Option<u64>, unknown: Option<u64>) -> Value {
    let mut cost = amount(spend, unknown);
    if let (Some(value), Some(n @ 1..)) = (spend, unknown) {
        cost["spend_micros"] = json!(value.to_string());
        cost["runs_of_unknown_cost"] = json!(n.to_string());
    }
    cost
}

pub(crate) fn monthly(row: &Value, unit: &str) -> Value {
    let parse = |key: &str| row[key].as_str().and_then(|v| v.parse().ok());
    let spend = parse("spend_micros");
    let unknown = parse("runs_of_unknown_cost");
    if unit != "credit" {
        return amount(spend, unknown);
    }
    let mut cost = with_count(spend, unknown);
    if spend.is_some()
        && let Some(source) = row.get("credit_source")
    {
        cost["credit_source"] = source.clone();
        for key in ["tokens", "amount_unreported"] {
            if let Some(value) = row.get(key) {
                cost[key] = value.clone();
            }
        }
    }
    cost
}

#[derive(Deserialize)]
pub(super) struct Node {
    workspace_id: WorkspaceId,
    root_id: WorkItemId,
    id: WorkItemId,
    parent_id: Option<WorkItemId>,
    usage: Used,
}

pub(super) enum Reader<'a> {
    Page(&'a AppState, Person),
    Chat(&'a delegated::WorkspaceFacts<'a>),
}

impl Reader<'_> {
    async fn page(&self, ws: &WorkspaceId, query: &WorkItemQuery) -> Result<Page<Node>> {
        match self {
            Self::Chat(facts) => facts.cost_page(query).await,
            Self::Page(state, person) => {
                let mut request = call(state, "listWorkItems", Some(ws), None)?;
                request.request = request.request.query(query);
                parse(&request.send(state, *person).await?)
            }
        }
    }

    async fn parts(
        &self,
        ws: &WorkspaceId,
        root: &WorkItemId,
        id: &WorkItemId,
    ) -> Result<Option<Value>> {
        // Read in creation order. Parents always precede their children.
        let mut query = WorkItemQuery {
            root_id: Some(root.clone()),
            limit: Some(PAGE_SIZE as u32),
            ..Default::default()
        };
        let mut seen = HashMap::new();
        let mut cursors = HashSet::new();
        let mut count = 0;
        let mut spend = Some(0u64);
        let mut unknown = Some(0u64);
        for _ in 0..16 {
            let page = self.page(ws, &query).await?;
            map::check_page(
                page.items.len(),
                page.next_cursor.as_deref(),
                query.cursor.as_deref(),
            )?;
            for node in page.items {
                if node.workspace_id != *ws || node.root_id != *root || seen.contains_key(&node.id)
                {
                    return Err(Error::Unavailable);
                }
                let below = match node.parent_id {
                    Some(parent) if node.id != *root => {
                        *seen.get(&parent).ok_or(Error::Unavailable)?
                    }
                    None if node.id == *root => false,
                    _ => return Err(Error::Unavailable),
                };
                if below {
                    count += 1;
                    spend = match (spend, node.usage.spend_micros) {
                        (Some(s), Some(n)) => Some(s.checked_add(n).ok_or(Error::Unavailable)?),
                        _ => None,
                    };
                    unknown = unknown
                        .zip(node.usage.runs_of_unknown_cost)
                        .and_then(|(s, n)| s.checked_add(n));
                }
                let included = below || node.id == *id;
                seen.insert(node.id, included);
            }
            let Some(next) = page.next_cursor else {
                if !seen.contains_key(id) {
                    return Err(Error::Unavailable);
                }
                return Ok((count != 0).then(|| with_count(spend, unknown)));
            };
            if !cursors.insert(next.clone()) {
                break;
            }
            query.cursor = Some(next);
        }
        Err(Error::Unavailable)
    }

    pub(super) async fn detail(
        &self,
        ws: &WorkspaceId,
        root: &WorkItemId,
        id: &WorkItemId,
        usage: Used,
    ) -> Value {
        let parts =
            match tokio::time::timeout(Duration::from_secs(4), Box::pin(self.parts(ws, root, id)))
                .await
            {
                Ok(Ok(v)) => v,
                _ => Some(json!({"status":"unknown"})),
            };
        json!({"item":with_count(usage.spend_micros,usage.runs_of_unknown_cost),"parts":parts})
    }
}

#[test]
fn spend_requires_a_visible_amount_and_complete_counts_to_claim_zero() {
    assert_eq!(amount(None, Some(0)), json!({"status":"hidden"}));
    assert_eq!(amount(Some(0), None), json!({"status":"unknown"}));
    assert_eq!(amount(Some(0), Some(1)), json!({"status":"unknown"}));
    assert_eq!(
        amount(Some(0), Some(0)),
        json!({"status":"reported","spend_micros":"0"})
    );
    assert_eq!(amount(Some(1), None)["status"], "incomplete");
}

#[test]
fn credit_notes_preserve_status_and_never_supply_a_hidden_or_inferred_zero() {
    assert_eq!(with_count(None, Some(2)), json!({"status":"hidden"}));
    assert_eq!(with_count(Some(0), None), json!({"status":"unknown"}));
    assert_eq!(
        with_count(Some(1), None),
        json!({"status":"incomplete","spend_micros":"1"})
    );
    assert_eq!(
        with_count(Some(257000), Some(2)),
        json!({"status":"incomplete","spend_micros":"257000","runs_of_unknown_cost":"2"})
    );
    let row = json!({"spend_micros":"0","runs_of_unknown_cost":"2","credit_source":"own_plan","tokens":"1200000"});
    assert_eq!(
        monthly(&row, "credit"),
        json!({"status":"unknown","spend_micros":"0","runs_of_unknown_cost":"2","credit_source":"own_plan","tokens":"1200000"})
    );
    assert_eq!(monthly(&row, "USD"), json!({"status":"unknown"}));
}
